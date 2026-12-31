"""A small Google Cast (CASTV2) sender: TLS to the device's port 8009,
length-prefixed protobuf ``CastMessage`` frames with JSON payloads.
Standard library only; blocking calls, which the worker runs on a thread.

Each call opens its own connection, does one job and closes it, so there is
no session to keep alive or to lose. The one exception is :func:`watch`,
which keeps the connection a ``load`` made open until the media it loaded
ends, answering the device's heartbeat meanwhile. Closing it ends the virtual connection
to the platform but not the one to an app: a ``CLOSE`` tells an app that its
sender left on purpose, and the Default Media Receiver then quits, stopping
what it plays. An app's virtual connection ends with the socket, as other
Cast senders leave it. A command meant to end playback sends ``STOP``.

Cast devices present a certificate of their own, not one a public
authority signs, so the connection is encrypted but the device is not
authenticated: anything on the local network that answers on the device's
address is believed. That is the trust Cast senders on a home network have.

Errors are :class:`CastError`. ``sent`` says whether a command may have
reached the device, which decides between "nothing happened" and "outcome
unknown".
"""

import json
import socket
import ssl
import struct
import threading
import time
from typing import Any, Dict, List, Optional, Tuple

CONNECTION = "urn:x-cast:com.google.cast.tp.connection"
HEARTBEAT = "urn:x-cast:com.google.cast.tp.heartbeat"
RECEIVER = "urn:x-cast:com.google.cast.receiver"
MEDIA = "urn:x-cast:com.google.cast.media"
SENDER = "sender-portos"
PLATFORM = "receiver-0"
# The Default Media Receiver: plays a media URL without an app of its own.
DEFAULT_MEDIA_RECEIVER = "CC1AD845"
# What the plugin and its live view page (viewer/index.html) talk on.
VIEWER = "urn:x-cast:com.portos.viewer"
MAX_FRAME = 64 * 1024
# Payload types a device answers a request with when it refuses it.
REFUSALS = ("INVALID_REQUEST", "LAUNCH_ERROR", "LOAD_FAILED", "LOAD_CANCELLED", "INVALID_PLAYER_STATE", "INVALID_MEDIA_SESSION_ID")
# While watching: how often to look whether the watch was cancelled, how
# long to stay quiet before sending a PING of our own, and how long the
# device may stay silent (answering no PING) before it counts as gone.
WATCH_WAKE = 0.25
PING_EVERY = 5.0
SILENCE_LIMIT = 30.0


class CastError(Exception):
    """A failed Cast call.

    ``sent``: the command may have reached the device. ``refusal``: the
    device answered with a refusal of this type (it then changed nothing).
    """

    def __init__(self, message: str, sent: bool = False, refusal: Optional[str] = None) -> None:
        super().__init__(message)
        self.message = message
        self.sent = sent
        self.refusal = refusal


def _varint(n: int) -> bytes:
    out = b""
    while True:
        low = n & 0x7F
        n >>= 7
        if n:
            out += bytes([low | 0x80])
        else:
            return out + bytes([low])


def _text(field: int, value: str) -> bytes:
    raw = value.encode()
    return _varint(field << 3 | 2) + _varint(len(raw)) + raw


def encode(source: str, destination: str, namespace: str, payload: Dict[str, Any]) -> bytes:
    """One frame: a 4-byte big-endian length, then the CastMessage
    (protocol_version 0, source, destination, namespace, payload_type 0
    (string), payload_utf8)."""
    body = (
        _varint(1 << 3)
        + _varint(0)
        + _text(2, source)
        + _text(3, destination)
        + _text(4, namespace)
        + _varint(5 << 3)
        + _varint(0)
        + _text(6, json.dumps(payload, separators=(",", ":")))
    )
    return struct.pack(">I", len(body)) + body


def _read_varint(buf: bytes, i: int) -> Tuple[int, int]:
    value, shift = 0, 0
    while True:
        if i >= len(buf) or shift > 63:
            raise ValueError("truncated varint")
        byte = buf[i]
        i += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, i


def decode(body: bytes) -> Dict[int, Any]:
    """The CastMessage's fields by number; unknown fields are kept and ignored."""
    fields: Dict[int, Any] = {}
    i = 0
    while i < len(body):
        key, i = _read_varint(body, i)
        number, wire = key >> 3, key & 7
        if wire == 0:
            fields[number], i = _read_varint(body, i)
        elif wire == 2:
            length, i = _read_varint(body, i)
            if i + length > len(body):
                raise ValueError("truncated field")
            fields[number] = body[i : i + length]
            i += length
        else:
            raise ValueError(f"unsupported wire type {wire}")
    return fields


class Connection:
    """One connection to a device's platform receiver, with virtual
    connections opened to apps as needed."""

    def __init__(self, host: str, port: int, timeout: float, context: Optional[ssl.SSLContext] = None) -> None:
        self.deadline = time.monotonic() + timeout
        self.timeout = timeout
        self.next_id = 0
        self.sent = False
        self.connected: List[str] = []
        self.buffer = b""  # bytes read but not yet taken as a frame
        if context is None:
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE
        try:
            raw = socket.create_connection((host, port), timeout=timeout)
        except OSError as e:
            raise CastError(f"cannot reach the Cast device at {host}:{port}: {e}") from None
        try:
            self.sock = context.wrap_socket(raw)
        except (OSError, ssl.SSLError) as e:
            raw.close()
            raise CastError(f"TLS with the Cast device at {host}:{port} failed: {e}") from None
        self.join(PLATFORM)

    def __enter__(self) -> "Connection":
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def close(self) -> None:
        """Closes the platform's virtual connection, then the socket. No
        ``CLOSE`` goes to an app (see the module's notes): the Default Media
        Receiver quits when its last sender closes, stopping playback."""
        try:
            self.sock.sendall(encode(SENDER, PLATFORM, CONNECTION, {"type": "CLOSE"}))
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass

    def join(self, destination: str) -> None:
        """Opens the virtual connection a receiver or app needs before it answers."""
        if destination not in self.connected:
            self._send(destination, CONNECTION, {"type": "CONNECT", "origin": {}})
            self.connected.append(destination)

    def _send(self, destination: str, namespace: str, payload: Dict[str, Any]) -> None:
        try:
            self.sock.sendall(encode(SENDER, destination, namespace, payload))
        except OSError as e:
            raise CastError(f"sending to the Cast device failed: {e}", sent=self.sent) from None

    def _fill(self, n: int) -> None:
        """Reads until ``n`` bytes are buffered. A timeout keeps what was
        read, so a frame cut by one is completed by the next read."""
        while len(self.buffer) < n:
            remaining = self.deadline - time.monotonic()
            if remaining <= 0:
                raise socket.timeout("timed out")
            self.sock.settimeout(remaining)
            chunk = self.sock.recv(max(n - len(self.buffer), 4096))
            if not chunk:
                raise ConnectionError("the device closed the connection")
            self.buffer += chunk

    def _receive(self) -> Tuple[str, str, Dict[str, Any]]:
        """The next message: (source, namespace, payload)."""
        self._fill(4)
        (length,) = struct.unpack(">I", self.buffer[:4])
        if length > MAX_FRAME:
            raise ValueError(f"frame of {length} bytes is too large")
        self._fill(4 + length)
        body, self.buffer = self.buffer[4 : 4 + length], self.buffer[4 + length :]
        fields = decode(body)
        source = fields.get(2, b"").decode(errors="replace")
        namespace = fields.get(4, b"").decode(errors="replace")
        payload = json.loads(fields.get(6, b"{}") or b"{}")
        if not isinstance(payload, dict):
            raise ValueError("payload is not an object")
        return source, namespace, payload

    def request(self, destination: str, namespace: str, payload: Dict[str, Any], command: bool = False) -> Dict[str, Any]:
        """Sends ``payload`` with a new request ID and returns the device's
        answer to it. ``command``: the request changes something, so a
        failure after sending it leaves the outcome unknown."""
        self.next_id += 1
        request_id = self.next_id
        self._send(destination, namespace, dict(payload, requestId=request_id))
        if command:
            self.sent = True
        try:
            while True:
                source, ns, answer = self._receive()
                if ns == HEARTBEAT and answer.get("type") == "PING":
                    self._send(source, HEARTBEAT, {"type": "PONG"})
                    continue
                if ns == namespace and answer.get("requestId") == request_id:
                    kind = str(answer.get("type", ""))
                    if kind in REFUSALS:
                        reason = answer.get("reason") or answer.get("detailedErrorCode") or kind
                        raise CastError(f"the Cast device refused the request: {reason}", refusal=kind)
                    return answer
        except CastError:
            raise
        except socket.timeout:
            raise CastError("the Cast device did not answer in time", sent=self.sent) from None
        except (OSError, ValueError) as e:
            raise CastError(f"reading from the Cast device failed: {e}", sent=self.sent) from None

    def receiver_status(self) -> Dict[str, Any]:
        return self.request(PLATFORM, RECEIVER, {"type": "GET_STATUS"}).get("status") or {}

    def media_status(self, app: Dict[str, Any]) -> Optional[Dict[str, Any]]:
        """The app's current media session, or None when it has none."""
        if not supports_media(app):
            return None
        transport = str(app.get("transportId") or "")
        if not transport:
            return None
        self.join(transport)
        sessions = self.request(transport, MEDIA, {"type": "GET_STATUS"}).get("status") or []
        return sessions[0] if sessions and isinstance(sessions[0], dict) else None


def supports_media(app: Dict[str, Any]) -> bool:
    return any(isinstance(n, dict) and n.get("name") == MEDIA for n in app.get("namespaces") or [])


def foreground_app(status: Dict[str, Any]) -> Optional[Dict[str, Any]]:
    """The running app, ignoring the idle screen (backdrop)."""
    for app in status.get("applications") or []:
        if isinstance(app, dict) and not app.get("isIdleScreen"):
            return app
    return None


def has_namespace(app: Dict[str, Any], namespace: str) -> bool:
    return any(isinstance(n, dict) and n.get("name") == namespace for n in app.get("namespaces") or [])


def launch(c: Connection, app_id: str, namespace: Optional[str] = None) -> Tuple[Dict[str, Any], bool]:
    """The app ``app_id``, started unless it already runs, and whether this
    started it. Waits until it lists its transport and ``namespace``."""

    def ready(app: Optional[Dict[str, Any]]) -> bool:
        return app is not None and app.get("appId") == app_id and bool(app.get("transportId")) and (namespace is None or has_namespace(app, namespace))

    app = foreground_app(c.receiver_status())
    launched = app is None or app.get("appId") != app_id
    if launched:
        status = c.request(PLATFORM, RECEIVER, {"type": "LAUNCH", "appId": app_id}, command=True).get("status") or {}
        app = foreground_app(status)
    # A launch is answered when the app starts, which may be before it lists
    # its transport; ask until it does.
    while not ready(app):
        if time.monotonic() >= c.deadline:
            raise CastError("the app on the Cast device did not start in time", sent=c.sent)
        time.sleep(0.2)
        app = foreground_app(c.receiver_status())
    assert app is not None
    return app, launched


def _ask_viewer(c: Connection, app: Dict[str, Any], payload: Dict[str, Any], command: bool = False) -> Dict[str, Any]:
    transport = str(app["transportId"])
    c.join(transport)
    answer = c.request(transport, VIEWER, payload, command=command)
    if answer.get("type") == "ERROR":
        raise CastError(f"the live view page refused the request: {answer.get('message')}", refusal=str(answer.get("reason") or "VIEW_FAILED"))
    return answer


def viewer_offer(host: str, port: int, timeout: float, app_id: str, view: Dict[str, Any]) -> str:
    """Opens the live view page and returns its SDP offer for ``view``."""
    with Connection(host, port, timeout) as c:
        app, _ = launch(c, app_id, VIEWER)
        sdp = _ask_viewer(c, app, dict(view, type="OFFER"), command=True).get("sdp")
        if not isinstance(sdp, str) or not sdp:
            raise CastError("the live view page sent no offer", sent=True)
        return sdp


def viewer_answer(host: str, port: int, timeout: float, app_id: str, view_id: str, sdp: str) -> None:
    """Gives the live view page the answer to the offer it made."""
    with Connection(host, port, timeout) as c:
        app = foreground_app(c.receiver_status())
        if app is None or app.get("appId") != app_id or not has_namespace(app, VIEWER):
            raise CastError("the live view page is not open", refusal="NO_VIEW")
        _ask_viewer(c, app, {"type": "ANSWER", "viewId": view_id, "sdp": sdp}, command=True)


def viewer_stop(host: str, port: int, timeout: float, app_id: str, view_id: str) -> bool:
    """Closes the live view page if it shows ``view_id``; False, sending no
    command, when it does not."""
    with Connection(host, port, timeout) as c:
        app = foreground_app(c.receiver_status())
        if app is None or app.get("appId") != app_id or not has_namespace(app, VIEWER):
            return False
        if _ask_viewer(c, app, {"type": "STATE"}).get("viewId") != view_id:
            return False
        c.request(PLATFORM, RECEIVER, {"type": "STOP", "sessionId": app["sessionId"]}, command=True)
        return True


def read_status(host: str, port: int, timeout: float, viewer_app: Optional[str] = None) -> Dict[str, Any]:
    """The device's volume, foreground app and media session:
    ``{"volume": {...}, "app": {...} | None, "media": {...} | None}``; and,
    while the app is ``viewer_app``, what it shows as ``"viewer"``."""
    with Connection(host, port, timeout) as c:
        status = c.receiver_status()
        app = foreground_app(status)
        media = c.media_status(app) if app else None
        result = {"volume": status.get("volume") or {}, "app": app, "media": media}
        if app and viewer_app and app.get("appId") == viewer_app and has_namespace(app, VIEWER):
            try:
                result["viewer"] = _ask_viewer(c, app, {"type": "STATE"})
            except CastError as e:
                if e.refusal is None:
                    raise
        return result


def set_volume(host: str, port: int, timeout: float, level: Optional[float] = None, muted: Optional[bool] = None) -> None:
    volume: Dict[str, Any] = {}
    if level is not None:
        volume["level"] = max(0.0, min(1.0, level))
    if muted is not None:
        volume["muted"] = muted
    with Connection(host, port, timeout) as c:
        c.request(PLATFORM, RECEIVER, {"type": "SET_VOLUME", "volume": volume}, command=True)


def media_command(host: str, port: int, timeout: float, kind: str) -> bool:
    """Sends PLAY, PAUSE or STOP to the foreground app's media session.
    False when there is no media session to send it to (nothing is sent).
    STOP with no media session, or on the Default Media Receiver (which
    shows nothing but its media), stops the foreground app instead."""
    with Connection(host, port, timeout) as c:
        app = foreground_app(c.receiver_status())
        if app is None:
            return False
        if kind == "STOP" and app.get("appId") == DEFAULT_MEDIA_RECEIVER and app.get("sessionId"):
            c.request(PLATFORM, RECEIVER, {"type": "STOP", "sessionId": app["sessionId"]}, command=True)
            return True
        media = c.media_status(app)
        if media is None or "mediaSessionId" not in media:
            if kind == "STOP" and app.get("sessionId"):
                c.request(PLATFORM, RECEIVER, {"type": "STOP", "sessionId": app["sessionId"]}, command=True)
                return True
            return False
        c.request(str(app["transportId"]), MEDIA, {"type": kind, "mediaSessionId": media["mediaSessionId"]}, command=True)
        return True


class Loaded:
    """What :func:`load` started: the Default Media Receiver's app session
    and transport, whether this load launched it, and the media session the
    load made, with the media's duration in seconds when the device gave
    one. ``connection`` is the load's connection when it was kept open."""

    def __init__(self, session: str, transport: str, launched: bool, media_session: Optional[int], duration: Optional[float], connection: Optional[Connection]) -> None:
        self.session = session
        self.transport = transport
        self.launched = launched
        self.media_session = media_session
        self.duration = duration
        self.connection = connection


def load(host: str, port: int, timeout: float, media: Dict[str, Any], current_time: float = 0.0, keep: bool = False) -> Loaded:
    """Starts the Default Media Receiver (unless it already runs) and loads
    ``media``. ``keep``: leave the connection open, in the result, for
    :func:`watch`; the caller then closes it."""
    c = Connection(host, port, timeout)
    try:
        app, launched = launch(c, DEFAULT_MEDIA_RECEIVER)
        transport = str(app["transportId"])
        c.join(transport)
        answer = c.request(transport, MEDIA, {"type": "LOAD", "media": media, "autoplay": True, "currentTime": current_time}, command=True)
    except BaseException:
        c.close()
        raise
    sessions = [s for s in answer.get("status") or [] if isinstance(s, dict)]
    media_session = sessions[0].get("mediaSessionId") if sessions else None
    duration = (sessions[0].get("media") or {}).get("duration") if sessions else None
    loaded = Loaded(
        str(app.get("sessionId") or ""),
        transport,
        launched,
        media_session if isinstance(media_session, int) and not isinstance(media_session, bool) else None,
        float(duration) if isinstance(duration, (int, float)) and not isinstance(duration, bool) and duration > 0 else None,
        c if keep else None,
    )
    if not keep:
        c.close()
    return loaded


def watch(loaded: Loaded, cancel: threading.Event, limit: float) -> str:
    """Watches the media session ``loaded`` made, on the connection the load
    kept open, until it ends; blocking. When it plays to its end (``IDLE``,
    ``FINISHED``) it stops the app session the load used, with a receiver
    ``STOP`` as :func:`media_command` sends, and returns ``"stopped"``.

    Otherwise it sends nothing and returns why it stopped watching:
    ``"cancelled"`` (``cancel`` was set), ``"ended"`` (the session ended
    some other way: cancelled, interrupted, an error), ``"replaced"`` (another
    media session or app took over, or the app stopped), ``"gone"`` (the
    device closed the connection or fell silent) or ``"limit"`` (``limit``
    seconds passed). Just before stopping it asks the device again which app
    runs, so it never stops a session that has since been replaced.

    The caller closes the connection, which sends no ``CLOSE`` to the app."""
    c = loaded.connection
    assert c is not None, "load(keep=True) keeps the connection watch needs"
    c.sent = False  # The load was answered; from here only STOP is a command.
    end = time.monotonic() + limit
    heard = sent = time.monotonic()
    try:
        while True:
            now = time.monotonic()
            if cancel.is_set():
                return "cancelled"
            if now >= end:
                return "limit"
            if now - heard > SILENCE_LIMIT:
                return "gone"
            if now - sent >= PING_EVERY:
                c._send(PLATFORM, HEARTBEAT, {"type": "PING"})
                sent = now
            c.deadline = min(now + WATCH_WAKE, end)
            try:
                source, namespace, payload = c._receive()
            except socket.timeout:
                continue
            heard = time.monotonic()
            verdict = _judge(loaded, source, namespace, payload)
            if verdict == "ping":
                c._send(source, HEARTBEAT, {"type": "PONG"})
                sent = heard
            elif verdict == "finished":
                break
            elif verdict is not None:
                return verdict
        if cancel.is_set():
            return "cancelled"
        c.deadline = time.monotonic() + c.timeout
        app = foreground_app(c.receiver_status())
        if app is None or app.get("sessionId") != loaded.session:
            return "replaced"
        c.request(PLATFORM, RECEIVER, {"type": "STOP", "sessionId": loaded.session}, command=True)
        return "stopped"
    except CastError as e:
        if e.sent or e.refusal is not None:
            raise
        return "gone"
    except (OSError, ValueError):
        return "gone"


def _judge(loaded: Loaded, source: str, namespace: str, payload: Dict[str, Any]) -> Optional[str]:
    """What one message the device sent while watching means: ``"ping"``,
    ``"finished"``, a reason to stop watching (see :func:`watch`), or None."""
    kind = payload.get("type")
    if namespace == HEARTBEAT:
        return "ping" if kind == "PING" else None
    if namespace == CONNECTION and kind == "CLOSE" and source in (PLATFORM, loaded.transport):
        return "replaced"
    if namespace == RECEIVER and kind == "RECEIVER_STATUS" and source == PLATFORM:
        app = foreground_app(payload.get("status") or {})
        return None if app is not None and app.get("sessionId") == loaded.session else "replaced"
    if namespace == MEDIA and kind == "MEDIA_STATUS" and source == loaded.transport:
        sessions = [s for s in payload.get("status") or [] if isinstance(s, dict)]
        if not sessions:
            return "ended"
        for session in sessions:
            if session.get("mediaSessionId") != loaded.media_session:
                return "replaced"
            if session.get("playerState") == "IDLE" and session.get("idleReason"):
                return "finished" if session["idleReason"] == "FINISHED" else "ended"
    return None
