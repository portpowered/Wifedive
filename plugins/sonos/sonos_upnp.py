"""A small Sonos UPnP client: SOAP over HTTP to a player's port 1400, and its
device description. Standard library only; blocking calls, which the worker
runs on a thread.

Each call opens its own connection, does one request and closes it, so there
is no session to keep alive or to lose.

Sonos players accept these requests from anything on the local network, with
no authentication: that is the trust every Sonos controller on a home network
has.

Errors are :class:`UpnpError`. ``sent`` says whether a command may have
reached the player, which decides between "nothing happened" and "outcome
unknown". ``code`` is the UPnP error code of a SOAP fault: the player
answered and refused, so it changed nothing.
"""

import http.client
import time
import urllib.parse
import xml.etree.ElementTree as ET
from typing import Any, Dict, List, Optional, Tuple
from xml.sax.saxutils import escape

DEFAULT_PORT = 1400
DESCRIPTION_PATH = "/xml/device_description.xml"
MAX_REPLY = 1024 * 1024  # A big household's topology is well under this.

RENDERING_CONTROL = ("urn:schemas-upnp-org:service:RenderingControl:1", "/MediaRenderer/RenderingControl/Control")
AV_TRANSPORT = ("urn:schemas-upnp-org:service:AVTransport:1", "/MediaRenderer/AVTransport/Control")
ZONE_GROUP_TOPOLOGY = ("urn:schemas-upnp-org:service:ZoneGroupTopology:1", "/ZoneGroupTopology/Control")

# What the common UPnP error codes mean; Sonos's faults usually carry no text.
ERROR_TEXT = {
    401: "invalid action",
    402: "invalid arguments",
    501: "action failed",
    701: "transition not available",
    711: "illegal seek target",
    712: "play mode not supported",
    714: "illegal MIME type",
    718: "invalid instance ID",
}

# The transport commands the worker may send, with their extra arguments.
TRANSPORT = {"Play": [("Speed", "1")], "Pause": [], "Stop": [], "Next": [], "Previous": []}


class UpnpError(Exception):
    """A failed request to a player.

    ``sent``: the command may have reached the player. ``code``: the player
    answered with this UPnP error code (it then changed nothing).
    ``status``: the player answered with this HTTP error status and no fault.
    """

    def __init__(self, message: str, sent: bool = False, code: Optional[int] = None, status: Optional[int] = None) -> None:
        super().__init__(message)
        self.message = message
        self.sent = sent
        self.code = code
        self.status = status


def local_name(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def parse_xml(data: Any) -> ET.Element:
    """Parses XML from a player, refusing documents with a DTD: a player
    never sends one, and entity definitions are how XML bombs work."""
    raw = data.encode() if isinstance(data, str) else bytes(data)
    if b"<!doctype" in raw.lower() or b"<!entity" in raw.lower():
        raise ValueError("XML with a DTD is refused")
    try:
        return ET.fromstring(raw)
    except ET.ParseError as e:
        raise ValueError(f"malformed XML: {e}") from None


def child_text(element: ET.Element, name: str) -> str:
    for child in element:
        if local_name(child.tag) == name:
            return (child.text or "").strip()
    return ""


def envelope(service: str, action: str, args: List[Tuple[str, Any]]) -> bytes:
    body = "".join(f"<{name}>{escape(str(value))}</{name}>" for name, value in args)
    return (
        '<?xml version="1.0" encoding="utf-8"?>'
        '<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">'
        f'<s:Body><u:{action} xmlns:u="{escape(service)}">{body}</u:{action}></s:Body></s:Envelope>'
    ).encode()


def parse_reply(data: bytes, action: str) -> Dict[str, str]:
    """The output arguments of a SOAP reply, by name."""
    root = parse_xml(data)
    for element in root.iter():
        if local_name(element.tag) == f"{action}Response":
            return {local_name(child.tag): child.text or "" for child in element}
    raise ValueError(f"no {action}Response in the reply")


def parse_fault(data: bytes) -> Tuple[Optional[int], str]:
    """The UPnP error code and description of a SOAP fault, if it is one."""
    try:
        root = parse_xml(data)
    except ValueError:
        return None, ""
    for element in root.iter():
        if local_name(element.tag) == "UPnPError":
            code = child_text(element, "errorCode")
            return (int(code) if code.isdigit() else None), child_text(element, "errorDescription")
    return None, ""


def _exchange(host: str, port: int, timeout: float, method: str, path: str, body: Optional[bytes] = None, headers: Optional[Dict[str, str]] = None, command: bool = False) -> Tuple[int, bytes]:
    """One HTTP request: (status, body). Connecting or sending failing means
    nothing reached the player; after that, a command's outcome is unknown."""
    deadline = time.monotonic() + timeout
    conn = http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        try:
            conn.connect()
        except OSError as e:
            raise UpnpError(f"cannot reach the Sonos player at {host}:{port}: {e}") from None
        try:
            conn.request(method, path, body=body, headers=headers or {})
        except (OSError, http.client.HTTPException) as e:
            raise UpnpError(f"sending to the Sonos player at {host}:{port} failed: {e}") from None
        try:
            reply = conn.getresponse()
            data = b""
            while True:
                if time.monotonic() >= deadline:
                    raise UpnpError(f"the Sonos player at {host}:{port} did not answer in time", sent=command)
                chunk = reply.read(65536)
                if not chunk:
                    break
                data += chunk
                if len(data) > MAX_REPLY:
                    raise UpnpError(f"the Sonos player at {host}:{port} sent a reply larger than {MAX_REPLY} bytes", sent=command)
            return reply.status, data
        except (OSError, http.client.HTTPException) as e:
            raise UpnpError(f"the Sonos player at {host}:{port} did not answer: {e}", sent=command) from None
    finally:
        conn.close()


def soap(host: str, port: int, timeout: float, service: Tuple[str, str], action: str, args: List[Tuple[str, Any]], command: bool = False) -> Dict[str, str]:
    """Calls one action and returns its output arguments. ``command``: the
    action changes something, so a failure after sending it leaves the
    outcome unknown."""
    urn, path = service
    headers = {"Content-Type": 'text/xml; charset="utf-8"', "SOAPACTION": f'"{urn}#{action}"', "Connection": "close"}
    status, data = _exchange(host, port, timeout, "POST", path, envelope(urn, action, args), headers, command=command)
    if status != 200:
        code, description = parse_fault(data)
        if code is None:
            raise UpnpError(f"the Sonos player refused {action} with HTTP status {status}", status=status)
        meaning = description or ERROR_TEXT.get(code, "")
        raise UpnpError(f"the Sonos player refused {action}: UPnP error {code}" + (f" ({meaning})" if meaning else ""), code=code)
    try:
        return parse_reply(data, action)
    except ValueError as e:
        if command:
            return {}  # It answered 200: it acted, whatever the body says.
        raise UpnpError(f"the Sonos player's reply to {action} is unreadable: {e}") from None


def parse_description(data: bytes) -> Dict[str, str]:
    """A player's UDN (``RINCON_...``), room name, model name and
    manufacturer from its device description."""
    root = parse_xml(data)
    device = next((c for c in root if local_name(c.tag) == "device"), None)
    if device is None:
        raise ValueError("no device in the description")
    udn = child_text(device, "UDN")
    if udn.lower().startswith("uuid:"):
        udn = udn[5:]
    if not udn:
        raise ValueError("no UDN in the description")
    return {
        "uuid": udn,
        "room": child_text(device, "roomName") or child_text(device, "displayName"),
        "model": child_text(device, "modelName"),
        "manufacturer": child_text(device, "manufacturer"),
    }


def describe(host: str, port: int, timeout: float) -> Dict[str, str]:
    status, data = _exchange(host, port, timeout, "GET", DESCRIPTION_PATH, headers={"Connection": "close"})
    if status != 200:
        raise UpnpError(f"the Sonos player at {host}:{port} answered its description with HTTP status {status}", status=status)
    try:
        return parse_description(data)
    except ValueError as e:
        raise UpnpError(f"the description of {host}:{port} is unreadable: {e}") from None


def location_address(location: str) -> Optional[Tuple[str, int]]:
    """The address in a player's description URL, as the topology and
    discovery give it."""
    try:
        parts = urllib.parse.urlsplit(location)
        port = parts.port or DEFAULT_PORT
    except ValueError:
        return None
    if parts.scheme != "http" or not parts.hostname:
        return None
    return parts.hostname, port


def parse_zone_groups(state: str) -> Dict[str, Dict[str, Any]]:
    """Every player in a ZoneGroupState document, by UUID: its group's
    coordinator, its address, and whether it is hidden (a bonded satellite,
    such as a Sub or the second speaker of a stereo pair, or a bridge).

    Newer players wrap the groups in ``<ZoneGroupState>``, older ones send
    ``<ZoneGroups>`` alone; both are read."""
    root = parse_xml(state)
    players: Dict[str, Dict[str, Any]] = {}
    for group in root.iter():
        if local_name(group.tag) != "ZoneGroup":
            continue
        coordinator = group.get("Coordinator", "")
        for member in group.iter():
            if local_name(member.tag) not in ("ZoneGroupMember", "Satellite"):
                continue
            uuid = member.get("UUID", "")
            if not uuid:
                continue
            players[uuid] = {
                "coordinator": coordinator or uuid,
                "address": location_address(member.get("Location", "")),
                "name": member.get("ZoneName", ""),
                "hidden": member.get("Invisible") == "1" or member.get("IsZoneBridge") == "1" or local_name(member.tag) == "Satellite",
            }
    return players


def parse_title(didl: str) -> Optional[str]:
    """The title in a track's DIDL-Lite metadata: ``dc:title``, or for a
    radio stream with none, what it says is playing."""
    if not didl or not didl.strip() or didl.strip() == "NOT_IMPLEMENTED":
        return None
    try:
        root = parse_xml(didl)
    except ValueError:
        return None
    found: Dict[str, str] = {}
    for element in root.iter():
        name = local_name(element.tag)
        if name in ("title", "streamContent") and name not in found and (element.text or "").strip():
            found[name] = element.text.strip()  # type: ignore[union-attr]
    return found.get("title") or found.get("streamContent")


def zone_groups(host: str, port: int, timeout: float) -> Dict[str, Dict[str, Any]]:
    reply = soap(host, port, timeout, ZONE_GROUP_TOPOLOGY, "GetZoneGroupState", [])
    try:
        return parse_zone_groups(reply.get("ZoneGroupState", ""))
    except ValueError as e:
        raise UpnpError(f"the zone group state from {host}:{port} is unreadable: {e}") from None


def read_volume(host: str, port: int, timeout: float) -> Dict[str, Any]:
    """The player's own volume (0 to 100) and mute."""
    args = [("InstanceID", 0), ("Channel", "Master")]
    volume = soap(host, port, timeout, RENDERING_CONTROL, "GetVolume", args).get("CurrentVolume", "")
    muted = soap(host, port, timeout, RENDERING_CONTROL, "GetMute", args).get("CurrentMute", "")
    if not volume.strip().isdigit() or muted.strip() not in ("0", "1"):
        raise UpnpError(f"the Sonos player at {host}:{port} reported volume {volume!r} and mute {muted!r}")
    return {"volume": max(0, min(100, int(volume))), "muted": muted.strip() == "1"}


def read_playback(host: str, port: int, timeout: float) -> Dict[str, Any]:
    """The group's transport state (``PLAYING``, ``PAUSED_PLAYBACK`` ...)
    and the title of its track. Read from the group's coordinator."""
    state = soap(host, port, timeout, AV_TRANSPORT, "GetTransportInfo", [("InstanceID", 0)]).get("CurrentTransportState", "")
    position = soap(host, port, timeout, AV_TRANSPORT, "GetPositionInfo", [("InstanceID", 0)])
    return {"state": state.strip(), "title": parse_title(position.get("TrackMetaData", ""))}


def set_volume(host: str, port: int, timeout: float, volume: int) -> None:
    args = [("InstanceID", 0), ("Channel", "Master"), ("DesiredVolume", max(0, min(100, int(volume))))]
    soap(host, port, timeout, RENDERING_CONTROL, "SetVolume", args, command=True)


def set_mute(host: str, port: int, timeout: float, mute: bool) -> None:
    args = [("InstanceID", 0), ("Channel", "Master"), ("DesiredMute", 1 if mute else 0)]
    soap(host, port, timeout, RENDERING_CONTROL, "SetMute", args, command=True)


def transport(host: str, port: int, timeout: float, action: str) -> None:
    """Sends Play, Pause, Stop, Next or Previous. Send it to the group's coordinator."""
    if action not in TRANSPORT:
        raise ValueError(f"unknown transport action {action!r}")
    soap(host, port, timeout, AV_TRANSPORT, action, [("InstanceID", 0)] + TRANSPORT[action], command=True)


def uri_metadata(uri: str, title: str, mime: str, live: bool) -> str:
    """The DIDL-Lite a player takes with a URI: a music track with its
    resource, or for a live stream a radio broadcast, as the Sonos app sends
    for a station it does not know (``SA_RINCON65031_``)."""
    if live:
        item = (
            f"<dc:title>{escape(title)}</dc:title><upnp:class>object.item.audioItem.audioBroadcast</upnp:class>"
            '<desc id="cdudn" nameSpace="urn:schemas-rinconnetworks-com:metadata-1-0/">SA_RINCON65031_</desc>'
        )
    else:
        item = (
            f'<res protocolInfo="http-get:*:{escape(mime)}:*">{escape(uri)}</res>'
            f"<dc:title>{escape(title)}</dc:title><upnp:class>object.item.audioItem.musicTrack</upnp:class>"
        )
    return (
        '<DIDL-Lite xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/" '
        'xmlns:r="urn:schemas-rinconnetworks-com:metadata-1-0/" xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">'
        f'<item id="-1" parentID="-1" restricted="true">{item}</item></DIDL-Lite>'
    )


def play_uri(host: str, port: int, timeout: float, uri: str, metadata: str, seek: Optional[str] = None) -> None:
    """Loads a URI in place of what the group plays (SetAVTransportURI),
    moves to ``seek`` (``H:MM:SS``) if given, and plays it. Send it to the
    group's coordinator.

    Once the URI is loaded the player has changed: a later step that fails
    without a fault is then reported as sent, so its outcome is unknown."""
    soap(host, port, timeout, AV_TRANSPORT, "SetAVTransportURI", [("InstanceID", 0), ("CurrentURI", uri), ("CurrentURIMetaData", metadata)], command=True)
    try:
        if seek is not None:
            soap(host, port, timeout, AV_TRANSPORT, "Seek", [("InstanceID", 0), ("Unit", "REL_TIME"), ("Target", seek)], command=True)
        soap(host, port, timeout, AV_TRANSPORT, "Play", [("InstanceID", 0)] + TRANSPORT["Play"], command=True)
    except UpnpError as e:
        if e.code is None and e.status is None:
            e.sent = True
        raise
