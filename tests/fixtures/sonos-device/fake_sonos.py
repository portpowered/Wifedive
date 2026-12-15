"""A fake Sonos player for the sonos plugin tests: an HTTP server on a
loopback port that serves the device description and answers enough UPnP
SOAP (RenderingControl, AVTransport, ZoneGroupTopology) for a controller,
and a fake SSDP responder for ``urn:schemas-upnp-org:device:ZonePlayer:1``.

Players in one :class:`Household` share a zone group topology, so a test can
group them and check which one a transport command reaches. A player that
is not its group's coordinator refuses transport commands with UPnP error
800, as a real one does.

It parses requests with ``xml.dom.minidom`` and writes its replies by hand,
independently of the plugin's ElementTree code, so a bug in one is not
mirrored in the other.
"""

import html
import http.server
import re
import urllib.parse
import socket
import socketserver
import threading
from typing import Dict, List, Optional, Tuple
from xml.dom import minidom

RENDERING_CONTROL = "urn:schemas-upnp-org:service:RenderingControl:1"
AV_TRANSPORT = "urn:schemas-upnp-org:service:AVTransport:1"
ZONE_GROUP_TOPOLOGY = "urn:schemas-upnp-org:service:ZoneGroupTopology:1"
SERVICES = {
    "/MediaRenderer/RenderingControl/Control": RENDERING_CONTROL,
    "/MediaRenderer/AVTransport/Control": AV_TRANSPORT,
    "/ZoneGroupTopology/Control": ZONE_GROUP_TOPOLOGY,
}
READS = {"GetVolume", "GetMute", "GetTransportInfo", "GetPositionInfo", "GetZoneGroupState"}
ZONE_PLAYER = "urn:schemas-upnp-org:device:ZonePlayer:1"

DESCRIPTION = """<?xml version="1.0" encoding="utf-8" ?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <device>
    <deviceType>urn:schemas-upnp-org:device:ZonePlayer:1</deviceType>
    <friendlyName>127.0.0.1 - {model} - {uuid}</friendlyName>
    <manufacturer>Sonos, Inc.</manufacturer>
    <modelNumber>S54</modelNumber>
    <modelName>{model}</modelName>
    <UDN>uuid:{uuid}</UDN>
    <roomName>{room}</roomName>
    <displayName>{room}</displayName>
    <deviceList>
      <device>
        <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
        <modelName>{model}</modelName>
        <UDN>uuid:{uuid}_MR</UDN>
      </device>
    </deviceList>
  </device>
</root>
"""

DIDL = (
    '<DIDL-Lite xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/" '
    'xmlns:r="urn:schemas-rinconnetworks-com:metadata-1-0/" xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">'
    '<item id="-1" parentID="-1"><res protocolInfo="http-get:*:audio/mpeg:*">x-file-cifs://nas/a.mp3</res>'
    "<upnp:class>object.item.audioItem.musicTrack</upnp:class><dc:title>{title}</dc:title></item></DIDL-Lite>"
)


class _Server(http.server.ThreadingHTTPServer):
    def server_bind(self) -> None:
        # HTTPServer.server_bind looks up the address's host name with
        # socket.getfqdn, a reverse DNS lookup that can take half a minute
        # per process where the resolver is slow (macOS CI runners). Nothing
        # here uses the name.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


class Household:
    """Players that see each other: their zone groups. Each group is a list
    of players, its coordinator first."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.groups: List[List["FakeSonos"]] = []

    def group(self, *players: "FakeSonos") -> None:
        """Puts ``players`` in one group, the first as its coordinator."""
        with self.lock:
            for g in self.groups:
                g[:] = [p for p in g if p not in players]
            self.groups = [g for g in self.groups if g] + [list(players)]

    def coordinator_of(self, player: "FakeSonos") -> "FakeSonos":
        with self.lock:
            for g in self.groups:
                if player in g:
                    return g[0]
        return player

    def state(self) -> str:
        """The ZoneGroupState document, as a S2 player sends it."""
        with self.lock:
            groups = [list(g) for g in self.groups]
        out = ["<ZoneGroupState><ZoneGroups>"]
        for g in groups:
            out.append(f'<ZoneGroup Coordinator="{g[0].uuid}" ID="{g[0].uuid}:1">')
            for p in g:
                invisible = ' Invisible="1"' if p.invisible else ""
                out.append(
                    f'<ZoneGroupMember UUID="{p.uuid}" Location="http://127.0.0.1:{p.port}/xml/device_description.xml" '
                    f'ZoneName="{html.escape(p.room)}" Icon="" Configuration="1"{invisible} SoftwareVersion="98.0-82170"/>'
                )
            out.append("</ZoneGroup>")
        out.append("</ZoneGroups><VanishedDevices></VanishedDevices></ZoneGroupState>")
        return "".join(out)


class Fault(Exception):
    def __init__(self, code: int) -> None:
        super().__init__(code)
        self.code = code


class FakeSonos:
    """One player. ``commands`` records every changing action that reached
    it, as (action, arguments)."""

    def __init__(self, uuid: str = "RINCON_000E58A0B1C201400", room: str = "Living Room", model: str = "Sonos Roam 2", household: Optional[Household] = None, volume: int = 25, muted: bool = False) -> None:
        self.uuid = uuid
        self.room = room
        self.model = model
        self.household = household or Household()
        self.lock = threading.Lock()
        self.volume = volume
        self.muted = muted
        self.state = "STOPPED"
        self.title: Optional[str] = None  # the loaded track; None with nothing loaded
        self.uri = ""  # the loaded URI, when it came from SetAVTransportURI
        self.position = "0:00:00"
        self.track = 1
        self.invisible = False
        self.commands: List[Tuple[str, Dict[str, str]]] = []
        self.fault_next: Optional[int] = None  # answer the next changing action with this UPnP error
        self.drop_next = False  # close the connection instead of answering the next changing action
        self.drop_on: Optional[str] = None  # the same, for the next changing action of this name
        self.requests = 0
        self.household.group(self)
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args: object) -> None:
                pass

            def do_GET(self) -> None:
                if self.path != "/xml/device_description.xml":
                    self._send(404, b"")
                    return
                text = DESCRIPTION.format(model=html.escape(fake.model), uuid=fake.uuid, room=html.escape(fake.room))
                self._send(200, text.encode())

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length)
                status, reply = fake._soap(self.path, self.headers.get("SOAPACTION", ""), body)
                if reply is None:
                    self.close_connection = True  # Dropped: no answer at all.
                    return
                self._send(status, reply)

            def _send(self, status: int, body: bytes) -> None:
                self.send_response(status)
                self.send_header("Content-Type", 'text/xml; charset="utf-8"')
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

        self.server = _Server(("127.0.0.1", 0), Handler)
        # Request threads are joined on stop, so none outlives a test.
        self.server.daemon_threads = False
        self.server.block_on_close = True
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)

    @property
    def port(self) -> int:
        return self.server.server_address[1]

    @property
    def host(self) -> str:
        return f"127.0.0.1:{self.port}"

    def start(self) -> "FakeSonos":
        self.thread.start()
        return self

    def stop(self) -> None:
        if self.thread.is_alive():
            self.server.shutdown()
        self.server.server_close()
        self.thread.join(5)

    def load(self, title: str = "A song", state: str = "PLAYING") -> None:
        """Loads a track, as if someone started it from the Sonos app."""
        with self.lock:
            self.title, self.state = title, state

    def _soap(self, path: str, soap_action: str, body: bytes) -> Tuple[int, Optional[bytes]]:
        service = SERVICES.get(path)
        try:
            if service is None:
                raise Fault(401)
            dom = minidom.parseString(body)
            envelope = dom.documentElement
            if envelope.localName != "Envelope":
                raise Fault(401)
            bodies = [n for n in envelope.childNodes if n.nodeType == n.ELEMENT_NODE and n.localName == "Body"]
            calls = [n for n in bodies[0].childNodes if n.nodeType == n.ELEMENT_NODE] if bodies else []
            if len(calls) != 1 or calls[0].namespaceURI != service:
                raise Fault(401)
            action = calls[0].localName
            if soap_action.strip('"') != f"{service}#{action}":
                raise Fault(401)
            args = {n.localName: "".join(t.data for t in n.childNodes if t.nodeType == t.TEXT_NODE) for n in calls[0].childNodes if n.nodeType == n.ELEMENT_NODE}
            if action not in READS:
                with self.lock:
                    self.commands.append((action, args))
                    if self.drop_next or self.drop_on == action:
                        self.drop_next, self.drop_on = False, None
                        return 0, None
                    if self.fault_next is not None:
                        code, self.fault_next = self.fault_next, None
                        raise Fault(code)
            out = self._handle(action, args)
        except Fault as f:
            fault = (
                '<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">'
                "<s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail>"
                f'<UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>{f.code}</errorCode></UPnPError>'
                "</detail></s:Fault></s:Body></s:Envelope>"
            )
            return 500, fault.encode()
        except Exception:  # noqa: BLE001 - a malformed request is the plugin's bug; answer like a player
            return 500, b"<html><body>bad request</body></html>"
        values = "".join(f"<{k}>{html.escape(str(v), quote=False)}</{k}>" for k, v in out)
        reply = (
            '<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">'
            f'<s:Body><u:{action}Response xmlns:u="{service}">{values}</u:{action}Response></s:Body></s:Envelope>'
        )
        return 200, reply.encode()

    def _handle(self, action: str, args: Dict[str, str]) -> List[Tuple[str, object]]:
        if args.get("InstanceID", "0") != "0":
            raise Fault(718)
        if action in ("GetVolume", "GetMute", "SetVolume", "SetMute") and args.get("Channel") != "Master":
            raise Fault(402)
        with self.lock:
            if action == "GetVolume":
                return [("CurrentVolume", self.volume)]
            if action == "GetMute":
                return [("CurrentMute", 1 if self.muted else 0)]
            if action == "SetVolume":
                value = args.get("DesiredVolume", "")
                if not value.isdigit() or int(value) > 100:
                    raise Fault(402)
                self.volume = int(value)
                return []
            if action == "SetMute":
                if args.get("DesiredMute") not in ("0", "1"):
                    raise Fault(402)
                self.muted = args["DesiredMute"] == "1"
                return []
            if action == "GetZoneGroupState":
                return [("ZoneGroupState", self.household.state())]
            if action == "GetTransportInfo":
                return [("CurrentTransportState", self.state), ("CurrentTransportStatus", "OK"), ("CurrentSpeed", "1")]
            if action == "GetPositionInfo":
                meta = DIDL.format(title=html.escape(self.title)) if self.title else ""
                return [("Track", self.track), ("TrackDuration", "0:03:00"), ("TrackMetaData", meta), ("TrackURI", self.uri), ("RelTime", self.position)]
        if self.household.coordinator_of(self) is not self:
            raise Fault(800)  # Transport commands go to the group's coordinator.
        with self.lock:
            if action == "SetAVTransportURI":
                uri, meta = args.get("CurrentURI", ""), args.get("CurrentURIMetaData", "")
                # A stream URL must follow the radio scheme whole; a real
                # player refuses x-rincon-mp3radio:https://... as a bad type.
                if not uri or (uri.startswith("x-rincon-mp3radio:") and not uri.startswith("x-rincon-mp3radio://")):
                    raise Fault(714)
                minidom.parseString(meta)  # Malformed metadata is the plugin's bug: answered as a bad request.
                # A real player then reports the file's or stream's own name
                # as the track's title, not the title in the metadata.
                name = urllib.parse.unquote(urllib.parse.urlsplit(uri.replace("x-rincon-mp3radio://", "")).path.rsplit("/", 1)[-1])
                self.uri, self.title = uri, name or uri
                self.state, self.track, self.position = "STOPPED", 1, "0:00:00"
            elif action == "Seek":
                if self.title is None:
                    raise Fault(701)
                if args.get("Unit") != "REL_TIME" or not re.fullmatch(r"\d+:\d\d:\d\d", args.get("Target", "")):
                    raise Fault(711)
                self.position = args["Target"]
            elif action == "Play":
                if args.get("Speed") != "1":
                    raise Fault(402)
                if self.title is None:
                    raise Fault(701)
                self.state = "PLAYING"
            elif action == "Pause":
                if self.state != "PLAYING":
                    raise Fault(701)
                self.state = "PAUSED_PLAYBACK"
            elif action == "Stop":
                if self.title is None:
                    raise Fault(701)
                self.state = "STOPPED"
            elif action in ("Next", "Previous"):
                if self.title is None:
                    raise Fault(701)
                self.track = max(1, self.track + (1 if action == "Next" else -1))
                self.title = f"Track {self.track}"
            else:
                raise Fault(401)
        return []


def ssdp_reply(uuid: str, location: str, st: str = ZONE_PLAYER) -> bytes:
    return (
        "HTTP/1.1 200 OK\r\n"
        "CACHE-CONTROL: max-age = 1800\r\n"
        "EXT:\r\n"
        f"LOCATION: {location}\r\n"
        "SERVER: Linux UPnP/1.0 Sonos/98.0-82170 (ZPS54)\r\n"
        f"ST: {st}\r\n"
        f"USN: uuid:{uuid}::{st}\r\n"
        "X-RINCON-BOOTSEQ: 19\r\n"
        "\r\n"
    ).encode()


class FakeSsdp:
    """Answers ZonePlayer M-SEARCHes on a loopback UDP port with a unicast
    reply per player, sent twice, plus junk a client must ignore: a non-HTTP
    packet, an answer for another device type, and one whose description URL
    points away from the address it came from."""

    def __init__(self, players: List[Tuple[str, int]], ignore: int = 0) -> None:
        self.players = players  # (UUID, HTTP port on 127.0.0.1)
        self.ignore = ignore  # searches to drop first, as if lost on the air
        self.queries = 0
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.stopped = False

    @property
    def address(self) -> Tuple[str, int]:
        return self.sock.getsockname()

    def start(self) -> "FakeSsdp":
        self.thread.start()
        return self

    def stop(self) -> None:
        # On Linux, closing the socket does not wake a thread blocked in
        # recvfrom(), and stop() would wait out the whole join timeout. An
        # empty datagram to itself wakes it on every system.
        self.stopped = True
        try:
            self.sock.sendto(b"", self.address)
        except OSError:
            pass
        self.thread.join(5)
        self.sock.close()

    def _serve(self) -> None:
        while True:
            try:
                packet, client = self.sock.recvfrom(9000)
            except OSError:
                return
            if self.stopped:
                return
            lines = packet.decode("latin-1").split("\r\n")
            headers = {k.strip().upper(): v.strip() for k, _, v in (line.partition(":") for line in lines[1:]) if k}
            if lines[0] != "M-SEARCH * HTTP/1.1" or headers.get("MAN") != '"ssdp:discover"' or headers.get("ST") != ZONE_PLAYER:
                continue
            self.queries += 1
            if self.queries <= self.ignore:
                continue
            try:
                self.sock.sendto(b"\x00junk", client)
                self.sock.sendto(ssdp_reply("uuid-of-a-tv", "http://127.0.0.1:49152/description.xml", st="urn:schemas-upnp-org:device:MediaRenderer:1"), client)
                self.sock.sendto(ssdp_reply("RINCON_ELSEWHERE01400", "http://10.0.0.9:1400/xml/device_description.xml"), client)
                for _ in range(2):
                    for uuid, port in self.players:
                        self.sock.sendto(ssdp_reply(uuid, f"http://127.0.0.1:{port}/xml/device_description.xml"), client)
            except OSError:  # Stopped meanwhile.
                return
