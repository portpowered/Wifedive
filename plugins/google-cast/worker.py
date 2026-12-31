"""Google Cast: each Cast device on the local network (a Chromecast, a TV
with Chromecast built in, a Cast speaker or speaker group) becomes a Port OS
device with the canonical speaker and media-player interfaces.

Local only: devices are found with mDNS and controlled over the Cast
protocol on the LAN; nothing goes to Google. Config: ``hosts`` (optional
addresses; when absent, devices are discovered), ``discovery_timeout_ms``,
``request_timeout_ms``, ``poll_interval_ms`` (0 turns polling off),
``close_when_done`` (stop the Default Media Receiver when a ``play-uri``
clip plays to its end, so the TV goes back to its home screen),
``allow_local_http`` (play-uri also takes plain HTTP from a private address),
``viewer_app_id`` (the live view page's Cast application ID, which makes a
device with a screen an ``rtc-viewer``) and ``viewer_stun`` (STUN servers for it).

A device's native ID is its Cast ID, so it survives the device changing its
IP address or name.
"""

import asyncio
import datetime
import ipaddress
import json
import mimetypes
import posixpath
import re
import sys
import threading
import urllib.parse
import urllib.request
from typing import Any, Dict, List, Optional, Tuple

import cast_discovery
import castv2
from castv2 import CastError
from portos_sdk import (
    CAPABILITY_PREFIX,
    CONFLICT,
    INVALID_CONFIG,
    INVALID_PARAMS,
    NOT_FOUND,
    OUTCOME_UNKNOWN,
    UNAVAILABLE,
    UNSUPPORTED,
    Instance,
    RpcError,
    message,
    neighbor_mac,
    route,
    run,
)

VERSION = "0.1.0"
# Cast playerState -> Port OS playback-state.
PLAYBACK = {"PLAYING": "PLAYING", "PAUSED": "PAUSED", "BUFFERING": "LOADING", "LOADING": "LOADING", "IDLE": "STOPPED"}


# Cast capability bits (the mDNS ``ca`` field): the device has video out.
VIDEO_OUT = 0x1
# close_when_done: how long past the media's own length to keep watching,
# and how long to watch media of unknown length (a live stream).
WATCH_MARGIN_S = 600.0
WATCH_UNKNOWN_S = 3600.0
# rtc-viewer: how long the page waits for the answer to its offer, and how
# long opening the page and making the offer may take.
ANSWER_S = 30
OPEN_VIEW_S = 25.0
MAX_VIEW_S = 3600
MAX_SDP = 48 * 1024
# Adaptive streaming manifests, by file extension. Python's own table differs
# between versions and systems and lacks DASH, and the media receiver chooses
# its player by this type.
STREAM_TYPES = {".m3u8": "application/x-mpegurl", ".mpd": "application/dash+xml"}


class Device:
    def __init__(self, native: str, host: str, port: int, name: str, model: str = "", capabilities: int = 0) -> None:
        self.native = native
        self.host = host
        self.port = port
        self.name = name
        self.model = model
        self.capabilities = capabilities
        self.viewer = False  # it can open the live view page
        self.status: Optional[Dict[str, Any]] = None  # last read; None while unreachable
        self.mac: Optional[str] = None  # from this computer's neighbor table

    def same(self, other: "Device") -> bool:
        return (self.host, self.port, self.name, self.mac) == (other.host, other.port, other.name, other.mac)


def route_safe(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")[:63].strip("-")


def split_host(text: str) -> Tuple[str, int]:
    host, sep, port = text.strip().rpartition(":")
    if sep and port.isdigit() and host and not host.endswith(":"):
        return host.strip("[]"), int(port)
    return text.strip().strip("[]"), cast_discovery.DEFAULT_PORT


def identify(host: str, port: int, timeout: float) -> Device:
    """A configured device's Cast ID and name from its setup API (port
    8008). Devices without one (speaker groups) are named by address."""
    try:
        url = f"http://{host}:8008/setup/eureka_info?params=name,ssdp_udn"
        with urllib.request.urlopen(url, timeout=timeout) as reply:  # noqa: S310 - local device, fixed path
            info = json.loads(reply.read(65536))
        udn = str(info.get("ssdp_udn") or "").replace("-", "")
        if udn:
            return Device(route_safe(udn), host, port, str(info.get("name") or host))
    except (OSError, ValueError):
        pass
    return Device(route_safe(f"host-{host}-{port}"), host, port, host)


def ontological_types(device: Device) -> List[str]:
    """What kind of device it is, from its model and capabilities: a
    Chromecast or Google TV Streamer plugged into a screen, a TV with
    Chromecast built in (video out), or else a speaker. A device given by
    address (``hosts``) reports neither, so it is a speaker."""
    model = device.model.lower()
    if "audio" not in model and ("chromecast" in model or "streamer" in model):
        return ["STREAMING_DEVICE"]
    if device.capabilities & VIDEO_OUT:
        return ["TELEVISION"]
    return ["SPEAKER"]


def has_volume(device: Device) -> bool:
    volume = (device.status or {}).get("volume") or {}
    return volume.get("controlType") != "fixed"


def interfaces(device: Device) -> Dict[str, Any]:
    result: Dict[str, Any] = {"media-player": "1.0"}
    if has_volume(device):
        result["speaker"] = "1.0"
    if device.viewer:
        result["rtc-viewer"] = {
            "version": "1.0",
            "messages": ["view-session-for-answer", "complete-viewing-with-answer", "stop-viewing"],
            "configuration": {
                "supportedStreams": [
                    {"id": "video", "mediaKind": "VIDEO", "direction": "RECVONLY", "codecs": ["video/H264"]},
                    {"id": "audio", "mediaKind": "AUDIO", "direction": "RECVONLY", "codecs": ["audio/opus"]},
                ],
                "iceMode": "FULL_OFFER",
                "offerModes": ["ENDPOINT_OFFER"],
            },
        }
    return result


def attributes(device: Device) -> Dict[str, Any]:
    status = device.status
    if status is None:
        return {}
    attrs: Dict[str, Any] = {}
    volume = status.get("volume") or {}
    if has_volume(device) and isinstance(volume.get("level"), (int, float)):
        attrs["volume"] = {"value": max(0, min(100, round(float(volume["level"]) * 100)))}
    if has_volume(device) and isinstance(volume.get("muted"), bool):
        attrs["muted"] = {"value": volume["muted"]}
    app, media = status.get("app"), status.get("media")
    state = PLAYBACK.get(str((media or {}).get("playerState")), "STOPPED") if media else "STOPPED"
    attrs["playback-state"] = {"value": state}
    now: Dict[str, Any] = {"active": app is not None}
    if app is not None:
        if app.get("appId"):
            now["appId"] = str(app["appId"])
        title = (((media or {}).get("media") or {}).get("metadata") or {}).get("title")
        name = title or app.get("displayName")
        if name:
            now["name"] = str(name)
        position = (media or {}).get("currentTime")
        if isinstance(position, (int, float)) and position >= 0:
            now["positionMs"] = int(position * 1000)
    attrs["now-playing"] = now
    if device.viewer:
        shown = status.get("viewer") or {}
        state = shown.get("state")
        viewing: Dict[str, Any] = {"state": state if state in ("CONNECTING", "PLAYING") else "IDLE"}
        if viewing["state"] != "IDLE" and shown.get("viewId"):
            viewing["viewId"] = str(shown["viewId"])
        attrs["viewing-state"] = viewing
    return attrs


def device_route(native: str, device: Device) -> Dict[str, Any]:
    """The route for one device. Its model is the one mDNS gives (``md``);
    Cast says nothing about the manufacturer. Its MAC address is the one
    this computer's neighbor table holds for it: some devices, such as
    Google TVs, report all zeros for their own."""
    return route(
        native,
        device.name,
        interfaces(device),
        attributes=attributes(device),
        availability="ready" if device.status is not None else "unavailable",
        ontological_types=ontological_types(device),
        model=device.model or None,
        mac_addresses=[device.mac],
    )


def look_up_mac(device: Device) -> None:
    """Reads the device's MAC from this computer's neighbor table, keeping
    the one known when the table has none now. Blocking."""
    device.mac = neighbor_mac(device.host) or device.mac


def number(body: Dict[str, Any], key: str, low: Optional[float] = None, high: Optional[float] = None) -> float:
    value = body.get(key)
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise RpcError(INVALID_PARAMS, f"{key} must be a number")
    if (low is not None and value < low) or (high is not None and value > high):
        raise RpcError(INVALID_PARAMS, f"{key} must be from {low:g} to {high:g}")
    return float(value)


def body_of(msg: Dict[str, Any]) -> Dict[str, Any]:
    body = msg.get("body")
    return body if isinstance(body, dict) else {}


def on_this_network(host: str) -> bool:
    """Whether ``host`` is a private IPv4 address, written as one."""
    try:
        address = ipaddress.IPv4Address(host)
    except ValueError:
        return False
    return address.is_private and not (address.is_loopback or address.is_link_local or address.is_unspecified)


def media_for(body: Dict[str, Any], local_http: bool = False) -> Tuple[Dict[str, Any], float]:
    """The Cast media description for a play-uri body, and its start offset.
    ``local_http``: plain HTTP is taken from an address on this network."""
    uri = body.get("uri")
    if not isinstance(uri, str) or not uri:
        raise RpcError(INVALID_PARAMS, "uri is required")
    parts = urllib.parse.urlsplit(uri)
    local = local_http and parts.scheme == "http" and on_this_network(parts.hostname or "")
    if not local and (parts.scheme != "https" or not parts.hostname):
        raise RpcError(INVALID_PARAMS, "uri must be a public https:// address")
    if parts.username or parts.password:
        raise RpcError(INVALID_PARAMS, "uri must not carry credentials")
    source = body.get("sourceType", "FILE")
    if source not in ("FILE", "LIVE_STREAM"):
        raise RpcError(INVALID_PARAMS, "sourceType must be FILE or LIVE_STREAM")
    offset = body.get("offsetInMilliseconds", 0)
    if isinstance(offset, bool) or not isinstance(offset, int) or offset < 0:
        raise RpcError(INVALID_PARAMS, "offsetInMilliseconds must be a whole number of milliseconds, 0 or more")
    extension = posixpath.splitext(parts.path)[1].lower()
    content_type = STREAM_TYPES.get(extension) or mimetypes.guess_type(parts.path)[0] or "audio/mpeg"
    media: Dict[str, Any] = {
        "contentId": uri,
        "contentType": content_type,
        "streamType": "LIVE" if source == "LIVE_STREAM" else "BUFFERED",
        "metadata": {"metadataType": 0},
    }
    title = body.get("title")
    if isinstance(title, str) and title:
        media["metadata"]["title"] = title[:200]
    return media, offset / 1000


def view_id_of(body: Dict[str, Any]) -> str:
    view_id = body.get("viewId")
    if not isinstance(view_id, str) or not 0 < len(view_id) <= 64:
        raise RpcError(INVALID_PARAMS, "viewId must be 1 to 64 characters")
    return view_id


def view_reply(name: str, body: Dict[str, Any]) -> Dict[str, Any]:
    return {"header": {"namespace": CAPABILITY_PREFIX + "rtc-viewer", "name": name, "version": "1.0"}, "body": body}


def watch_limit(loaded: castv2.Loaded, offset: float) -> float:
    """How long to watch a clip for its end: its remaining length plus a
    margin (for buffering and pauses), or an hour when its length is unknown."""
    if loaded.duration is None:
        return WATCH_UNKNOWN_S
    return max(loaded.duration - offset, 0.0) + WATCH_MARGIN_S


class Watch:
    """A thread watching one device's ``play-uri`` clip, to stop the Default
    Media Receiver when the clip ends (``close_when_done``)."""

    def __init__(self, thread: threading.Thread, cancel: threading.Event) -> None:
        self.thread = thread
        self.cancel = cancel


class Cast(Instance):
    def __init__(self) -> None:
        self.ctx: Any = None
        self.devices: Dict[str, Device] = {}
        self.hosts: Optional[List[Tuple[str, int]]] = None  # configured; None means discover
        self.discovery_timeout = 3.0
        self.timeout = 5.0
        self.revision = 1
        self.poller: Optional["asyncio.Task[None]"] = None
        self.problem: Optional[str] = None  # why the last look for devices failed
        self.close_when_done = False
        self.allow_local_http = False
        self.viewer_app: Optional[str] = None
        self.viewer_stun: List[str] = []
        self.watches: Dict[str, Watch] = {}  # native ID -> the watch on its clip; at most one each
        self.launched: Dict[str, str] = {}  # native ID -> the media receiver session this plugin last launched there
        self.retired: List[Watch] = []  # watches replaced without waiting for them, joined on stop

    async def validate_config(self, config):
        hosts = config.get("hosts")
        if hosts is not None and (not isinstance(hosts, list) or not all(isinstance(h, str) and h.strip() for h in hosts)):
            raise RpcError(INVALID_CONFIG, "hosts must be a list of addresses, such as [\"192.168.1.30\"]")
        if not isinstance(config.get("close_when_done", False), bool):
            raise RpcError(INVALID_CONFIG, "close_when_done must be true or false")
        if not isinstance(config.get("allow_local_http", False), bool):
            raise RpcError(INVALID_CONFIG, "allow_local_http must be true or false")
        app_id = config.get("viewer_app_id")
        if app_id is not None and (not isinstance(app_id, str) or not re.fullmatch(r"[0-9A-Fa-f]{8}", app_id)):
            raise RpcError(INVALID_CONFIG, "viewer_app_id must be the 8 letters and digits the Google Cast SDK Developer Console shows")
        stun = config.get("viewer_stun", [])
        if not isinstance(stun, list) or not all(isinstance(u, str) and re.fullmatch(r"stun:[A-Za-z0-9.-]+(:[0-9]+)?", u) for u in stun):
            raise RpcError(INVALID_CONFIG, "viewer_stun must be a list of addresses such as \"stun:stun.example.com:3478\"")

    async def start(self, ctx, config):
        self.ctx = ctx
        await self.validate_config(config)
        if config.get("hosts") is not None:
            self.hosts = [split_host(h) for h in config["hosts"]]
        self.discovery_timeout = config.get("discovery_timeout_ms", 3000) / 1000
        self.timeout = config.get("request_timeout_ms", 5000) / 1000
        self.close_when_done = config.get("close_when_done", False)
        self.allow_local_http = config.get("allow_local_http", False)
        self.viewer_app = str(config["viewer_app_id"]).upper() if config.get("viewer_app_id") else None
        self.viewer_stun = config.get("viewer_stun", [])
        await self.refresh()
        interval = config.get("poll_interval_ms", 15000) / 1000
        if interval > 0:
            self.poller = asyncio.ensure_future(self.poll(interval))

    async def stop(self):
        if self.poller is not None:
            self.poller.cancel()
            self.poller = None
        # Every watch ends, sending nothing, and its thread is joined, so
        # none outlives the worker. A watch wakes every quarter second; one
        # busy stopping a receiver finishes within the request timeout.
        watches, self.watches, self.retired = list(self.watches.values()) + self.retired, {}, []
        for watch in watches:
            watch.cancel.set()
        for watch in watches:
            await asyncio.to_thread(watch.thread.join)

    async def health(self):
        if self.problem is not None:
            return {"status": "degraded", "detail": self.problem}
        return {"status": "ok"}

    async def call(self, fn, *args, **kwargs):
        return await asyncio.to_thread(fn, *args, **kwargs)

    async def find_devices(self) -> Dict[str, Device]:
        if self.hosts is not None:
            found = [await self.call(identify, host, port, self.timeout) for host, port in self.hosts]
        else:
            answers = await self.call(cast_discovery.discover, self.discovery_timeout)
            found = [
                Device(route_safe(str(a["id"])) or route_safe(f"host-{a['address']}-{a['port']}"), str(a["address"]), int(a["port"]), str(a["name"]), str(a["model"]), int(a.get("capabilities") or 0))  # type: ignore[arg-type]
                for a in answers
            ]
        devices: Dict[str, Device] = {}
        for device in found:
            # Only mDNS says whether a device has a screen; one given in
            # ``hosts`` is taken to have one when the page is configured.
            device.viewer = self.viewer_app is not None and (self.hosts is not None or bool(device.capabilities & VIDEO_OUT))
            devices.setdefault(device.native, device)
        return devices

    async def refresh(self) -> bool:
        """Looks for devices, then reads each one's status. True when the
        set of devices or their names changed."""
        found = await self.find_devices()
        if self.hosts is None:
            # mDNS answers can be lost, so a device that did not answer this
            # time is kept; reading it shows whether it is still there.
            found = dict(self.devices, **found)
        self.problem = None if found else "no Cast device answered on the local network"
        for native, device in found.items():
            known = self.devices.get(native)
            if known is not None and known is not device:
                device.status, device.mac = known.status, known.mac
        await asyncio.gather(*(self.call(look_up_mac, d) for d in found.values()))
        changed = list(found) != list(self.devices) or any(not found[n].same(self.devices[n]) for n in found)
        self.devices = found
        await asyncio.gather(*(self.read(n, quiet=True) for n in list(self.devices)))
        return changed

    async def read(self, native: str, quiet: bool = False) -> Device:
        """Reads the device's status; while it cannot be reached its status
        is None (or, with ``quiet``, the error is not raised)."""
        device = await self.find(native)
        try:
            device.status = await self.call(castv2.read_status, device.host, device.port, self.timeout, self.viewer_app)
        except CastError as e:
            device.status = None
            if not quiet:
                raise RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason="DEVICE_UNREACHABLE") from None
        return device

    async def poll(self, interval: float) -> None:
        """Picks up devices coming and going, and changes made elsewhere
        (a remote, a phone)."""
        while True:
            await asyncio.sleep(interval)
            before = {n: (d.status is not None, interfaces(d), attributes(d)) for n, d in self.devices.items()}
            try:
                changed = await self.refresh()
            except Exception as e:  # noqa: BLE001 - keep polling whatever one round hit
                print(f"google-cast: poll failed: {e}", file=sys.stderr)
                continue
            now = {n: (d.status is not None, interfaces(d), attributes(d)) for n, d in self.devices.items()}
            if changed or any(n in before and before[n][:2] != now[n][:2] for n in now):
                self.routes_revision += 1
                await self.ctx.routes_changed(self.routes_revision)
            for n, (_, _, attrs) in now.items():
                if n in before and before[n][2] != attrs and attrs:
                    self.revision += 1
                    await self.ctx.publish_attributes(n, self.revision, attrs)

    async def enumerate_routes(self):
        return [device_route(n, d) for n, d in self.devices.items()]

    async def find(self, native: str) -> Device:
        if native not in self.devices:
            await self.refresh()
        if native not in self.devices:
            raise RpcError(NOT_FOUND, f"no Cast device {native!r} on the local network")
        return self.devices[native]

    async def query_attributes(self, native_id, names):
        return attributes(await self.read(native_id))

    async def command(self, native: str, fn, *args, **kwargs) -> Any:
        """Runs a command, then reports the device's new attributes."""
        device = await self.find(native)
        try:
            result = await self.call(fn, device.host, device.port, self.timeout, *args, **kwargs)
        except CastError as e:
            raise command_error(device, e) from None
        await self.report(native)
        return result

    async def report(self, native: str) -> None:
        """Reads the device and publishes its attributes. A device that
        cannot be read now is left to the next poll or query."""
        try:
            device = await self.read(native)
        except RpcError:
            return
        self.revision += 1
        await self.ctx.publish_attributes(native, self.revision, attributes(device))

    async def end_watch(self, native: str) -> None:
        """Ends the device's watch, if it has one, sending nothing."""
        watch = self.watches.pop(native, None)
        if watch is not None:
            watch.cancel.set()
            # Kept until it is joined, so stop() still joins it if this
            # request is cancelled meanwhile.
            self.retired = [w for w in self.retired if w.thread.is_alive()] + [watch]
            await asyncio.to_thread(watch.thread.join)

    def start_watch(self, native: str, device: Device, loaded: castv2.Loaded, offset: float) -> None:
        """Watches the clip ``loaded`` started, on its connection, when this
        plugin launched the media receiver it plays in; otherwise closes the
        connection. Replaces the device's earlier watch. Runs without
        awaiting, so the connection always ends up watched or closed."""
        connection = loaded.connection
        assert connection is not None
        if loaded.launched and loaded.session:
            self.launched[native] = loaded.session
        ours = bool(loaded.session) and self.launched.get(native) == loaded.session
        if not ours or loaded.media_session is None:
            connection.close()
            return
        earlier = self.watches.pop(native, None)
        if earlier is not None:
            # Another play-uri's, made meanwhile: it ends on its own and is
            # joined when the worker stops.
            earlier.cancel.set()
            self.retired = [w for w in self.retired if w.thread.is_alive()] + [earlier]
        loop = asyncio.get_running_loop()
        cancel = threading.Event()
        limit = watch_limit(loaded, offset)
        thread = threading.Thread(target=self.watch, args=(loop, native, device.name, loaded, cancel, limit), name=f"google-cast-watch-{native}")
        self.watches[native] = Watch(thread, cancel)
        thread.start()

    def watch(self, loop: asyncio.AbstractEventLoop, native: str, name: str, loaded: castv2.Loaded, cancel: threading.Event, limit: float) -> None:
        """A watch's thread: waits for the clip to end, stops the receiver
        if it played to its end, and reports the device's new state."""
        try:
            outcome = castv2.watch(loaded, cancel, limit)
        except CastError as e:
            print(f"google-cast: {name}: stopping the media receiver after its clip ended failed: {e.message}", file=sys.stderr)
            return
        finally:
            if loaded.connection is not None:
                loaded.connection.close()
        if outcome == "stopped" and not cancel.is_set():
            report = self.report(native)
            try:
                asyncio.run_coroutine_threadsafe(report, loop)
            except RuntimeError:
                report.close()  # The worker is stopping.

    async def speaker(self, native: str) -> Device:
        device = await self.read(native)
        if not has_volume(device):
            raise RpcError(UNSUPPORTED, f"{device.name} has a fixed volume")
        return device

    @message("speaker/set-volume")
    async def set_volume(self, native, msg):
        volume = number(body_of(msg), "volume", 0, 100)
        await self.speaker(native)
        await self.command(native, castv2.set_volume, level=volume / 100)

    @message("speaker/adjust-volume")
    async def adjust_volume(self, native, msg):
        delta = number(body_of(msg), "volumeDelta", -100, 100)
        device = await self.speaker(native)
        level = float(((device.status or {}).get("volume") or {}).get("level") or 0.0)
        await self.command(native, castv2.set_volume, level=max(0.0, min(1.0, level + delta / 100)))

    @message("speaker/set-mute")
    async def set_mute(self, native, msg):
        mute = body_of(msg).get("mute")
        if not isinstance(mute, bool):
            raise RpcError(INVALID_PARAMS, "mute must be true or false")
        await self.speaker(native)
        await self.command(native, castv2.set_volume, muted=mute)

    async def transport(self, native: str, kind: str) -> None:
        if kind in ("PAUSE", "STOP"):
            # An explicit pause or stop ends close_when_done's watch: the
            # clip is the caller's to resume or end now.
            await self.end_watch(native)
        if not await self.command(native, castv2.media_command, kind) and kind != "STOP":
            name = self.devices[native].name if native in self.devices else native
            raise RpcError(CONFLICT, f"nothing is playing on {name} that can be {'resumed' if kind == 'PLAY' else 'paused'}", reason="NO_MEDIA_SESSION")

    @message("media-player/play")
    async def play(self, native, msg):
        await self.transport(native, "PLAY")

    @message("media-player/pause")
    async def pause(self, native, msg):
        await self.transport(native, "PAUSE")

    @message("media-player/stop")
    async def stop_playback(self, native, msg):
        await self.transport(native, "STOP")

    @message("media-player/play-uri")
    async def play_uri(self, native, msg):
        media, offset = media_for(body_of(msg), self.allow_local_http)
        await self.end_watch(native)
        if not self.close_when_done:
            await self.command(native, castv2.load, media, offset)
            return
        device = await self.find(native)
        try:
            loaded = await self.call(castv2.load, device.host, device.port, self.timeout, media, offset, keep=True)
        except CastError as e:
            raise command_error(device, e) from None
        self.start_watch(native, device, loaded, offset)
        await self.report(native)

    async def viewer(self, native: str) -> Device:
        device = await self.find(native)
        if not device.viewer:
            raise RpcError(UNSUPPORTED, f"{device.name} cannot show a live view")
        return device

    @message("rtc-viewer/view-session-for-answer")
    async def view_for_answer(self, native, msg):
        body = body_of(msg)
        view_id = view_id_of(body)
        duration = body.get("maxDuration", MAX_VIEW_S)
        if isinstance(duration, bool) or not isinstance(duration, int) or not 1 <= duration <= MAX_VIEW_S:
            raise RpcError(INVALID_PARAMS, f"maxDuration must be a whole number of seconds from 1 to {MAX_VIEW_S}")
        if body.get("dataChannels"):
            raise RpcError(UNSUPPORTED, "the live view page opens no data channels")
        view = {"viewId": view_id, "maxDuration": duration, "answerSeconds": ANSWER_S + 5, "iceServers": [{"urls": self.viewer_stun}] if self.viewer_stun else []}
        title = body.get("title")
        if isinstance(title, str) and title:
            view["title"] = title[:80]
        device = await self.viewer(native)
        await self.end_watch(native)
        try:
            sdp = await self.call(castv2.viewer_offer, device.host, device.port, max(self.timeout, OPEN_VIEW_S), self.viewer_app, view)
        except CastError as e:
            raise command_error(device, e) from None
        deadline = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=ANSWER_S)
        # Not reported here: the caller has only so long to answer.
        return view_reply(
            "viewing-offer-generated",
            {"viewId": view_id, "offer": {"format": "SDP", "value": sdp}, "answerDeadline": deadline.strftime("%Y-%m-%dT%H:%M:%SZ")},
        )

    @message("rtc-viewer/complete-viewing-with-answer")
    async def complete_view(self, native, msg):
        body = body_of(msg)
        view_id = view_id_of(body)
        answer = body.get("answer")
        sdp = answer.get("value") if isinstance(answer, dict) and answer.get("format", "SDP") == "SDP" else None
        if not isinstance(sdp, str) or not 0 < len(sdp) <= MAX_SDP:
            raise RpcError(INVALID_PARAMS, "answer must hold an SDP answer in value")
        await self.viewer(native)
        await self.command(native, castv2.viewer_answer, self.viewer_app, view_id, sdp)
        return view_reply("viewing-answer-accepted", {"viewId": view_id})

    @message("rtc-viewer/stop-viewing")
    async def stop_view(self, native, msg):
        view_id = view_id_of(body_of(msg))
        await self.viewer(native)
        await self.command(native, castv2.viewer_stop, self.viewer_app, view_id)


def command_error(device: Device, e: CastError) -> RpcError:
    """A failed command: unknown outcome whenever the device may have acted on it."""
    if e.refusal in ("INVALID_PLAYER_STATE", "NO_VIEW", "REPLACED"):
        return RpcError(CONFLICT, f"{device.name}: {e.message}", reason=e.refusal)
    if e.refusal is not None:
        return RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason=e.refusal)
    if e.sent:
        return RpcError(OUTCOME_UNKNOWN, f"{device.name}: {e.message}; the device may have acted on it")
    return RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason="DEVICE_UNREACHABLE")


if __name__ == "__main__":
    run(Cast(), VERSION)
