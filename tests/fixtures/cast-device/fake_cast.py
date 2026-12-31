"""A fake Google Cast device for the google-cast plugin tests: a TLS server
on a loopback port that speaks enough CASTV2 for a sender (receiver status,
volume, launching and stopping apps, and one media session), and a fake
mDNS responder for ``_googlecast._tcp.local``.

Its Default Media Receiver behaves like Google's (CAF): it quits, stopping
what it plays, when its last sender closes its virtual connection with a
``CLOSE``. A sender whose socket closes without a ``CLOSE`` leaves it
running, and when the media it plays ends it stays, on its idle screen,
until it is stopped.

Like a real device it tells every sender with a virtual connection to the
platform when its apps change (``RECEIVER_STATUS``), and every sender with
one to an app when the app's media session changes (``MEDIA_STATUS``), and
it answers a ``PING`` with a ``PONG``. Each launch is a new app session and
each ``LOAD`` a new media session, with IDs of their own.

``test-only-cert.pem`` and ``test-only-key.pem`` are a self-signed pair made
for these tests only; they protect nothing.

Its protobuf framing is written independently of the plugin's, so a bug in
one is not mirrored in the other.
"""

import json
import socket
import ssl
import struct
import threading
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

HERE = Path(__file__).resolve().parent
RECEIVER = "urn:x-cast:com.google.cast.receiver"
MEDIA = "urn:x-cast:com.google.cast.media"
CONNECTION = "urn:x-cast:com.google.cast.tp.connection"
HEARTBEAT = "urn:x-cast:com.google.cast.tp.heartbeat"
DEFAULT_MEDIA_RECEIVER = "CC1AD845"
VIEWER = "urn:x-cast:com.portos.viewer"
VIEWER_APP = "0A1B2C3D"  # the live view page, as registered with Google


def _uvarint(n: int) -> bytes:
    out = bytearray()
    while n >= 0x80:
        out.append((n & 0x7F) | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def _frame(source: str, destination: str, namespace: str, payload: Dict[str, Any]) -> bytes:
    def text(field: int, value: str) -> bytes:
        raw = value.encode()
        return bytes([field << 3 | 2]) + _uvarint(len(raw)) + raw

    body = b"\x08\x00" + text(2, source) + text(3, destination) + text(4, namespace) + b"\x28\x00" + text(6, json.dumps(payload))
    return struct.pack(">I", len(body)) + body


def _fields(body: bytes) -> Dict[int, Any]:
    out: Dict[int, Any] = {}
    i = 0

    def uvarint() -> int:
        nonlocal i
        value = shift = 0
        while True:
            b = body[i]
            i += 1
            value |= (b & 0x7F) << shift
            shift += 7
            if b < 0x80:
                return value

    while i < len(body):
        key = uvarint()
        if key & 7 == 0:
            out[key >> 3] = uvarint()
        else:
            n = uvarint()
            out[key >> 3] = body[i : i + n]
            i += n
    return out


class FakeCast:
    """One device. ``state`` is what it reports; ``commands`` records every
    request that changes something, as (namespace, payload)."""

    def __init__(self, name: str = "Living Room TV", volume: float = 0.25, muted: bool = False, fixed_volume: bool = False) -> None:
        self.name = name
        self.lock = threading.Lock()
        self.volume = {"controlType": "fixed" if fixed_volume else "attenuation", "level": volume, "muted": muted, "stepInterval": 0.01}
        self.app: Optional[Dict[str, Any]] = None
        self.media: Optional[Dict[str, Any]] = None
        self.view: Dict[str, Any] = {"state": "IDLE"}  # what the live view page shows
        self.commands: List[Tuple[str, Dict[str, Any]]] = []
        self.connections = 0
        self.open = 0  # connections not yet closed
        self.senders: Dict[str, Set[int]] = {}  # destination -> connections with a virtual connection to it
        self.closes: List[str] = []  # the destination of every virtual-connection CLOSE
        self.refuse_next: Optional[str] = None  # answer the next command with this error type
        self.drop_next = False  # close the connection instead of answering the next command
        self.pongs = 0  # PONGs senders sent, answering the device's PINGs
        self.clients: Dict[int, Tuple[ssl.SSLSocket, threading.Lock]] = {}  # open connections, each with a lock for writing
        self.launches = 0
        self.media_sessions = 7
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(HERE / "test-only-cert.pem", HERE / "test-only-key.pem")
        self.context = context
        self.server = socket.socket()
        self.server.bind(("127.0.0.1", 0))
        self.server.listen()
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.stopped = False

    @property
    def port(self) -> int:
        return self.server.getsockname()[1]

    @property
    def host(self) -> str:
        return f"127.0.0.1:{self.port}"

    def start(self) -> "FakeCast":
        self.thread.start()
        return self

    def stop(self) -> None:
        self.stopped = True
        # On Linux, closing a listening socket does not wake a thread
        # blocked in accept(), which would answer one more connection;
        # shutting it down first does. Elsewhere shutdown may refuse.
        try:
            self.server.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.server.close()
        self.thread.join(5)

    def run_app(self, app_id: str = "233637DE", name: str = "YouTube", media_state: Optional[str] = "PLAYING", title: str = "A video") -> None:
        """Puts an app in front, as if someone started it from a phone."""
        with self.lock:
            self.app = self._app(app_id, name, media=media_state is not None)
            self.media = {"mediaSessionId": 7, "playerState": media_state, "currentTime": 12.5, "media": {"metadata": {"title": title}}} if media_state else None
            self._broadcast("receiver-0", RECEIVER, self._receiver_status())

    def finish_media(self, reason: str = "FINISHED") -> None:
        """The media session ends: it goes ``IDLE`` with ``reason``
        (``FINISHED`` when it played to its end; ``CANCELLED``,
        ``INTERRUPTED`` or ``ERROR`` otherwise), the app's senders are told,
        and the session is gone. The app stays; the Default Media Receiver
        shows its idle screen."""
        with self.lock:
            if self.media is None or self.app is None:
                return
            ended = dict(self.media, playerState="IDLE", idleReason=reason)
            self._broadcast(self.app["transportId"], MEDIA, {"type": "MEDIA_STATUS", "status": [ended]})
            self.media = None

    def ping(self) -> None:
        """Sends the device's heartbeat PING to every open connection."""
        with self.lock:
            for sock, write in list(self.clients.values()):
                self._write(sock, write, _frame("receiver-0", "*", HEARTBEAT, {"type": "PING"}))

    def drop_connections(self) -> None:
        """Ends every open connection, as a device that goes off the network does."""
        with self.lock:
            for sock, _ in list(self.clients.values()):
                try:
                    sock.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def _app(self, app_id: str, name: str, media: bool = True) -> Dict[str, Any]:
        self.launches += 1
        session = f"session-{app_id}-{self.launches}"
        namespaces = [{"name": "urn:x-cast:com.google.cast.debugoverlay"}] + ([{"name": MEDIA}] if media else []) + ([{"name": VIEWER}] if app_id == VIEWER_APP else [])
        return {"appId": app_id, "displayName": name, "sessionId": session, "transportId": f"transport-{session}", "namespaces": namespaces, "isIdleScreen": False}

    @staticmethod
    def _write(sock: ssl.SSLSocket, write: threading.Lock, frame: bytes) -> None:
        with write:
            try:
                sock.sendall(frame)
            except OSError:
                pass  # It is closing; its own thread notices.

    def _broadcast(self, source: str, namespace: str, payload: Dict[str, Any]) -> None:
        """Tells every connection with a virtual connection to ``source``,
        as a device does (``requestId`` 0). Call with the lock held."""
        frame = _frame(source, "*", namespace, dict(payload, requestId=0))
        for client in sorted(self.senders.get(source, ())):
            if client in self.clients:
                self._write(*self.clients[client], frame)

    def _serve(self) -> None:
        while not self.stopped:
            try:
                raw, _ = self.server.accept()
            except OSError:
                return
            threading.Thread(target=self._client, args=(raw,), daemon=True).start()

    def _client(self, raw: socket.socket) -> None:
        try:
            sock = self.context.wrap_socket(raw, server_side=True)
        except (OSError, ssl.SSLError):
            raw.close()
            return
        write = threading.Lock()
        with self.lock:
            self.connections += 1
            self.open += 1
            client = self.connections
            self.clients[client] = (sock, write)
        pinged = False
        try:
            while True:
                header = self._read(sock, 4)
                if header is None:
                    return
                (n,) = struct.unpack(">I", header)
                body = self._read(sock, n)
                if body is None:
                    return
                f = _fields(body)
                source, destination, namespace = (f[k].decode() for k in (2, 3, 4))
                payload = json.loads(f[6])
                if namespace == CONNECTION:
                    self._virtual_connection(client, destination, payload.get("type"))
                    continue
                if not pinged and namespace != CONNECTION:
                    # A heartbeat the sender must answer before it gets its reply.
                    self._write(sock, write, _frame("receiver-0", source, HEARTBEAT, {"type": "PING"}))
                    pinged = True
                answer = self._handle(destination, namespace, payload)
                if answer == "DROP":
                    return
                if answer is not None:
                    if "requestId" in payload:
                        answer["requestId"] = payload["requestId"]
                    self._write(sock, write, _frame(destination, source, namespace, answer))
        except (OSError, ssl.SSLError):
            return
        finally:
            sock.close()
            with self.lock:
                # A socket closed without a CLOSE ends its virtual
                # connections, but no app takes it as its sender leaving.
                for clients in self.senders.values():
                    clients.discard(client)
                del self.clients[client]
                self.open -= 1

    def _virtual_connection(self, client: int, destination: str, kind: Any) -> None:
        with self.lock:
            clients = self.senders.setdefault(destination, set())
            if kind == "CONNECT":
                clients.add(client)
            elif kind == "CLOSE":
                self.closes.append(destination)
                clients.discard(client)
                app = self.app
                if not clients and app and app["transportId"] == destination and app["appId"] == DEFAULT_MEDIA_RECEIVER:
                    self.app, self.media = None, None

    @staticmethod
    def _read(sock: ssl.SSLSocket, n: int) -> Optional[bytes]:
        data = b""
        while len(data) < n:
            chunk = sock.recv(n - len(data))
            if not chunk:
                return None
            data += chunk
        return data

    def _receiver_status(self) -> Dict[str, Any]:
        apps = [self.app] if self.app else [{"appId": "E8C28D3C", "displayName": "Backdrop", "isIdleScreen": True, "namespaces": []}]
        return {"type": "RECEIVER_STATUS", "status": {"volume": dict(self.volume), "applications": apps}}

    def _media_status(self) -> Dict[str, Any]:
        return {"type": "MEDIA_STATUS", "status": [dict(self.media)] if self.media else []}

    def _receiver_changed(self) -> Dict[str, Any]:
        self._broadcast("receiver-0", RECEIVER, self._receiver_status())
        return self._receiver_status()

    def _media_changed(self) -> Dict[str, Any]:
        if self.app:
            self._broadcast(self.app["transportId"], MEDIA, self._media_status())
        return self._media_status()

    def _handle(self, destination: str, namespace: str, p: Dict[str, Any]) -> Any:
        kind = p.get("type")
        with self.lock:
            if namespace == HEARTBEAT:
                if kind == "PONG":
                    self.pongs += 1
                return {"type": "PONG"} if kind == "PING" else None
            if kind == "GET_STATUS" and namespace == RECEIVER:
                return self._receiver_status()
            if namespace == MEDIA and not (self.app and destination == self.app["transportId"]):
                return None  # No app has this transport: nothing answers.
            if kind == "GET_STATUS":
                return self._media_status()
            if namespace == VIEWER:
                return self._viewer(destination, p)
            self.commands.append((namespace, {k: v for k, v in p.items() if k != "requestId"}))
            if self.drop_next:
                self.drop_next = False
                return "DROP"
            if self.refuse_next:
                refusal, self.refuse_next = self.refuse_next, None
                return {"type": refusal, "reason": "TEST_REFUSAL"}
            if namespace == RECEIVER and kind == "SET_VOLUME":
                if self.volume["controlType"] == "fixed":
                    return {"type": "INVALID_REQUEST", "reason": "INVALID_COMMAND"}
                self.volume.update({k: v for k, v in p["volume"].items() if k in ("level", "muted")})
                return self._receiver_changed()
            if namespace == RECEIVER and kind == "LAUNCH":
                self.app = self._app(p["appId"], "Live view" if p["appId"] == VIEWER_APP else "Default Media Receiver")
                self.media, self.view = None, {"state": "IDLE"}
                return self._receiver_changed()
            if namespace == RECEIVER and kind == "STOP":
                self.app, self.media = None, None
                return self._receiver_changed()
            if namespace == MEDIA and self.app and destination == self.app["transportId"]:
                if kind == "LOAD":
                    self.media_sessions += 1
                    self.media = {"mediaSessionId": self.media_sessions, "playerState": "PLAYING", "currentTime": p.get("currentTime", 0), "media": p["media"]}
                    return self._media_changed()
                if self.media is None or p.get("mediaSessionId") != self.media["mediaSessionId"]:
                    return {"type": "INVALID_MEDIA_SESSION_ID"}
                if kind in ("PLAY", "PAUSE"):
                    self.media["playerState"] = "PLAYING" if kind == "PLAY" else "PAUSED"
                    return self._media_changed()
                if kind == "STOP":
                    self.media = None
                    return self._media_changed()
            return {"type": "INVALID_REQUEST", "reason": "INVALID_COMMAND"}


    def _viewer(self, destination: str, p: Dict[str, Any]) -> Any:
        """The live view page (``viewer/index.html``), without the WebRTC."""
        if not (self.app and self.app["appId"] == VIEWER_APP and destination == self.app["transportId"]):
            return None
        if p["type"] == "STATE":
            return dict(self.view, type="STATE")
        self.commands.append((VIEWER, {k: v for k, v in p.items() if k != "requestId"}))
        if self.refuse_next:
            refusal, self.refuse_next = self.refuse_next, None
            return {"type": "ERROR", "reason": refusal, "message": "test refusal"}
        if p["type"] == "OFFER":
            self.view = {"state": "CONNECTING", "viewId": p["viewId"]}
            return {"type": "OFFER", "sdp": "v=0 offer"}
        if self.view.get("viewId") != p["viewId"]:
            return {"type": "ERROR", "reason": "NO_VIEW", "message": "no view with this ID waits for an answer"}
        self.view["state"] = "PLAYING"
        return {"type": "OK"}


def mdns_reply(query_id: int, devices: List[Tuple[str, str, int, str, str]]) -> bytes:
    """``devices``: (Cast ID, IPv4 address, port, friendly name, model)."""

    def name(text: str) -> bytes:
        return b"".join(bytes([len(label)]) + label.encode() for label in text.split(".")) + b"\x00"

    def label(text: str) -> bytes:
        raw = text.encode()
        return bytes([len(raw)]) + raw

    def record(owner: bytes, rtype: int, data: bytes) -> bytes:
        return owner + struct.pack("!HHIH", rtype, 0x8001, 120, len(data)) + data

    service = b"\xc0\x0c"  # Pointer to the echoed question's name.
    answers, extra = [], []
    for cast_id, address, port, friendly, model in devices:
        instance = label(f"Chromecast-{cast_id}") + service
        answers.append(record(service, 12, instance))
        target = name(f"{cast_id}.local")
        extra.append(record(instance, 33, struct.pack("!HHH", 0, 0, port) + target))
        extra.append(record(instance, 16, label(f"id={cast_id}") + label(f"md={model}") + label(f"fn={friendly}") + label("ca=201221")))
        extra.append(record(target, 1, socket.inet_aton(address)))
    header = struct.pack("!HHHHHH", query_id, 0x8400, 1, len(answers), 0, len(extra))
    question = name("_googlecast._tcp.local") + struct.pack("!HH", 12, 1)
    return header + question + b"".join(answers) + b"".join(extra)


class FakeResponder:
    """Answers Cast PTR queries on a loopback UDP port with a unicast reply,
    plus one junk packet and a duplicate reply, which a client must ignore
    or merge."""

    def __init__(self, devices: List[Tuple[str, str, int, str, str]], ignore: int = 0) -> None:
        self.devices = devices
        self.ignore = ignore  # queries to drop first, as if lost on the air
        self.queries = 0
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.stopped = False

    @property
    def address(self) -> Tuple[str, int]:
        return self.sock.getsockname()

    def start(self) -> "FakeResponder":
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
            self.queries += 1
            if self.queries <= self.ignore:
                continue
            (query_id,) = struct.unpack("!H", packet[:2])
            try:
                self.sock.sendto(b"\x00junk", client)
                for _ in range(2):
                    self.sock.sendto(mdns_reply(query_id, self.devices), client)
            except OSError:  # Stopped meanwhile.
                return
