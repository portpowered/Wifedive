"""Sonos: each Sonos player on the local network becomes a Port OS device
with the canonical speaker and media-player interfaces.

Local only: players are found with SSDP and controlled over their UPnP/SOAP
API on port 1400; nothing goes to Sonos. Config: ``hosts`` (optional
addresses; when absent, players are discovered), ``discovery_timeout_ms``,
``request_timeout_ms``, ``poll_interval_ms`` (0 turns polling off).

A player's native ID comes from its UDN (``RINCON_...``), so it survives the
player changing its IP address or room name. Volume and mute are each
player's own; play, pause, stop, next, previous and play-uri go to the
coordinator of the player's group, which is the one that plays for the whole
group.
"""

import asyncio
import re
import sys
import urllib.parse
from typing import Any, Dict, Iterable, List, Optional, Tuple

import sonos_discovery
import sonos_upnp
from portos_sdk import (
    CONFLICT,
    INVALID_CONFIG,
    INVALID_PARAMS,
    NOT_FOUND,
    OUTCOME_UNKNOWN,
    UNAVAILABLE,
    Instance,
    RpcError,
    message,
    neighbor_mac,
    route,
    run,
)
from sonos_upnp import UpnpError

VERSION = "0.1.0"
# AVTransport CurrentTransportState -> Port OS playback-state.
PLAYBACK = {"PLAYING": "PLAYING", "PAUSED_PLAYBACK": "PAUSED", "STOPPED": "STOPPED", "TRANSITIONING": "LOADING", "NO_MEDIA_PRESENT": "STOPPED"}
# The UPnP fault a player answers a transport command with when it cannot do
# it in its current state, such as pausing with nothing playing.
TRANSITION_NOT_AVAILABLE = 701
# How a player is told a URI is an endless MP3 stream: the scheme, then the
# whole https:// URL. With the URL's own scheme left out
# (x-rincon-mp3radio://host/path), a player fetches it over plain http.
MP3_RADIO = "x-rincon-mp3radio://"
# The audio types Sonos plays, by file extension. A fixed table rather than
# mimetypes, which reads the system's (and differs between them).
AUDIO_TYPES = {".mp3": "audio/mpeg", ".m4a": "audio/mp4", ".mp4": "audio/mp4", ".aac": "audio/aac", ".flac": "audio/flac", ".ogg": "audio/ogg", ".wav": "audio/wav"}


class Device:
    def __init__(self, native: str, host: str, port: int, name: str, model: str = "", uuid: str = "") -> None:
        self.native = native
        self.host = host
        self.port = port
        self.name = name
        self.model = model
        self.uuid = uuid
        self.group = uuid  # the UUID of its group's coordinator
        self.coordinator: Optional[Tuple[str, int]] = None  # its address; None when the player is its own coordinator
        self.hidden = False  # a bonded satellite or a bridge, not a room of its own
        self.status: Optional[Dict[str, Any]] = None  # last read; None while unreachable
        self.mac: Optional[str] = None  # from this computer's neighbor table

    def same(self, other: "Device") -> bool:
        return (self.host, self.port, self.name, self.model, self.mac) == (other.host, other.port, other.name, other.model, other.mac)

    def transport_address(self) -> Tuple[str, int]:
        return self.coordinator or (self.host, self.port)


def route_safe(text: str) -> str:
    """A native ID from a UDN: lower case, at most 128 characters, and
    nothing but letters, digits, ``_`` and ``-``."""
    return re.sub(r"[^a-z0-9_-]+", "-", text.lower()).strip("-")[:128].strip("-")


def split_host(text: str) -> Tuple[str, int]:
    host, sep, port = text.strip().rpartition(":")
    if sep and port.isdigit() and host and not host.endswith(":"):
        return host.strip("[]"), int(port)
    return text.strip().strip("[]"), sonos_upnp.DEFAULT_PORT


def identify(host: str, port: int, timeout: float, uuid: str = "") -> Device:
    """A player's ID, room name and model from its device description. A
    player that does not answer is named by address, and identified by the
    UUID discovery gave, if any."""
    try:
        info = sonos_upnp.describe(host, port, timeout)
        return Device(route_safe(info["uuid"]), host, port, info["room"][:200] or host, info["model"][:200], info["uuid"])
    except UpnpError:
        pass
    if uuid and route_safe(uuid):
        return Device(route_safe(uuid), host, port, host, uuid=uuid)
    return Device(route_safe(f"host-{host}-{port}"), host, port, host)


def attributes(device: Device) -> Dict[str, Any]:
    status = device.status
    if status is None:
        return {}
    state = PLAYBACK.get(str(status.get("state")), "STOPPED")
    now: Dict[str, Any] = {"active": state != "STOPPED"}
    if state != "STOPPED" and status.get("title"):
        now["name"] = str(status["title"])
    return {
        "volume": {"value": status["volume"]},
        "muted": {"value": status["muted"]},
        "playback-state": {"value": state},
        "now-playing": now,
    }


def uuid_mac(uuid: str) -> Optional[str]:
    """The MAC address in a player's UUID: ``RINCON_`` then the twelve hex
    digits of its address, then a port such as ``01400``."""
    head = uuid.strip().upper()
    if not head.startswith("RINCON_") or len(head) < 19:
        return None
    return head[7:19]


def device_route(native: str, device: Device) -> Dict[str, Any]:
    """The route for one player. Its model is the description's modelName;
    its MAC addresses are the one in its UUID and the one this computer's
    neighbor table holds for it (the SDK keeps each once)."""
    return route(
        native,
        device.name,
        {"media-player": "1.0", "speaker": "1.0"},
        attributes=attributes(device),
        availability="ready" if device.status is not None else "unavailable",
        ontological_types=["SPEAKER"],
        manufacturer="Sonos",
        model=device.model or None,
        mac_addresses=[uuid_mac(device.uuid), device.mac],
    )


def look_up_mac(device: Device) -> None:
    """Reads the player's MAC from this computer's neighbor table, keeping
    the one known when the table has none now. Blocking."""
    device.mac = neighbor_mac(device.host) or device.mac


def number(body: Dict[str, Any], key: str, low: float, high: float) -> float:
    value = body.get(key)
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise RpcError(INVALID_PARAMS, f"{key} must be a number")
    if not low <= value <= high:
        raise RpcError(INVALID_PARAMS, f"{key} must be from {low:g} to {high:g}")
    return float(value)


def body_of(msg: Dict[str, Any]) -> Dict[str, Any]:
    body = msg.get("body")
    return body if isinstance(body, dict) else {}


def play_uri_request(body: Dict[str, Any]) -> Tuple[str, str, Optional[str]]:
    """What a play-uri body asks a player for: the URI to load, its DIDL-Lite
    metadata, and where to start (``H:MM:SS``), if not at the beginning. The
    same rules as Google Cast's play-uri."""
    uri = body.get("uri")
    if not isinstance(uri, str) or not uri:
        raise RpcError(INVALID_PARAMS, "uri is required")
    if any(c.isspace() or ord(c) < 0x20 or ord(c) == 0x7F for c in uri):
        raise RpcError(INVALID_PARAMS, "uri must not contain spaces or control characters")
    parts = urllib.parse.urlsplit(uri)
    if parts.scheme != "https" or not parts.hostname:
        raise RpcError(INVALID_PARAMS, "uri must be a public https:// address")
    if parts.username or parts.password:
        raise RpcError(INVALID_PARAMS, "uri must not carry credentials")
    source = body.get("sourceType", "FILE")
    if source not in ("FILE", "LIVE_STREAM"):
        raise RpcError(INVALID_PARAMS, "sourceType must be FILE or LIVE_STREAM")
    offset = body.get("offsetInMilliseconds", 0)
    if isinstance(offset, bool) or not isinstance(offset, int) or offset < 0:
        raise RpcError(INVALID_PARAMS, "offsetInMilliseconds must be a whole number of milliseconds, 0 or more")
    if source == "LIVE_STREAM" and offset:
        raise RpcError(INVALID_PARAMS, "a LIVE_STREAM plays from where it is now; offsetInMilliseconds must be 0")
    title = body.get("title")
    if not isinstance(title, str) or not title.strip():
        name = urllib.parse.unquote(parts.path.rstrip("/").rsplit("/", 1)[-1])
        title = name or parts.hostname
    title = title.strip()[:200]
    if source == "LIVE_STREAM":
        return MP3_RADIO + uri, sonos_upnp.uri_metadata(uri, title, "audio/mpeg", live=True), None
    extension = parts.path.rsplit("/", 1)[-1].rpartition(".")[2].lower()
    mime = AUDIO_TYPES.get("." + extension, "audio/mpeg")
    seconds = offset // 1000
    seek = f"{seconds // 3600}:{seconds // 60 % 60:02d}:{seconds % 60:02d}" if seconds else None
    return uri, sonos_upnp.uri_metadata(uri, title, mime, live=False), seek


class Sonos(Instance):
    def __init__(self) -> None:
        self.ctx: Any = None
        self.devices: Dict[str, Device] = {}
        self.hosts: Optional[List[Tuple[str, int]]] = None  # configured; None means discover
        self.discovery_timeout = 3.0
        self.timeout = 5.0
        self.revision = 1
        self.poller: Optional["asyncio.Task[None]"] = None
        self.problem: Optional[str] = None  # why the last look for players failed

    async def validate_config(self, config):
        hosts = config.get("hosts")
        if hosts is not None and (not isinstance(hosts, list) or not all(isinstance(h, str) and h.strip() for h in hosts)):
            raise RpcError(INVALID_CONFIG, "hosts must be a list of addresses, such as [\"192.168.1.40\"]")

    async def start(self, ctx, config):
        self.ctx = ctx
        await self.validate_config(config)
        if config.get("hosts") is not None:
            self.hosts = [split_host(h) for h in config["hosts"]]
        self.discovery_timeout = config.get("discovery_timeout_ms", 3000) / 1000
        self.timeout = config.get("request_timeout_ms", 5000) / 1000
        await self.refresh()
        interval = config.get("poll_interval_ms", 15000) / 1000
        if interval > 0:
            self.poller = asyncio.ensure_future(self.poll(interval))

    async def stop(self):
        if self.poller is not None:
            self.poller.cancel()
            self.poller = None

    async def health(self):
        if self.problem is not None:
            return {"status": "degraded", "detail": self.problem}
        return {"status": "ok"}

    async def call(self, fn, *args, **kwargs):
        return await asyncio.to_thread(fn, *args, **kwargs)

    async def find_devices(self) -> Dict[str, Device]:
        if self.hosts is not None:
            found = await asyncio.gather(*(self.call(identify, host, port, self.timeout) for host, port in self.hosts))
        else:
            answers = await self.call(sonos_discovery.discover, self.discovery_timeout)
            found = await asyncio.gather(*(self.call(identify, str(a["address"]), int(a["port"]), self.timeout, str(a["uuid"])) for a in answers))  # type: ignore[call-overload]
        devices: Dict[str, Device] = {}
        for device in found:
            devices.setdefault(device.native, device)
        return devices

    async def topology(self, devices: Iterable[Device]) -> Dict[str, Dict[str, Any]]:
        """Every player's group, from one GetZoneGroupState per household:
        any player reports its whole household."""
        players: Dict[str, Dict[str, Any]] = {}
        for device in devices:
            if device.uuid and device.uuid in players:
                continue
            try:
                players.update(await self.call(sonos_upnp.zone_groups, device.host, device.port, self.timeout))
            except UpnpError:
                continue
        return players

    @staticmethod
    def place(device: Device, players: Dict[str, Dict[str, Any]]) -> None:
        """Puts a player in its group, as the topology says."""
        me = players.get(device.uuid)
        if me is None:
            return  # Not read this time; keep what was known.
        device.hidden = bool(me["hidden"])
        device.group = str(me["coordinator"])
        coordinator = players.get(device.group)
        if device.group == device.uuid or coordinator is None or coordinator["address"] is None:
            device.coordinator = None
        else:
            device.coordinator = coordinator["address"]

    async def refresh(self) -> bool:
        """Looks for players, reads their groups, then reads each one's
        state. True when the set of players or their names changed."""
        found = await self.find_devices()
        if self.hosts is None:
            # SSDP answers can be lost, so a player that did not answer this
            # time is kept; reading it shows whether it is still there.
            found = dict(self.devices, **found)
        for native, device in found.items():
            known = self.devices.get(native)
            if known is not None and known is not device:
                device.status, device.group, device.coordinator, device.hidden = known.status, known.group, known.coordinator, known.hidden
                device.mac = known.mac
        players = await self.topology(found.values())
        for device in found.values():
            self.place(device, players)
        found = {n: d for n, d in found.items() if not d.hidden}
        await asyncio.gather(*(self.call(look_up_mac, d) for d in found.values()))
        self.problem = None if found else "no Sonos player answered on the local network"
        changed = list(found) != list(self.devices) or any(not found[n].same(self.devices[n]) for n in found)
        self.devices = found
        await asyncio.gather(*(self.read(n, quiet=True) for n in list(self.devices)))
        return changed

    async def read(self, native: str, quiet: bool = False) -> Device:
        """Reads the player's volume and its group's playback; while it
        cannot be reached its status is None (or, with ``quiet``, the error
        is not raised)."""
        device = await self.find(native)
        try:
            volume = await self.call(sonos_upnp.read_volume, device.host, device.port, self.timeout)
            playback = await self.call(sonos_upnp.read_playback, *device.transport_address(), self.timeout)
            device.status = dict(volume, **playback)
        except UpnpError as e:
            device.status = None
            if not quiet:
                raise RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason="DEVICE_UNREACHABLE") from None
        return device

    async def poll(self, interval: float) -> None:
        """Picks up players coming and going, and changes made elsewhere
        (the Sonos app, the buttons on a player)."""
        while True:
            await asyncio.sleep(interval)
            before = {n: (d.status is not None, attributes(d)) for n, d in self.devices.items()}
            try:
                changed = await self.refresh()
            except Exception as e:  # noqa: BLE001 - keep polling whatever one round hit
                print(f"sonos: poll failed: {e}", file=sys.stderr)
                continue
            now = {n: (d.status is not None, attributes(d)) for n, d in self.devices.items()}
            if changed or any(n in before and before[n][0] != now[n][0] for n in now):
                self.routes_revision += 1
                await self.ctx.routes_changed(self.routes_revision)
            for n, (_, attrs) in now.items():
                if n in before and before[n][1] != attrs and attrs:
                    self.revision += 1
                    await self.ctx.publish_attributes(n, self.revision, attrs)

    async def enumerate_routes(self):
        return [device_route(n, d) for n, d in self.devices.items()]

    async def find(self, native: str) -> Device:
        if native not in self.devices:
            await self.refresh()
        if native not in self.devices:
            raise RpcError(NOT_FOUND, f"no Sonos player {native!r} on the local network")
        return self.devices[native]

    async def query_attributes(self, native_id, names):
        return attributes(await self.read(native_id))

    async def report(self, natives: Iterable[str]) -> None:
        """Reads the players and reports their new attributes. One that
        cannot be read now is left to the next poll or query."""
        for native in natives:
            try:
                device = await self.read(native)
            except RpcError:
                continue
            self.revision += 1
            await self.ctx.publish_attributes(native, self.revision, attributes(device))

    async def command(self, native: str, fn, *args) -> None:
        """Sends a volume command to the player itself, then reports its new attributes."""
        device = await self.find(native)
        try:
            await self.call(fn, device.host, device.port, self.timeout, *args)
        except UpnpError as e:
            raise command_error(device, e) from None
        await self.report([native])

    @message("speaker/set-volume")
    async def set_volume(self, native, msg):
        volume = number(body_of(msg), "volume", 0, 100)
        await self.command(native, sonos_upnp.set_volume, int(round(volume)))

    @message("speaker/adjust-volume")
    async def adjust_volume(self, native, msg):
        delta = number(body_of(msg), "volumeDelta", -100, 100)
        device = await self.find(native)
        try:
            current = await self.call(sonos_upnp.read_volume, device.host, device.port, self.timeout)
        except UpnpError as e:
            raise RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason="DEVICE_UNREACHABLE") from None
        await self.command(native, sonos_upnp.set_volume, max(0, min(100, int(round(current["volume"] + delta)))))

    @message("speaker/set-mute")
    async def set_mute(self, native, msg):
        mute = body_of(msg).get("mute")
        if not isinstance(mute, bool):
            raise RpcError(INVALID_PARAMS, "mute must be true or false")
        await self.command(native, sonos_upnp.set_mute, mute)

    async def grouped(self, native: str) -> Device:
        """The player, placed in its group as the group is now, so a
        transport command reaches the coordinator it has now."""
        device = await self.find(native)
        try:
            players = await self.call(sonos_upnp.zone_groups, device.host, device.port, self.timeout)
        except UpnpError as e:
            raise RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason="DEVICE_UNREACHABLE") from None
        self.place(device, players)
        return device

    async def report_group(self, native: str, device: Device) -> None:
        await self.report([native] + [n for n, d in self.devices.items() if n != native and d.group == device.group])

    async def transport(self, native: str, action: str) -> None:
        """Sends a transport command to the coordinator of the player's
        group, as the group is now, then reports every player in the group."""
        device = await self.grouped(native)
        try:
            await self.call(sonos_upnp.transport, *device.transport_address(), self.timeout, action)
        except UpnpError as e:
            if e.code == TRANSITION_NOT_AVAILABLE and action == "Stop":
                pass  # Nothing plays, so there is nothing to stop.
            elif e.code == TRANSITION_NOT_AVAILABLE and action in ("Play", "Pause"):
                what = "resumed" if action == "Play" else "paused"
                raise RpcError(CONFLICT, f"nothing is playing on {device.name} that can be {what}", reason="NO_MEDIA_SESSION") from None
            else:
                raise command_error(device, e) from None
        await self.report_group(native, device)

    @message("media-player/play")
    async def play(self, native, msg):
        await self.transport(native, "Play")

    @message("media-player/pause")
    async def pause(self, native, msg):
        await self.transport(native, "Pause")

    @message("media-player/stop")
    async def stop_playback(self, native, msg):
        await self.transport(native, "Stop")

    @message("media-player/next")
    async def next_track(self, native, msg):
        await self.transport(native, "Next")

    @message("media-player/previous")
    async def previous_track(self, native, msg):
        await self.transport(native, "Previous")

    @message("media-player/play-uri")
    async def play_uri(self, native, msg):
        """Plays a URL on the player's group, in place of what it played.
        The player fetches the URL itself."""
        uri, metadata, seek = play_uri_request(body_of(msg))
        device = await self.grouped(native)
        try:
            await self.call(sonos_upnp.play_uri, *device.transport_address(), self.timeout, uri, metadata, seek)
        except UpnpError as e:
            raise command_error(device, e) from None
        await self.report_group(native, device)


def command_error(device: Device, e: UpnpError) -> RpcError:
    """A failed command: unknown outcome whenever the player may have acted on it."""
    if e.code == TRANSITION_NOT_AVAILABLE:
        return RpcError(CONFLICT, f"{device.name}: {e.message}", reason=f"UPNP_ERROR_{e.code}")
    if e.code is not None:
        return RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason=f"UPNP_ERROR_{e.code}")
    if e.status is not None:
        return RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason=f"HTTP_{e.status}")
    if e.sent:
        return RpcError(OUTCOME_UNKNOWN, f"{device.name}: {e.message}; the player may have acted on it")
    return RpcError(UNAVAILABLE, f"{device.name}: {e.message}", reason="DEVICE_UNREACHABLE")


if __name__ == "__main__":
    run(Sonos(), VERSION)
