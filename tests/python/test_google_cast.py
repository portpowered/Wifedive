"""L3: the Google Cast plugin against a fake Cast device (test plan, M7).

Runs ``plugins/google-cast/worker.py`` as a real subprocess with the SDK
vendored beside it, drives it over stdio the way the host does, and checks
what reached the fake device over TLS. Standard library only:

    python -m unittest discover -s tests/python
"""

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
PLUGIN = REPO / "plugins" / "google-cast"
SDK = REPO / "sdk" / "python" / "portos_sdk"
sys.path.insert(0, str(REPO / "tests" / "fixtures" / "cast-device"))
sys.path.insert(0, str(PLUGIN))
# Importing from the plugin directory must not leave bytecode in it: the
# directory is what gets installed and signed.
sys.dont_write_bytecode = True

import cast_discovery  # noqa: E402
import castv2  # noqa: E402
from fake_cast import CONNECTION, DEFAULT_MEDIA_RECEIVER, RECEIVER, MEDIA, VIEWER, VIEWER_APP, FakeCast, FakeResponder  # noqa: E402

PREFIX = "port1/systems/zero/capability-interfaces/"


class Worker:
    """The Cast worker process, driven the way the host drives it."""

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
        deadline = time.monotonic() + 20
        while True:
            frame = self._next(deadline)
            if frame.get("id") == self.next_id and "method" not in frame:
                return frame
            self.notifications.append(frame)

    def notification(self, method, deadline_s=10):
        deadline = time.monotonic() + deadline_s
        while True:
            for i, frame in enumerate(self.notifications):
                if frame.get("method") == method:
                    return self.notifications.pop(i)
            self.notifications.append(self._next(deadline))

    def start(self, config):
        init = self.call("initialize", {"supportedProtocolVersions": [1], "hostVersion": "test", "generationId": "g1"})
        assert init["result"]["protocolVersion"] == 1, init
        params = {"instanceId": "cast", "configRevision": "sha256:x", "dataDirectory": str(self.data), "config": config}
        return self.call("instance/start", params)

    def routes(self):
        return {r["nativeId"]: r for r in self.call("routes/enumerate", {"instanceId": "cast"})["result"]["routes"]}

    def dispatch(self, native, ref, body=None):
        interface, name = ref.split("/")
        msg = {"header": {"namespace": PREFIX + interface, "name": name, "version": "1.0"}, "body": body or {}}
        params = {"instanceId": "cast", "localRouteId": native, "dispatchId": "d1", "timeoutMs": 5000, "message": msg}
        return self.call("message/dispatch", params)


class CastTests(unittest.TestCase):
    def device(self, **kwargs):
        device = FakeCast(**kwargs).start()
        self.addCleanup(device.stop)
        return device

    def started(self, *devices, **config):
        w = Worker(self)
        result = w.start(dict({"hosts": [d.host for d in devices], "poll_interval_ms": 0, "request_timeout_ms": 3000}, **config))
        self.assertEqual(result.get("result"), {}, result)
        routes = w.routes()
        self.assertEqual(len(routes), len(devices))
        return w, list(routes)

    def ok(self, reply):
        self.assertEqual(reply.get("result"), {"outcome": "completed"}, reply)

    def error(self, reply):
        self.assertIn("error", reply, reply)
        error = reply["error"]
        if error["code"] == -32602:  # Standard JSON-RPC: no typed data.
            return "INVALID_PARAMS", None
        return error["data"]["type"], error["data"].get("reason")

    def commands(self, device, namespace=None):
        return [(ns, p) for ns, p in device.commands if namespace in (None, ns)]

    def settled(self, device):
        """Waits until the device has read everything sent to it and every
        connection to it has closed, so its state is the one the plugin left."""
        self.wait_for(lambda: device.open == 0)
        return device

    def wait_for(self, condition):
        deadline = time.monotonic() + 10
        while not condition():
            self.assertLess(time.monotonic(), deadline, "timed out")
            time.sleep(0.01)

    def playing(self, w, native):
        attrs = w.call("attributes/query", {"instanceId": "cast", "nativeId": native})["result"]["attributes"]
        return attrs["playback-state"]["value"], attrs["now-playing"]

    def test_a_device_becomes_a_speaker_and_media_player_route(self):
        tv = self.device(volume=0.25)
        w, [native] = self.started(tv)
        route = w.routes()[native]
        self.assertEqual([i["name"][len(PREFIX) :] for i in route["interfaces"]], ["media-player", "speaker"])
        self.assertEqual(route["availability"], "ready")
        self.assertEqual(route["ontologicalTypes"], ["SPEAKER"], "a device given by address reports no model")
        self.assertEqual(
            route["attributes"],
            {"volume": {"value": 25}, "muted": {"value": False}, "playback-state": {"value": "STOPPED"}, "now-playing": {"active": False}},
        )
        self.assertEqual(tv.commands, [], "reading changes nothing")

    def test_volume_and_mute_reach_the_device_and_report_attributes(self):
        tv = self.device(volume=0.25)
        w, [native] = self.started(tv)
        self.ok(w.dispatch(native, "speaker/set-volume", {"volume": 40}))
        self.assertEqual(tv.volume["level"], 0.4)
        changed = w.notification("attributes/changed")["params"]
        self.assertEqual((changed["nativeId"], changed["attributes"]["volume"]), (native, {"value": 40}))
        self.ok(w.dispatch(native, "speaker/adjust-volume", {"volumeDelta": -10}))
        self.assertAlmostEqual(tv.volume["level"], 0.3)
        self.ok(w.dispatch(native, "speaker/adjust-volume", {"volumeDelta": 90}))
        self.assertEqual(tv.volume["level"], 1.0)
        self.ok(w.dispatch(native, "speaker/set-mute", {"mute": True}))
        self.assertTrue(tv.volume["muted"])
        self.assertEqual([p["volume"] for _, p in self.commands(tv, RECEIVER)][-1], {"muted": True})
        attrs = w.call("attributes/query", {"instanceId": "cast", "nativeId": native})["result"]["attributes"]
        self.assertEqual((attrs["volume"], attrs["muted"]), ({"value": 100}, {"value": True}))
        self.assertEqual(self.error(w.dispatch(native, "speaker/set-volume", {"volume": 101}))[0], "INVALID_PARAMS")
        self.assertEqual(self.error(w.dispatch(native, "speaker/set-mute", {"mute": "yes"}))[0], "INVALID_PARAMS")

    def test_a_fixed_volume_device_is_no_speaker(self):
        tv = self.device(fixed_volume=True)
        w, [native] = self.started(tv)
        self.assertEqual([i["name"][len(PREFIX) :] for i in w.routes()[native]["interfaces"]], ["media-player"])
        self.assertEqual(self.error(w.dispatch(native, "speaker/set-volume", {"volume": 10}))[0], "UNSUPPORTED")
        self.assertEqual(tv.commands, [])

    def test_playback_of_an_app_started_elsewhere(self):
        tv = self.device()
        tv.run_app(media_state="PLAYING", title="A video")
        w, [native] = self.started(tv)
        attrs = w.routes()[native]["attributes"]
        self.assertEqual(attrs["playback-state"], {"value": "PLAYING"})
        self.assertEqual(attrs["now-playing"], {"active": True, "appId": "233637DE", "name": "A video", "positionMs": 12500})
        self.ok(w.dispatch(native, "media-player/pause"))
        self.assertEqual(self.commands(tv, MEDIA)[-1][1], {"type": "PAUSE", "mediaSessionId": 7})
        self.assertEqual(w.notification("attributes/changed")["params"]["attributes"]["playback-state"], {"value": "PAUSED"})
        self.ok(w.dispatch(native, "media-player/play"))
        self.assertEqual(tv.media["playerState"], "PLAYING")
        self.ok(w.dispatch(native, "media-player/stop"))
        self.assertEqual(self.commands(tv, MEDIA)[-1][1], {"type": "STOP", "mediaSessionId": 7})
        self.assertIsNone(tv.media)

    def test_play_and_pause_with_nothing_playing_change_nothing(self):
        tv = self.device()
        w, [native] = self.started(tv)
        self.assertEqual(self.error(w.dispatch(native, "media-player/pause")), ("CONFLICT", "NO_MEDIA_SESSION"))
        self.assertEqual(self.error(w.dispatch(native, "media-player/play")), ("CONFLICT", "NO_MEDIA_SESSION"))
        self.ok(w.dispatch(native, "media-player/stop"))
        self.assertEqual(tv.commands, [])

    def test_stop_ends_an_app_without_a_media_session(self):
        tv = self.device()
        tv.run_app(app_id="ABCD1234", name="A game", media_state=None)
        session = tv.app["sessionId"]
        w, [native] = self.started(tv)
        self.assertEqual(w.routes()[native]["attributes"]["now-playing"], {"active": True, "appId": "ABCD1234", "name": "A game"})
        self.ok(w.dispatch(native, "media-player/stop"))
        self.assertEqual(tv.commands, [(RECEIVER, {"type": "STOP", "sessionId": session})])
        self.assertIsNone(tv.app)

    def test_play_uri_loads_https_media_on_the_default_receiver(self):
        tv = self.device()
        w, [native] = self.started(tv)
        for bad in ({"uri": "http://example.com/a.mp3"}, {"uri": "https://user:pw@example.com/a.mp3"}, {"uri": "https://example.com/a.mp3", "sourceType": "TAPE"}, {}):
            self.assertEqual(self.error(w.dispatch(native, "media-player/play-uri", bad))[0], "INVALID_PARAMS", bad)
        self.assertEqual(tv.commands, [])
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/song.mp3", "title": "A song", "offsetInMilliseconds": 1500}))
        (_, launch), (_, load) = tv.commands
        self.assertEqual(launch, {"type": "LAUNCH", "appId": "CC1AD845"})
        self.assertEqual(load["type"], "LOAD")
        self.assertEqual(
            load["media"],
            {"contentId": "https://example.com/song.mp3", "contentType": "audio/mpeg", "streamType": "BUFFERED", "metadata": {"metadataType": 0, "title": "A song"}},
        )
        self.assertEqual((load["autoplay"], load["currentTime"]), (True, 1.5))
        self.assertEqual(w.routes()[native]["attributes"]["now-playing"]["name"], "A song")
        # A second URI reuses the running receiver.
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/radio", "sourceType": "LIVE_STREAM"}))
        self.assertEqual([p["type"] for _, p in tv.commands], ["LAUNCH", "LOAD", "LOAD"])
        self.assertEqual(tv.commands[-1][1]["media"]["streamType"], "LIVE")

    def test_play_uri_tells_the_receiver_what_kind_of_video_stream_it_is(self):
        tv = self.device()
        w, (native,) = self.started(tv)
        for uri, content_type in (
            ("https://example.com/live/index.m3u8", "application/x-mpegurl"),
            ("https://example.com/LIVE.M3U8?token=a.mp3", "application/x-mpegurl"),
            ("https://example.com/live/manifest.mpd", "application/dash+xml"),
            ("https://example.com/clip.mp4", "video/mp4"),
        ):
            self.ok(w.dispatch(native, "media-player/play-uri", {"uri": uri, "sourceType": "LIVE_STREAM"}))
            media = [p for _, p in self.commands(tv, MEDIA) if p["type"] == "LOAD"][-1]["media"]
            self.assertEqual((media["contentId"], media["contentType"], media["streamType"]), (uri, content_type, "LIVE"))

    def test_play_uri_takes_plain_http_only_from_this_network_and_only_when_allowed(self):
        tv = self.device()
        local = {"uri": "http://192.168.1.20:8080/live.m3u8", "sourceType": "LIVE_STREAM"}
        w, (native,) = self.started(tv)
        self.assertEqual(self.error(w.dispatch(native, "media-player/play-uri", local))[0], "INVALID_PARAMS")
        w, (native,) = self.started(tv, allow_local_http=True)
        for uri in ("http://example.com/a.m3u8", "http://93.184.215.14/a.m3u8", "http://127.0.0.1/a.m3u8", "http://169.254.169.254/a", "http://nas.local/a.m3u8", "http://me:pw@192.168.1.20/a.m3u8", "file:///a.m3u8"):
            self.assertEqual(self.error(w.dispatch(native, "media-player/play-uri", {"uri": uri}))[0], "INVALID_PARAMS", uri)
        self.assertEqual(self.commands(tv), [])
        self.ok(w.dispatch(native, "media-player/play-uri", local))
        self.assertEqual(self.commands(tv, MEDIA)[-1][1]["media"]["contentId"], local["uri"])

    def test_play_uri_leaves_the_media_receiver_playing_until_stopped(self):
        tv = self.device()
        w, [native] = self.started(tv)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp3", "title": "A clip"}))
        self.settled(tv)
        self.assertEqual((tv.app["appId"], tv.media["playerState"]), (DEFAULT_MEDIA_RECEIVER, "PLAYING"), "the receiver still plays once the plugin has gone")
        session, transport = tv.app["sessionId"], tv.app["transportId"]
        self.assertNotIn(transport, tv.closes, "the plugin left the receiver's virtual connection to end with the socket")
        self.assertEqual(set(tv.closes), {"receiver-0"})
        # Reading it, as `portos devices show` does, sees it playing and leaves it playing.
        state, now = self.playing(w, native)
        self.assertEqual((state, now["active"], now["appId"], now["name"]), ("PLAYING", True, DEFAULT_MEDIA_RECEIVER, "A clip"))
        self.settled(tv)
        self.assertEqual(tv.media["playerState"], "PLAYING")
        # Pause and play keep it running too.
        self.ok(w.dispatch(native, "media-player/pause"))
        self.assertEqual(self.settled(tv).media["playerState"], "PAUSED")
        self.ok(w.dispatch(native, "media-player/play"))
        self.assertEqual(self.settled(tv).media["playerState"], "PLAYING")
        self.assertNotIn(transport, tv.closes)
        # Stop ends it: the receiver, which shows nothing but its media, quits.
        self.ok(w.dispatch(native, "media-player/stop"))
        self.assertEqual(tv.commands[-1], (RECEIVER, {"type": "STOP", "sessionId": session}))
        self.assertIsNone(self.settled(tv).app)
        self.assertEqual(self.playing(w, native), ("STOPPED", {"active": False}))

    def test_media_that_played_to_its_end_reads_as_stopped(self):
        tv = self.device()
        w, [native] = self.started(tv)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp3"}))
        self.assertEqual(self.playing(w, native)[0], "PLAYING")
        self.settled(tv)  # Without close_when_done nothing watches the clip.
        tv.finish_media()
        # The receiver stays, on its idle screen, until something stops it.
        self.assertEqual(self.playing(w, native), ("STOPPED", {"active": True, "appId": DEFAULT_MEDIA_RECEIVER, "name": "Default Media Receiver"}))
        self.assertEqual(self.settled(tv).app["appId"], DEFAULT_MEDIA_RECEIVER)
        self.assertEqual(w.routes()[native]["availability"], "ready")
        self.assertEqual([p["type"] for _, p in tv.commands], ["LAUNCH", "LOAD"], "reading sent no command")

    def test_the_fake_media_receiver_quits_when_its_last_sender_closes(self):
        # What the plugin must not do, shown on the fake so the tests above
        # are not passing on a receiver that never quits.
        tv = self.device()
        tv.run_app(app_id=DEFAULT_MEDIA_RECEIVER, name="Default Media Receiver")
        transport = tv.app["transportId"]
        a, b = castv2.Connection("127.0.0.1", tv.port, 3), castv2.Connection("127.0.0.1", tv.port, 3)
        self.addCleanup(a.close)
        self.addCleanup(b.close)
        a.join(transport)
        b.join(transport)
        self.wait_for(lambda: len(tv.senders.get(transport, ())) == 2)
        a._send(transport, CONNECTION, {"type": "CLOSE"})
        self.wait_for(lambda: tv.closes.count(transport) == 1)
        self.assertIsNotNone(tv.app, "another sender is still connected")
        b._send(transport, CONNECTION, {"type": "CLOSE"})
        self.wait_for(lambda: tv.app is None)
        self.assertIsNone(tv.media)

    def watching(self, tv):
        """Waits until the only connection left to the device is the watch's."""
        self.wait_for(lambda: tv.open == 1)

    def stops(self, tv):
        return [p for ns, p in tv.commands if ns == RECEIVER and p["type"] == "STOP"]

    def test_close_when_done_stops_the_receiver_when_its_clip_ends(self):
        tv = self.device()
        w, [native] = self.started(tv, close_when_done=True)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp4", "title": "A clip"}))
        session = tv.app["sessionId"]
        self.watching(tv)
        # The watch answers the device's heartbeat, so the device keeps it.
        pongs = tv.pongs
        tv.ping()
        self.wait_for(lambda: tv.pongs > pongs)
        self.assertEqual(self.playing(w, native)[0], "PLAYING")
        self.assertEqual(self.stops(tv), [])
        tv.finish_media()
        self.wait_for(lambda: tv.app is None)
        self.assertEqual(tv.commands[-1], (RECEIVER, {"type": "STOP", "sessionId": session}))
        self.settled(tv)
        self.assertEqual(set(tv.closes), {"receiver-0"}, "no CLOSE to the app")
        # The watch reports the device's new state, and reading it agrees.
        while w.notification("attributes/changed")["params"]["attributes"]["now-playing"] != {"active": False}:
            pass
        self.assertEqual(self.playing(w, native), ("STOPPED", {"active": False}))
        self.assertEqual([p["type"] for _, p in tv.commands], ["LAUNCH", "LOAD", "STOP"])

    def test_close_when_done_sends_nothing_when_the_clip_ends_otherwise(self):
        tv = self.device()
        w, [native] = self.started(tv, close_when_done=True)
        for reason in ("CANCELLED", "INTERRUPTED", "ERROR"):
            with self.subTest(reason=reason):
                # After the first, play-uri reuses the receiver this plugin launched, and still watches.
                self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp4"}))
                self.watching(tv)
                tv.finish_media(reason)
                self.settled(tv)
                self.assertEqual(self.stops(tv), [])
                self.assertEqual(tv.app["appId"], DEFAULT_MEDIA_RECEIVER)
        self.assertEqual([p["type"] for _, p in tv.commands], ["LAUNCH", "LOAD", "LOAD", "LOAD"])

    def test_close_when_done_leaves_an_app_that_took_over_alone(self):
        tv = self.device()
        w, [native] = self.started(tv, close_when_done=True)
        # Another app is started from a phone mid-clip; its media then ends.
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp4"}))
        self.watching(tv)
        tv.run_app()
        self.settled(tv)
        tv.finish_media()
        self.assertEqual((self.stops(tv), tv.app["appId"]), ([], "233637DE"))
        # Another sender loads its own media into the receiver mid-clip.
        self.ok(w.dispatch(native, "media-player/stop"))
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp4"}))
        self.watching(tv)
        stops = len(self.stops(tv))
        castv2.load("127.0.0.1", tv.port, 3, {"contentId": "https://example.com/other.mp4", "contentType": "video/mp4", "streamType": "BUFFERED"})
        self.settled(tv)
        tv.finish_media()
        self.assertEqual(len(self.stops(tv)), stops)
        self.assertEqual(tv.app["appId"], DEFAULT_MEDIA_RECEIVER)

    def test_close_when_done_leaves_a_receiver_it_did_not_launch_alone(self):
        tv = self.device()
        tv.run_app(app_id=DEFAULT_MEDIA_RECEIVER, name="Default Media Receiver")
        w, [native] = self.started(tv, close_when_done=True)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp4"}))
        self.settled(tv)
        tv.finish_media()
        self.assertEqual((self.stops(tv), self.settled(tv).app["appId"]), ([], DEFAULT_MEDIA_RECEIVER))

    def test_a_second_play_uri_replaces_the_watch(self):
        tv = self.device()
        w, [native] = self.started(tv, close_when_done=True)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/one.mp4"}))
        self.watching(tv)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/two.mp4"}))
        self.watching(tv)
        self.assertEqual(tv.media["media"]["contentId"], "https://example.com/two.mp4")
        tv.finish_media()
        self.wait_for(lambda: tv.app is None)
        self.settled(tv)
        self.assertEqual([p["type"] for _, p in tv.commands], ["LAUNCH", "LOAD", "LOAD", "STOP"])

    def test_a_pause_or_stop_through_the_plugin_ends_the_watch(self):
        tv = self.device()
        w, [native] = self.started(tv, close_when_done=True)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp4"}))
        self.watching(tv)
        self.ok(w.dispatch(native, "media-player/pause"))
        self.settled(tv)
        self.ok(w.dispatch(native, "media-player/play"))
        tv.finish_media()
        self.settled(tv)
        self.assertEqual((self.stops(tv), tv.app["appId"]), ([], DEFAULT_MEDIA_RECEIVER))

    def test_a_watch_ends_when_the_device_goes_away_or_time_runs_out(self):
        tv = self.device()
        loaded = castv2.load("127.0.0.1", tv.port, 3, {"contentId": "https://example.com/a.mp4", "contentType": "video/mp4", "streamType": "BUFFERED"}, keep=True)
        self.addCleanup(loaded.connection.close)
        self.assertTrue(loaded.launched)
        self.assertEqual(castv2.watch(loaded, threading.Event(), 0.3), "limit")
        cancelled = threading.Event()
        cancelled.set()
        self.assertEqual(castv2.watch(loaded, cancelled, 60), "cancelled")
        tv.drop_connections()
        self.assertEqual(castv2.watch(loaded, threading.Event(), 60), "gone")
        self.assertEqual(self.stops(tv), [])

    def test_worker_shutdown_ends_the_watch_and_its_thread(self):
        tv = self.device()
        w, [native] = self.started(tv, close_when_done=True)
        self.ok(w.dispatch(native, "media-player/play-uri", {"uri": "https://example.com/clip.mp4"}))
        self.watching(tv)
        self.assertEqual(w.call("instance/stop", {"instanceId": "cast"}).get("result"), {})
        self.settled(tv)  # instance/stop answered after the watch closed its connection.
        self.assertIn("result", w.call("shutdown"))
        # Its thread is not a daemon: had it outlived instance/stop, the worker would not exit.
        self.assertEqual(w.proc.wait(10), 0)
        tv.finish_media()
        self.assertEqual((self.stops(tv), tv.app["appId"]), ([], DEFAULT_MEDIA_RECEIVER))
        self.assertNotIn(b"Traceback", w.proc.stderr.read())

    def test_close_when_done_must_be_true_or_false(self):
        w = Worker(self)
        reply = w.start({"hosts": [], "close_when_done": "yes"})
        self.assertEqual(reply["error"]["data"]["type"], "INVALID_CONFIG", reply)

    def test_a_live_view_opens_the_page_and_passes_the_offer_and_the_answer(self):
        tv = self.device()
        stun = ["stun:stun.example.com:3478"]
        w, (native,) = self.started(tv, viewer_app_id=VIEWER_APP.lower(), viewer_stun=stun)
        route = w.routes()[native]
        viewer = next(i for i in route["interfaces"] if i["name"] == PREFIX + "rtc-viewer")
        self.assertEqual(viewer["configuration"]["offerModes"], ["ENDPOINT_OFFER"])
        self.assertEqual(route["attributes"]["viewing-state"], {"state": "IDLE"})

        reply = w.dispatch(native, "rtc-viewer/view-session-for-answer", {"viewId": "v1", "title": "Droid", "maxDuration": 60})
        message = reply["result"]["response"]
        self.assertEqual((message["header"]["name"], message["body"]["offer"]), ("viewing-offer-generated", {"format": "SDP", "value": "v=0 offer"}), reply)
        self.assertIn("answerDeadline", message["body"])
        launch, offer = self.commands(tv)
        self.assertEqual(launch, (RECEIVER, {"type": "LAUNCH", "appId": VIEWER_APP}))
        self.assertEqual(offer, (VIEWER, {"type": "OFFER", "viewId": "v1", "title": "Droid", "maxDuration": 60, "answerSeconds": 35, "iceServers": [{"urls": stun}]}))

        reply = w.dispatch(native, "rtc-viewer/complete-viewing-with-answer", {"viewId": "v1", "answer": {"format": "SDP", "value": "v=0 answer"}})
        self.assertEqual(reply["result"]["response"]["header"]["name"], "viewing-answer-accepted", reply)
        self.assertEqual(self.commands(tv, VIEWER)[-1][1], {"type": "ANSWER", "viewId": "v1", "sdp": "v=0 answer"})
        self.assertEqual(w.notification("attributes/changed")["params"]["attributes"]["viewing-state"], {"state": "PLAYING", "viewId": "v1"})
        self.assertNotIn(tv.app["transportId"], tv.closes)  # A CLOSE would end the page.

        # Another view's ID closes nothing; this one's closes the page.
        self.ok(w.dispatch(native, "rtc-viewer/stop-viewing", {"viewId": "other"}))
        self.assertIsNotNone(tv.app)
        self.ok(w.dispatch(native, "rtc-viewer/stop-viewing", {"viewId": "v1"}))
        self.assertIsNone(tv.app)
        self.ok(w.dispatch(native, "rtc-viewer/stop-viewing", {"viewId": "v1"}))

    def test_a_live_view_that_cannot_go_on_says_why(self):
        tv = self.device()
        w, (native,) = self.started(tv, viewer_app_id=VIEWER_APP)
        answer = {"viewId": "v1", "answer": {"format": "SDP", "value": "v=0"}}
        for ref, bad in (
            ("view-session-for-answer", {}),
            ("view-session-for-answer", {"viewId": "v1", "maxDuration": 0}),
            ("complete-viewing-with-answer", {"viewId": "v1"}),
            ("stop-viewing", {"viewId": "x" * 65}),
        ):
            self.assertEqual(self.error(w.dispatch(native, "rtc-viewer/" + ref, bad))[0], "INVALID_PARAMS", bad)
        self.assertEqual(self.error(w.dispatch(native, "rtc-viewer/complete-viewing-with-answer", answer)), ("CONFLICT", "NO_VIEW"))
        self.assertEqual(self.commands(tv), [])
        self.assertIn("result", w.dispatch(native, "rtc-viewer/view-session-for-answer", {"viewId": "v2"}))
        self.assertEqual(self.error(w.dispatch(native, "rtc-viewer/complete-viewing-with-answer", answer)), ("CONFLICT", "NO_VIEW"))
        tv.refuse_next = "NO_WEBRTC"
        self.assertEqual(self.error(w.dispatch(native, "rtc-viewer/view-session-for-answer", {"viewId": "v3"})), ("UNAVAILABLE", "NO_WEBRTC"))

    def test_without_a_page_no_device_shows_a_live_view(self):
        tv = self.device()
        w, (native,) = self.started(tv)
        self.assertNotIn(PREFIX + "rtc-viewer", [i["name"] for i in w.routes()[native]["interfaces"]])
        self.assertEqual(self.error(w.dispatch(native, "rtc-viewer/view-session-for-answer", {"viewId": "v1"}))[0], "UNSUPPORTED")
        for bad in ({"viewer_app_id": "nope"}, {"viewer_stun": ["turn:relay.example.com"]}):
            self.assertEqual(self.error(Worker(self).start(dict({"hosts": [tv.host]}, **bad)))[0], "INVALID_CONFIG", bad)

    def test_a_refused_command_changed_nothing_and_a_lost_answer_is_outcome_unknown(self):
        tv = self.device()
        w, [native] = self.started(tv)
        tv.refuse_next = "INVALID_REQUEST"
        self.assertEqual(self.error(w.dispatch(native, "speaker/set-volume", {"volume": 10})), ("UNAVAILABLE", "INVALID_REQUEST"))
        tv.drop_next = True
        self.assertEqual(self.error(w.dispatch(native, "speaker/set-volume", {"volume": 10}))[0], "OUTCOME_UNKNOWN")

    def test_an_unreachable_device_is_unavailable(self):
        tv = self.device()
        w, [native] = self.started(tv)
        tv.stop()
        self.assertEqual(self.error(w.dispatch(native, "speaker/set-volume", {"volume": 10})), ("UNAVAILABLE", "DEVICE_UNREACHABLE"))
        self.assertEqual(w.routes()[native]["availability"], "unavailable")
        self.assertEqual(self.error(w.call("attributes/query", {"instanceId": "cast", "nativeId": native}))[0], "UNAVAILABLE")

    def test_two_devices_are_two_routes(self):
        a, b = self.device(volume=0.1), self.device(volume=0.9)
        w, natives = self.started(a, b)
        volumes = sorted(r["attributes"]["volume"]["value"] for r in w.routes().values())
        self.assertEqual(volumes, [10, 90])
        self.assertEqual(self.error(w.dispatch("no-such-device", "media-player/stop"))[0], "NOT_FOUND")

    def test_bad_hosts_are_invalid_config(self):
        w = Worker(self)
        reply = w.start({"hosts": "192.168.1.30"})
        self.assertEqual(reply["error"]["data"]["type"], "INVALID_CONFIG", reply)


class DiscoveryTests(unittest.TestCase):
    def test_devices_answering_mdns_are_found_once_each(self):
        responder = FakeResponder(
            [("5fbcb5064e9bb44467f9b9657e048126", "192.168.1.71", 8009, "Living Room TV", "Smart TV"), ("2d87", "192.168.1.75", 32123, "Office group", "Google Cast Group")]
        ).start()
        self.addCleanup(responder.stop)
        found = cast_discovery.discover(timeout=1.0, address=responder.address)
        self.assertEqual(
            found,
            [
                {"address": "192.168.1.71", "port": 8009, "id": "5fbcb5064e9bb44467f9b9657e048126", "name": "Living Room TV", "model": "Smart TV", "capabilities": 201221},
                {"address": "192.168.1.75", "port": 32123, "id": "2d87", "name": "Office group", "model": "Google Cast Group", "capabilities": 201221},
            ],
        )

    def test_a_lost_query_is_asked_again(self):
        responder = FakeResponder([("abc", "192.168.1.71", 8009, "Living Room TV", "Smart TV")], ignore=1).start()
        self.addCleanup(responder.stop)
        found = cast_discovery.discover(timeout=1.8, address=responder.address)
        self.assertEqual([d["name"] for d in found], ["Living Room TV"])
        self.assertGreaterEqual(responder.queries, 2)

    def test_the_kind_of_device_comes_from_its_model_and_capabilities(self):
        import importlib.util

        sys.path.insert(0, str(SDK.parent))
        # Loaded by path: another plugin's tests may have imported a `worker` already.
        spec = importlib.util.spec_from_file_location("google_cast_worker", PLUGIN / "worker.py")
        worker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(worker)

        kind = lambda model, ca=0: worker.ontological_types(worker.Device("n", "h", 8009, "x", model, ca))  # noqa: E731
        self.assertEqual(kind("Chromecast", 201221), ["STREAMING_DEVICE"])
        self.assertEqual(kind("Google TV Streamer", 201221), ["STREAMING_DEVICE"])
        self.assertEqual(kind("BRAVIA 4K VH2", 201221), ["TELEVISION"])
        self.assertEqual(kind("Chromecast Audio", 2052), ["SPEAKER"])
        self.assertEqual(kind("Nest Audio", 198660), ["SPEAKER"])
        self.assertEqual(kind(""), ["SPEAKER"])

        # The model mDNS gives goes with the route; a device given by address has none.
        tv = worker.device_route("n", worker.Device("n", "h", 8009, "Living Room TV", "BRAVIA 4K VH2", 201221))
        self.assertEqual((tv["model"], tv.get("manufacturer")), ("BRAVIA 4K VH2", None))
        self.assertNotIn("model", worker.device_route("n", worker.Device("n", "h", 8009, "x")))

        # Its MAC address is the neighbor table's; until it has one, there is none.
        from unittest import mock

        device = worker.Device("n", "192.0.2.71", 8009, "Living Room TV")
        self.assertNotIn("macAddresses", worker.device_route("n", device))
        with mock.patch.object(worker, "neighbor_mac", side_effect=["00:1a:11:00:00:71", None]) as table:
            worker.look_up_mac(device)
            worker.look_up_mac(device)
        table.assert_called_with("192.0.2.71")
        self.assertEqual(worker.device_route("n", device)["macAddresses"], ["00:1a:11:00:00:71"], "kept when the table forgets it")

    def test_nothing_answering_is_an_empty_list(self):
        responder = FakeResponder([]).start()
        self.addCleanup(responder.stop)
        self.assertEqual(cast_discovery.discover(timeout=0.5, address=responder.address), [])


if __name__ == "__main__":
    unittest.main()
