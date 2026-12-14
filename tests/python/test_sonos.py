"""L3: the Sonos plugin against fake Sonos players (test plan, M7).

Runs ``plugins/sonos/worker.py`` as a real subprocess with the SDK vendored
beside it, drives it over stdio the way the host does, and checks what
reached the fake players over HTTP/SOAP. Standard library only:

    python -m unittest discover -s tests/python -p "test_sonos.py"
"""

import importlib.util
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
PLUGIN = REPO / "plugins" / "sonos"
SDK = REPO / "sdk" / "python" / "portos_sdk"
sys.path.insert(0, str(REPO / "tests" / "fixtures" / "sonos-device"))
sys.path.insert(0, str(PLUGIN))
# Importing from the plugin directory must not leave bytecode in it: the
# directory is what gets installed and signed.
sys.dont_write_bytecode = True

import sonos_discovery  # noqa: E402
import sonos_upnp  # noqa: E402
from fake_sonos import FakeSonos, FakeSsdp, Household, ssdp_reply  # noqa: E402

PREFIX = "port1/systems/zero/capability-interfaces/"
LIVING = "RINCON_000E58A0B1C201400"
KITCHEN = "RINCON_000E58A0B1C301400"
SUB = "RINCON_000E58A0B1C401400"


class Worker:
    """The Sonos worker process, driven the way the host drives it."""

    def __init__(self, test):
        self.dir = Path(tempfile.mkdtemp())
        test.addCleanup(shutil.rmtree, self.dir, True)
        plugin = self.dir / "plugin"
        shutil.copytree(PLUGIN, plugin, ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copytree(SDK, plugin / "portos_sdk", ignore=shutil.ignore_patterns("__pycache__"))
        self.data = self.dir / "data"
        self.data.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith("PYTHON")}
        self.proc = subprocess.Popen(
            [sys.executable, "-E", "-s", "-B", str(plugin / "worker.py")],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=self.data,
            env=env,
        )
        test.addCleanup(self.close)
        self.frames: "queue.Queue[dict]" = queue.Queue()
        self.notifications = []
        self.next_id = 0
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        for line in self.proc.stdout:
            self.frames.put(json.loads(line))
        self.frames.put({"closed": True})

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait(10)
        self.reader.join(10)
        for stream in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            stream.close()

    def send(self, frame):
        self.proc.stdin.write(json.dumps(frame).encode() + b"\n")
        self.proc.stdin.flush()

    def _next(self, deadline):
        try:
            frame = self.frames.get(timeout=max(0.0, deadline - time.monotonic()))
        except queue.Empty:
            raise AssertionError("timed out waiting for the worker") from None
        if frame.get("closed"):
            raise AssertionError("worker closed stdout: " + self.proc.stderr.read().decode())
        return frame

    def call(self, method, params=None):
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
        deadline = time.monotonic() + 30
        while True:
            frame = self._next(deadline)
            if frame.get("id") == self.next_id and "method" not in frame:
                return frame
            self.notifications.append(frame)

    def changed(self, native, deadline_s=10):
        """The next attributes/changed notification for ``native``."""
        deadline = time.monotonic() + deadline_s
        while True:
            for i, frame in enumerate(self.notifications):
                if frame.get("method") == "attributes/changed" and frame["params"]["nativeId"] == native:
                    return self.notifications.pop(i)["params"]["attributes"]
            self.notifications.append(self._next(deadline))

    def start(self, config):
        init = self.call("initialize", {"supportedProtocolVersions": [1], "hostVersion": "test", "generationId": "g1"})
        assert init["result"]["protocolVersion"] == 1, init
        params = {"instanceId": "sonos", "configRevision": "sha256:x", "dataDirectory": str(self.data), "config": config}
        return self.call("instance/start", params)

    def routes(self):
        return {r["nativeId"]: r for r in self.call("routes/enumerate", {"instanceId": "sonos"})["result"]["routes"]}

    def attributes(self, native):
        return self.call("attributes/query", {"instanceId": "sonos", "nativeId": native})

    def dispatch(self, native, ref, body=None):
        interface, name = ref.split("/")
        msg = {"header": {"namespace": PREFIX + interface, "name": name, "version": "1.0"}, "body": body if body is not None else {}}
        params = {"instanceId": "sonos", "localRouteId": native, "dispatchId": "d1", "timeoutMs": 5000, "message": msg}
        return self.call("message/dispatch", params)


def native(uuid):
    return uuid.lower()


class SonosTests(unittest.TestCase):
    def player(self, **kwargs):
        player = FakeSonos(**kwargs).start()
        self.addCleanup(player.stop)
        return player

    def started(self, *players, routes=None, **config):
        w = Worker(self)
        result = w.start(dict({"hosts": [p.host for p in players], "poll_interval_ms": 0, "request_timeout_ms": 3000}, **config))
        self.assertEqual(result.get("result"), {}, result)
        found = w.routes()
        self.assertEqual(len(found), len(players) if routes is None else routes)
        return w, list(found)

    def ok(self, reply):
        self.assertEqual(reply.get("result"), {"outcome": "completed"}, reply)

    def error(self, reply):
        self.assertIn("error", reply, reply)
        error = reply["error"]
        if error["code"] == -32602:  # Standard JSON-RPC: no typed data.
            return "INVALID_PARAMS", None
        return error["data"]["type"], error["data"].get("reason")

    def test_a_player_becomes_a_speaker_and_media_player_route(self):
        living = self.player(volume=25)
        w, [route_id] = self.started(living)
        self.assertEqual(route_id, "rincon_000e58a0b1c201400")
        route = w.routes()[route_id]
        self.assertEqual([i["name"][len(PREFIX) :] for i in route["interfaces"]], ["media-player", "speaker"])
        self.assertEqual(
            (route["displayName"], route["availability"], route["ontologicalTypes"], route["manufacturer"], route["model"]),
            ("Living Room", "ready", ["SPEAKER"], "Sonos", "Sonos Roam 2"),
        )
        # The MAC in its UUID; a player on 127.0.0.1 has no neighbor-table entry.
        self.assertEqual(route["macAddresses"], ["00:0e:58:a0:b1:c2"])
        self.assertEqual(
            route["attributes"],
            {"volume": {"value": 25}, "muted": {"value": False}, "playback-state": {"value": "STOPPED"}, "now-playing": {"active": False}},
        )
        self.assertEqual(living.commands, [], "reading changes nothing")

    def test_volume_and_mute_reach_the_player_and_report_attributes(self):
        living = self.player(volume=25)
        w, [n] = self.started(living)
        self.ok(w.dispatch(n, "speaker/set-volume", {"volume": 40}))
        self.assertEqual(living.commands[-1], ("SetVolume", {"InstanceID": "0", "Channel": "Master", "DesiredVolume": "40"}))
        self.assertEqual(w.changed(n)["volume"], {"value": 40})
        self.ok(w.dispatch(n, "speaker/adjust-volume", {"volumeDelta": -10}))
        self.assertEqual((living.volume, w.changed(n)["volume"]), (30, {"value": 30}))
        self.ok(w.dispatch(n, "speaker/adjust-volume", {"volumeDelta": 90}))
        self.assertEqual(living.volume, 100)
        self.ok(w.dispatch(n, "speaker/set-mute", {"mute": True}))
        self.assertEqual(living.commands[-1], ("SetMute", {"InstanceID": "0", "Channel": "Master", "DesiredMute": "1"}))
        self.assertTrue(living.muted)
        attrs = w.attributes(n)["result"]["attributes"]
        self.assertEqual((attrs["volume"], attrs["muted"]), ({"value": 100}, {"value": True}))
        self.ok(w.dispatch(n, "speaker/set-mute", {"mute": False}))
        self.assertFalse(living.muted)

    def test_bad_bodies_are_invalid_params_and_send_nothing(self):
        living = self.player()
        w, [n] = self.started(living)
        for ref, body in [
            ("speaker/set-volume", {"volume": 101}),
            ("speaker/set-volume", {"volume": -1}),
            ("speaker/set-volume", {"volume": "40"}),
            ("speaker/set-volume", {"volume": True}),
            ("speaker/set-volume", {}),
            ("speaker/adjust-volume", {"volumeDelta": 101}),
            ("speaker/adjust-volume", {"volumeDelta": None}),
            ("speaker/set-mute", {"mute": "yes"}),
            ("speaker/set-mute", {"mute": 1}),
        ]:
            self.assertEqual(self.error(w.dispatch(n, ref, body))[0], "INVALID_PARAMS", (ref, body))
        self.assertEqual(living.commands, [])

    def test_play_uri_loads_an_https_file_and_plays_it(self):
        living = self.player(volume=40)
        living.load("Something from the app", "PAUSED_PLAYBACK")
        w, [n] = self.started(living)
        for bad in (
            {},
            {"uri": ""},
            {"uri": 7},
            {"uri": "http://example.com/a.mp3"},
            {"uri": "ftp://example.com/a.mp3"},
            {"uri": "x-rincon-mp3radio://example.com/radio"},
            {"uri": "https:///a.mp3"},
            {"uri": "https://user:pw@example.com/a.mp3"},
            {"uri": "https://example.com/a b.mp3"},
            {"uri": "https://example.com/a.mp3\n"},
            {"uri": "https://example.com/a.mp3", "sourceType": "TAPE"},
            {"uri": "https://example.com/a.mp3", "offsetInMilliseconds": -1},
            {"uri": "https://example.com/a.mp3", "offsetInMilliseconds": 1.5},
            {"uri": "https://example.com/a.mp3", "offsetInMilliseconds": True},
            {"uri": "https://example.com/radio", "sourceType": "LIVE_STREAM", "offsetInMilliseconds": 1000},
        ):
            self.assertEqual(self.error(w.dispatch(n, "media-player/play-uri", bad))[0], "INVALID_PARAMS", bad)
        self.assertEqual(living.commands, [])
        uri = "https://example.com/music/calm%20song.mp3?x=1&y=<2>"
        self.ok(w.dispatch(n, "media-player/play-uri", {"uri": uri, "title": "Calm & <quiet>"}))
        (load, load_args), (play, play_args) = living.commands
        self.assertEqual((load, play, play_args), ("SetAVTransportURI", "Play", {"InstanceID": "0", "Speed": "1"}))
        self.assertEqual((load_args["InstanceID"], load_args["CurrentURI"]), ("0", uri))
        meta = load_args["CurrentURIMetaData"]
        self.assertIn("<upnp:class>object.item.audioItem.musicTrack</upnp:class>", meta)
        self.assertIn('<res protocolInfo="http-get:*:audio/mpeg:*">https://example.com/music/calm%20song.mp3?x=1&amp;y=&lt;2&gt;</res>', meta)
        self.assertIn("<dc:title>Calm &amp; &lt;quiet&gt;</dc:title>", meta)
        self.assertEqual((living.state, living.uri, living.position), ("PLAYING", uri, "0:00:00"))
        attrs = w.changed(n)
        # The player reports the file's own name as playing.
        self.assertEqual((attrs["playback-state"], attrs["now-playing"]), ({"value": "PLAYING"}, {"active": True, "name": "calm song.mp3"}))
        # Without a title, the file's name; volume is left alone.
        living.commands.clear()
        self.ok(w.dispatch(n, "media-player/play-uri", {"uri": "https://example.com/music/calm%20song.mp3", "sourceType": "FILE"}))
        self.assertIn("<dc:title>calm song.mp3</dc:title>", living.commands[0][1]["CurrentURIMetaData"])
        self.assertEqual([c for c, _ in living.commands], ["SetAVTransportURI", "Play"])
        self.assertEqual(living.volume, 40)
        w.notifications.clear()
        self.ok(w.dispatch(n, "media-player/stop"))
        self.assertEqual(w.changed(n)["playback-state"], {"value": "STOPPED"})

    def test_play_uri_starts_at_an_offset(self):
        living = self.player()
        w, [n] = self.started(living)
        self.ok(w.dispatch(n, "media-player/play-uri", {"uri": "https://example.com/talk.m4a", "offsetInMilliseconds": 3_725_900}))
        self.assertEqual([c for c, _ in living.commands], ["SetAVTransportURI", "Seek", "Play"])
        self.assertIn('protocolInfo="http-get:*:audio/mp4:*"', living.commands[0][1]["CurrentURIMetaData"])
        self.assertEqual(living.commands[1][1], {"InstanceID": "0", "Unit": "REL_TIME", "Target": "1:02:05"})
        self.assertEqual((living.state, living.position), ("PLAYING", "1:02:05"))
        # Under a second is the start.
        living.commands.clear()
        self.ok(w.dispatch(n, "media-player/play-uri", {"uri": "https://example.com/talk.m4a", "offsetInMilliseconds": 999}))
        self.assertEqual([c for c, _ in living.commands], ["SetAVTransportURI", "Play"])

    def test_play_uri_plays_a_live_stream_as_radio_over_https(self):
        living = self.player()
        w, [n] = self.started(living)
        self.ok(w.dispatch(n, "media-player/play-uri", {"uri": "https://radio.example.com/calm-128-mp3", "sourceType": "LIVE_STREAM", "title": "Calm FM"}))
        (_, load), (play, _) = living.commands
        self.assertEqual(play, "Play")
        # The whole https URL follows the radio scheme, so the player does not fall back to http.
        self.assertEqual(load["CurrentURI"], "x-rincon-mp3radio://https://radio.example.com/calm-128-mp3")
        self.assertIn("<upnp:class>object.item.audioItem.audioBroadcast</upnp:class>", load["CurrentURIMetaData"])
        self.assertNotIn("<res", load["CurrentURIMetaData"])
        self.assertEqual(w.changed(n)["now-playing"], {"active": True, "name": "calm-128-mp3"})
        # Without a title or a path, the host.
        living.commands.clear()
        self.ok(w.dispatch(n, "media-player/play-uri", {"uri": "https://radio.example.com/", "sourceType": "LIVE_STREAM"}))
        self.assertIn("<dc:title>radio.example.com</dc:title>", living.commands[0][1]["CurrentURIMetaData"])

    def test_play_uri_goes_to_the_group_coordinator(self):
        home = Household()
        living = self.player(uuid=LIVING, room="Living Room", household=home)
        kitchen = self.player(uuid=KITCHEN, room="Kitchen", household=home)
        home.group(kitchen, living)
        w, _ = self.started(living, kitchen)
        self.ok(w.dispatch(native(LIVING), "media-player/play-uri", {"uri": "https://example.com/both.mp3"}))
        self.assertEqual(([c for c, _ in kitchen.commands], living.commands), (["SetAVTransportURI", "Play"], []))
        self.assertEqual(w.changed(native(LIVING))["now-playing"], {"active": True, "name": "both.mp3"})
        self.assertEqual(w.changed(native(KITCHEN))["now-playing"], {"active": True, "name": "both.mp3"})

    def test_play_uri_refused_is_unavailable_and_a_lost_answer_outcome_unknown(self):
        living = self.player()
        w, [n] = self.started(living)
        body = {"uri": "https://example.com/a.mp3"}
        living.fault_next = 714
        self.assertEqual(self.error(w.dispatch(n, "media-player/play-uri", body)), ("UNAVAILABLE", "UPNP_ERROR_714"))
        self.assertEqual((living.title, living.state), (None, "STOPPED"))
        living.drop_on = "SetAVTransportURI"
        self.assertEqual(self.error(w.dispatch(n, "media-player/play-uri", body))[0], "OUTCOME_UNKNOWN")
        # Loaded, then the answer to Play was lost: it may be playing.
        living.drop_on = "Play"
        self.assertEqual(self.error(w.dispatch(n, "media-player/play-uri", body))[0], "OUTCOME_UNKNOWN")
        self.assertEqual([c for c, _ in living.commands], ["SetAVTransportURI", "SetAVTransportURI", "SetAVTransportURI", "Play"])
        living.stop()
        self.assertEqual(self.error(w.dispatch(n, "media-player/play-uri", body)), ("UNAVAILABLE", "DEVICE_UNREACHABLE"))

    def test_playback_started_elsewhere_and_transport_commands(self):
        living = self.player()
        living.load("A song <live> & more", "PLAYING")
        w, [n] = self.started(living)
        attrs = w.routes()[n]["attributes"]
        self.assertEqual(attrs["playback-state"], {"value": "PLAYING"})
        self.assertEqual(attrs["now-playing"], {"active": True, "name": "A song <live> & more"})
        self.ok(w.dispatch(n, "media-player/pause"))
        self.assertEqual(living.commands[-1], ("Pause", {"InstanceID": "0"}))
        self.assertEqual(w.changed(n)["playback-state"], {"value": "PAUSED"})
        self.ok(w.dispatch(n, "media-player/play"))
        self.assertEqual(living.commands[-1], ("Play", {"InstanceID": "0", "Speed": "1"}))
        self.assertEqual(w.changed(n)["playback-state"], {"value": "PLAYING"})
        self.ok(w.dispatch(n, "media-player/next"))
        self.assertEqual(living.commands[-1], ("Next", {"InstanceID": "0"}))
        self.assertEqual(w.changed(n)["now-playing"], {"active": True, "name": "Track 2"})
        self.ok(w.dispatch(n, "media-player/previous"))
        self.assertEqual((living.commands[-1][0], living.track), ("Previous", 1))
        self.assertEqual(w.changed(n)["now-playing"], {"active": True, "name": "Track 1"})
        self.ok(w.dispatch(n, "media-player/stop"))
        self.assertEqual(living.commands[-1], ("Stop", {"InstanceID": "0"}))
        self.assertEqual(w.changed(n)["playback-state"], {"value": "STOPPED"})
        living.load("Loading", "TRANSITIONING")
        self.assertEqual(w.attributes(n)["result"]["attributes"]["playback-state"], {"value": "LOADING"})

    def test_transport_commands_go_to_the_group_coordinator(self):
        home = Household()
        living = self.player(uuid=LIVING, room="Living Room", household=home, volume=20)
        kitchen = self.player(uuid=KITCHEN, room="Kitchen", household=home, volume=60)
        home.group(kitchen, living)
        kitchen.load("Group song", "PLAYING")
        w, _ = self.started(living, kitchen)
        routes = w.routes()
        # A member shows its group's playback, and its own volume.
        self.assertEqual(routes[native(LIVING)]["attributes"]["now-playing"], {"active": True, "name": "Group song"})
        self.assertEqual(routes[native(LIVING)]["attributes"]["volume"], {"value": 20})
        self.ok(w.dispatch(native(LIVING), "media-player/pause"))
        self.assertEqual(([c for c, _ in kitchen.commands], living.commands), (["Pause"], []))
        # Every player in the group is reported.
        self.assertEqual(w.changed(native(LIVING))["playback-state"], {"value": "PAUSED"})
        self.assertEqual(w.changed(native(KITCHEN))["playback-state"], {"value": "PAUSED"})
        for ref, action in [("play", "Play"), ("next", "Next"), ("previous", "Previous"), ("stop", "Stop")]:
            self.ok(w.dispatch(native(LIVING), "media-player/" + ref))
            self.assertEqual(kitchen.commands[-1][0], action)
        self.assertEqual(living.commands, [])
        # Volume stays the player's own.
        self.ok(w.dispatch(native(LIVING), "speaker/set-volume", {"volume": 35}))
        self.assertEqual((living.volume, kitchen.volume, [c for c, _ in living.commands]), (35, 60, ["SetVolume"]))
        # The group is read again for each command: regrouped elsewhere, the new coordinator gets it.
        home.group(living, kitchen)
        living.load("Living song", "PAUSED_PLAYBACK")
        w.notifications.clear()
        self.ok(w.dispatch(native(KITCHEN), "media-player/play"))
        self.assertEqual(living.commands[-1], ("Play", {"InstanceID": "0", "Speed": "1"}))
        self.assertEqual(w.changed(native(KITCHEN))["now-playing"], {"active": True, "name": "Living song"})

    def test_play_and_pause_with_nothing_loaded_are_conflicts(self):
        living = self.player()
        w, [n] = self.started(living)
        self.assertEqual(self.error(w.dispatch(n, "media-player/pause")), ("CONFLICT", "NO_MEDIA_SESSION"))
        self.assertEqual(self.error(w.dispatch(n, "media-player/play")), ("CONFLICT", "NO_MEDIA_SESSION"))
        self.assertEqual(self.error(w.dispatch(n, "media-player/next")), ("CONFLICT", "UPNP_ERROR_701"))
        # Nothing to stop is what stop asks for.
        self.ok(w.dispatch(n, "media-player/stop"))
        self.assertEqual([c for c, _ in living.commands], ["Pause", "Play", "Next", "Stop"])
        self.assertEqual(living.state, "STOPPED")

    def test_a_fault_changed_nothing_and_a_lost_answer_is_outcome_unknown(self):
        living = self.player(volume=25)
        living.load("A song", "PLAYING")
        w, [n] = self.started(living)
        living.fault_next = 501
        self.assertEqual(self.error(w.dispatch(n, "speaker/set-volume", {"volume": 10})), ("UNAVAILABLE", "UPNP_ERROR_501"))
        self.assertEqual(living.volume, 25)
        living.drop_next = True
        self.assertEqual(self.error(w.dispatch(n, "speaker/set-volume", {"volume": 10}))[0], "OUTCOME_UNKNOWN")
        living.drop_next = True
        self.assertEqual(self.error(w.dispatch(n, "media-player/pause"))[0], "OUTCOME_UNKNOWN")
        living.drop_next = True
        self.assertEqual(self.error(w.dispatch(n, "speaker/set-mute", {"mute": True}))[0], "OUTCOME_UNKNOWN")
        self.assertEqual([c for c, _ in living.commands], ["SetVolume", "SetVolume", "Pause", "SetMute"])

    def test_an_unreachable_player_is_unavailable(self):
        living = self.player()
        w, [n] = self.started(living)
        living.stop()
        self.assertEqual(self.error(w.dispatch(n, "speaker/set-volume", {"volume": 10})), ("UNAVAILABLE", "DEVICE_UNREACHABLE"))
        self.assertEqual(self.error(w.dispatch(n, "media-player/play")), ("UNAVAILABLE", "DEVICE_UNREACHABLE"))
        self.assertEqual(self.error(w.attributes(n))[0], "UNAVAILABLE")
        self.assertEqual(w.routes()[n]["availability"], "unavailable")
        self.assertEqual(living.commands, [])

    def test_a_player_down_at_start_is_listed_by_address(self):
        living = self.player()
        living.stop()
        w, [n] = self.started(living)
        route = w.routes()[n]
        self.assertEqual((n, route["displayName"], route["availability"]), (f"host-127-0-0-1-{living.port}", "127.0.0.1", "unavailable"))
        self.assertNotIn("model", route)

    def test_two_players_are_two_routes_and_an_unknown_one_is_not_found(self):
        a = self.player(uuid=LIVING, room="Living Room", volume=10)
        b = self.player(uuid=KITCHEN, room="Kitchen", volume=90)
        w, _ = self.started(a, b)
        routes = w.routes()
        self.assertEqual({r["displayName"]: r["attributes"]["volume"]["value"] for r in routes.values()}, {"Living Room": 10, "Kitchen": 90})
        self.assertEqual(self.error(w.dispatch("no-such-player", "media-player/stop"))[0], "NOT_FOUND")

    def test_a_bonded_satellite_is_not_a_device_of_its_own(self):
        home = Household()
        living = self.player(uuid=LIVING, household=home)
        sub = self.player(uuid=SUB, room="Living Room", model="Sonos Sub", household=home)
        sub.invisible = True
        home.group(living, sub)
        w, routes = self.started(living, sub, routes=1)
        self.assertEqual(routes, [native(LIVING)])

    def test_polling_picks_up_changes_made_elsewhere(self):
        living = self.player(volume=25)
        w, [n] = self.started(living, poll_interval_ms=100)
        living.volume = 55
        living.load("From the app", "PLAYING")
        deadline = time.monotonic() + 10
        while True:
            attrs = w.changed(n, deadline_s=max(0.1, deadline - time.monotonic()))
            if attrs["volume"] == {"value": 55} and attrs["now-playing"].get("name") == "From the app":
                break
        self.assertEqual(attrs["playback-state"], {"value": "PLAYING"})
        self.assertEqual(living.commands, [])

    def test_bad_hosts_are_invalid_config(self):
        w = Worker(self)
        reply = w.start({"hosts": "192.168.1.40"})
        self.assertEqual(reply["error"]["data"]["type"], "INVALID_CONFIG", reply)


class DiscoveryTests(unittest.TestCase):
    def responder(self, players, **kwargs):
        responder = FakeSsdp(players, **kwargs).start()
        self.addCleanup(responder.stop)
        return responder

    def test_players_answering_ssdp_are_found_once_each(self):
        responder = self.responder([(KITCHEN, 41400), (LIVING, 1400)])
        found = sonos_discovery.discover(timeout=1.0, address=responder.address)
        self.assertEqual(
            found,
            [{"address": "127.0.0.1", "port": 1400, "uuid": LIVING}, {"address": "127.0.0.1", "port": 41400, "uuid": KITCHEN}],
        )

    def test_a_lost_search_is_asked_again(self):
        responder = self.responder([(LIVING, 1400)], ignore=1)
        found = sonos_discovery.discover(timeout=1.8, address=responder.address)
        self.assertEqual([p["uuid"] for p in found], [LIVING])
        self.assertGreaterEqual(responder.queries, 2)

    def test_nothing_answering_is_an_empty_list(self):
        responder = self.responder([])
        self.assertEqual(sonos_discovery.discover(timeout=0.5, address=responder.address), [])

    def test_replies_are_read_like_a_real_players(self):
        # Headers as a Sonos Roam 2 sends them (household IDs left out).
        real = (
            "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age = 1800\r\nEXT:\r\n"
            "LOCATION: http://192.0.2.86:1400/xml/device_description.xml\r\n"
            "SERVER: Linux UPnP/1.0 Sonos/98.0-82170 (ZPS54)\r\nST: urn:schemas-upnp-org:device:ZonePlayer:1\r\n"
            "USN: uuid:RINCON_000E58A0B1C201400::urn:schemas-upnp-org:device:ZonePlayer:1\r\nX-RINCON-BOOTSEQ: 19\r\n\r\n"
        ).encode()
        self.assertEqual(sonos_discovery.parse_response(real, "192.0.2.86"), {"address": "192.0.2.86", "port": 1400, "uuid": "RINCON_000E58A0B1C201400"})
        self.assertIsNone(sonos_discovery.parse_response(real, "192.0.2.99"), "a description URL elsewhere is ignored")
        self.assertIsNone(sonos_discovery.parse_response(ssdp_reply("x", "http://1.2.3.4/", st="ssdp:all"), "1.2.3.4"))
        self.assertIsNone(sonos_discovery.parse_response(b"NOTIFY * HTTP/1.1\r\n\r\n", "1.2.3.4"))
        self.assertIsNone(sonos_discovery.parse_response(b"\xff\x00", "1.2.3.4"))
        self.assertIn(b"ST: urn:schemas-upnp-org:device:ZonePlayer:1\r\n", sonos_discovery.build_query())


class ParsingTests(unittest.TestCase):
    """What the players send, parsed without a player."""

    @classmethod
    def setUpClass(cls):
        sys.path.insert(0, str(SDK.parent))
        # Loaded by path: another plugin's tests may have imported a `worker` already.
        spec = importlib.util.spec_from_file_location("sonos_worker", PLUGIN / "worker.py")
        cls.worker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.worker)

    def test_native_ids_are_route_safe(self):
        route_safe = self.worker.route_safe
        self.assertEqual(route_safe("RINCON_000E58A0B1C201400"), "rincon_000e58a0b1c201400")
        for text in ["a/b:c\x00d\x1fe RINCON", "X" * 300, "::/::"]:
            safe = route_safe(text)
            self.assertLessEqual(len(safe), 128)
            self.assertFalse(set(safe) & set("/: \x00\x1f"), safe)
            self.assertEqual(safe, safe.lower())

    def test_the_description_of_a_real_player(self):
        description = (
            '<?xml version="1.0" encoding="utf-8" ?><root xmlns="urn:schemas-upnp-org:device-1-0"><device>'
            "<friendlyName>192.0.2.86 - Sonos Roam 2 - RINCON_000E58A0B1C201400</friendlyName><manufacturer>Sonos, Inc.</manufacturer>"
            "<modelNumber>S54</modelNumber><modelName>Sonos Roam 2</modelName><UDN>uuid:RINCON_000E58A0B1C201400</UDN>"
            "<roomName>Roam 2</roomName><displayName>Roam 2</displayName><deviceList><device><modelName>Sonos Roam 2</modelName>"
            "<UDN>uuid:RINCON_000E58A0B1C201400_MR</UDN></device></deviceList></device></root>"
        ).encode()
        self.assertEqual(
            sonos_upnp.parse_description(description),
            {"uuid": "RINCON_000E58A0B1C201400", "room": "Roam 2", "model": "Sonos Roam 2", "manufacturer": "Sonos, Inc."},
        )

    def test_zone_groups_old_and_new(self):
        new = (
            '<ZoneGroupState><ZoneGroups><ZoneGroup Coordinator="RINCON_A" ID="RINCON_A:1">'
            '<ZoneGroupMember UUID="RINCON_A" Location="http://192.168.1.10:1400/xml/device_description.xml" ZoneName="Kitchen"/>'
            '<ZoneGroupMember UUID="RINCON_B" Location="http://192.168.1.11:1400/xml/device_description.xml" ZoneName="Den"/>'
            '<ZoneGroupMember UUID="RINCON_S" Location="http://192.168.1.12:1400/xml/device_description.xml" ZoneName="Kitchen" Invisible="1"/>'
            "</ZoneGroup></ZoneGroups><VanishedDevices/></ZoneGroupState>"
        )
        players = sonos_upnp.parse_zone_groups(new)
        self.assertEqual(players["RINCON_B"], {"coordinator": "RINCON_A", "address": ("192.168.1.11", 1400), "name": "Den", "hidden": False})
        self.assertTrue(players["RINCON_S"]["hidden"])
        old = (
            '<ZoneGroups><ZoneGroup Coordinator="RINCON_C" ID="RINCON_C:2">'
            '<ZoneGroupMember UUID="RINCON_C" Location="http://192.168.1.13:1400/xml/device_description.xml" ZoneName="Bridge" IsZoneBridge="1"/>'
            '<ZoneGroupMember UUID="RINCON_D" Location="http://192.168.1.14:1400/xml/device_description.xml" ZoneName="TV">'
            '<Satellite UUID="RINCON_E" Location="http://192.168.1.15:1400/xml/device_description.xml" ZoneName="TV" Invisible="1"/>'
            "</ZoneGroupMember></ZoneGroup></ZoneGroups>"
        )
        players = sonos_upnp.parse_zone_groups(old)
        self.assertEqual({u: (p["coordinator"], p["hidden"]) for u, p in players.items()}, {"RINCON_C": ("RINCON_C", True), "RINCON_D": ("RINCON_C", False), "RINCON_E": ("RINCON_C", True)})

    def test_track_titles(self):
        didl = (
            '<DIDL-Lite xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/" '
            'xmlns:r="urn:schemas-rinconnetworks-com:metadata-1-0/" xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">'
            '<item id="-1" parentID="-1"><res protocolInfo="http-get:*:audio/x-spotify:*">x-sonos-spotify:spotify%3atrack%3a6sAn8zDfv8nIq3gdce7QNI?sid=9&amp;flags=0</res>'
            "<upnp:class>object.item.audioItem.musicTrack</upnp:class><dc:title>Lofi</dc:title></item></DIDL-Lite>"
        )
        self.assertEqual(sonos_upnp.parse_title(didl), "Lofi")
        radio = didl.replace("<dc:title>Lofi</dc:title>", "<dc:title></dc:title><r:streamContent>Artist - Song</r:streamContent>")
        self.assertEqual(sonos_upnp.parse_title(radio), "Artist - Song")
        for nothing in ["", "NOT_IMPLEMENTED", "<not xml", didl.replace("<dc:title>Lofi</dc:title>", "")]:
            self.assertIsNone(sonos_upnp.parse_title(nothing), nothing)

    def test_play_uri_after_loading_is_never_retry_safe(self):
        # The URI was loaded; Play could not even be sent. The player has
        # changed, so this is reported as sent: OUTCOME_UNKNOWN, not "nothing was sent".
        calls = []

        def soap(host, port, timeout, service, action, args, command=False):
            calls.append(action)
            if action == "Play":
                raise sonos_upnp.UpnpError("cannot reach the Sonos player")
            return {}

        real = sonos_upnp.soap
        sonos_upnp.soap = soap
        try:
            with self.assertRaises(sonos_upnp.UpnpError) as caught:
                sonos_upnp.play_uri("192.0.2.1", 1400, 1.0, "https://example.com/a.mp3", "", seek="0:00:05")
        finally:
            sonos_upnp.soap = real
        self.assertEqual(calls, ["SetAVTransportURI", "Seek", "Play"])
        self.assertTrue(caught.exception.sent)

    def test_xml_is_escaped_and_dtds_refused(self):
        envelope = sonos_upnp.envelope("urn:x", "SetThing", [("Name", "a<b & \"c\"")])
        self.assertIn(b"<Name>a&lt;b &amp; \"c\"</Name>", envelope)
        with self.assertRaises(ValueError):
            sonos_upnp.parse_xml('<!DOCTYPE x [<!ENTITY a "aaaa">]><x>&a;</x>')
        self.assertEqual(sonos_upnp.parse_fault(b"<s:Envelope xmlns:s='x'><s:Body><s:Fault><detail><UPnPError><errorCode>701</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>"), (701, ""))


if __name__ == "__main__":
    unittest.main()
