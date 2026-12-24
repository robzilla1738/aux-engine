"""The recording proxy, the replay proxy and the client that drives them.

Spec: RFC 9110 sections 7.6.1 (hop-by-hop fields), 9.3.6 (CONNECT) and 14
(range requests); RFC 9112 sections 3.2 (request targets), 7.1 (chunked
coding) and 8 (incomplete messages).
"""

from __future__ import annotations

import hashlib
import http.client
import http.server
import ssl
import threading
import time
import urllib.parse
from dataclasses import dataclass, field

from authority import LocalAuthority, subject_alt_name

#: Hop-by-hop fields are a property of one connection, never of the recorded
#: page, so they are stripped on record and synthesized on replay.
HOP_BY_HOP = frozenset(
    {
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailers",
        "transfer-encoding",
        "upgrade",
    }
)

#: Longest stretch of link time one write reserves, so that connections take
#: turns.
LINK_SLICE_S = 0.01


@dataclass
class Response:
    """One HTTP answer. `status` 0 means the connection closed unanswered."""

    status: int = 0
    reason: str = ""
    headers: list[tuple[str, str]] = field(default_factory=list)
    body: bytes = b""
    truncated: bool = False
    declared_length: int | None = None

    def bodiless(self, method: str) -> bool:
        return method == "HEAD" or self.status in (204, 304)

    def announced_length(self) -> int:
        """The `Content-Length` a replay sends: more than the bytes it has
        for a body that was cut short, so the client sees the cut."""
        if not self.truncated:
            return len(self.body)
        if self.declared_length and self.declared_length > len(self.body):
            return self.declared_length
        return len(self.body) + 1


NO_ANSWER = Response(truncated=True)


class SharedLink:
    """One direction of one network link: every byte of every connection
    takes its turn on it."""

    def __init__(self, kbps: float = 0.0) -> None:
        self.bytes_per_s = kbps * 1024.0 / 8.0
        self._lock = threading.Lock()
        self._free_at = 0.0

    def slice_bytes(self) -> int:
        if not self.bytes_per_s:
            return 65536
        return max(1, min(16384, int(self.bytes_per_s * LINK_SLICE_S)))

    def cross(self, count: int) -> None:
        """Returns once `count` more bytes have crossed."""
        if not self.bytes_per_s or not count:
            return
        with self._lock:
            self._free_at = max(time.monotonic(), self._free_at) + count / self.bytes_per_s
            arrives = self._free_at
        delay = arrives - time.monotonic()
        if delay > 0:
            time.sleep(delay)


def read_response(connection: http.client.HTTPConnection) -> Response:
    """Reads the answer on `connection`, keeping what arrived of a cut one."""
    try:
        answer = connection.getresponse()
    except (OSError, http.client.HTTPException):
        return NO_ANSWER
    declared = answer.getheader("Content-Length", "")
    truncated = False
    try:
        body = answer.read()
    except http.client.IncompleteRead as error:
        body, truncated = error.partial, True
    except (OSError, http.client.HTTPException):
        body, truncated = b"", True
    return Response(
        status=answer.status,
        reason=answer.reason,
        headers=list(answer.getheaders()),
        body=body,
        truncated=truncated,
        declared_length=int(declared) if declared.isdigit() else None,
    )


def _send_request(
    connection: http.client.HTTPConnection,
    method: str,
    target: str,
    headers: list[tuple[str, str]],
    body: bytes,
) -> Response:
    names = {name.lower() for name, _ in headers}
    try:
        connection.putrequest(
            method, target, skip_host="host" in names, skip_accept_encoding=True
        )
        for name, value in headers:
            connection.putheader(name, value)
        if body or method in ("POST", "PUT", "PATCH"):
            connection.putheader("Content-Length", str(len(body)))
        connection.endheaders(body or None)
        return read_response(connection)
    except (OSError, http.client.HTTPException):
        return NO_ANSWER
    finally:
        connection.close()


def _path_and_query(parts: urllib.parse.SplitResult) -> str:
    return urllib.parse.urlunsplit(("", "", parts.path or "/", parts.query, ""))


def proxied_request(
    proxy_port: int,
    url: str,
    method: str = "GET",
    body: bytes = b"",
    headers: list[tuple[str, str]] | None = None,
    context: ssl.SSLContext | None = None,
    timeout: float = 60.0,
) -> Response:
    """One request through a proxy on loopback; follows no redirect."""
    parts = urllib.parse.urlsplit(url)
    if parts.scheme == "https":
        connection = http.client.HTTPSConnection(
            "127.0.0.1", proxy_port, timeout=timeout, context=context
        )
        connection.set_tunnel(parts.hostname or "", parts.port or 443)
        target = _path_and_query(parts)
    else:
        connection = http.client.HTTPConnection("127.0.0.1", proxy_port, timeout=timeout)
        target = url
    sent = list(headers or [])
    if parts.scheme != "https":
        sent.append(("Host", parts.netloc))
    return _send_request(connection, method, target, sent, body)


def origin_round_trip(
    method: str,
    url: str,
    headers: list[tuple[str, str]],
    body: bytes,
    context: ssl.SSLContext,
) -> Response:
    """Asks the real server. Its certificate is always verified."""
    parts = urllib.parse.urlsplit(url)
    if parts.scheme == "https":
        connection = http.client.HTTPSConnection(parts.netloc, timeout=30, context=context)
    else:
        connection = http.client.HTTPConnection(parts.netloc, timeout=30)
    forwarded = [
        (name, value)
        for name, value in headers
        if name.lower() not in HOP_BY_HOP and name.lower() not in ("content-length", "expect")
    ]
    return _send_request(connection, method, _path_and_query(parts), forwarded, body)


def request_key(
    method: str, url: str, byte_range: str | None, body: bytes
) -> tuple[str, str, str, str]:
    """What has to match for a recorded answer to be the answer."""
    digest = hashlib.sha256(body).hexdigest() if body else ""
    return (method.upper(), url, byte_range or "", digest)


class _ProxyState:
    def __init__(self, authority: LocalAuthority | None) -> None:
        self.lock = threading.Lock()
        self.refused_connects = 0
        self._authority = authority
        self.owns_authority = authority is None

    @property
    def authority(self) -> LocalAuthority:
        with self.lock:
            if self._authority is None:
                self._authority = LocalAuthority()
            return self._authority

    def close(self) -> None:
        if self.owns_authority and self._authority is not None:
            self._authority.close()


class _ProxyHandler(http.server.BaseHTTPRequestHandler):
    """Reads plain proxy requests and, after `CONNECT`, the requests inside a
    TLS tunnel it terminates."""

    protocol_version = "HTTP/1.1"
    tunnel: str | None = None

    def log_message(self, fmt: str, *args: object) -> None:  # noqa: A002
        return

    def finish(self) -> None:
        super().finish()
        if self.tunnel:
            self.connection.close()

    def do_CONNECT(self) -> None:  # noqa: N802
        host, _, port = self.path.rpartition(":")
        host = host.strip("[]")
        if self.tunnel or subject_alt_name(host) is None or not port.isdigit():
            with self.state.lock:
                self.state.refused_connects += 1
            self.send_error(400, "not a tunnel this proxy can open")
            return
        context = self.state.authority.server_context(host)
        self.send_response_only(200, "Connection established")
        self.end_headers()
        try:
            self.connection = context.wrap_socket(self.connection, server_side=True)
        except OSError:
            # The client does not trust this authority.
            self.close_connection = True
            return
        self.rfile = self.connection.makefile("rb")
        self.wfile = self.connection.makefile("wb")
        shown = f"[{host}]" if ":" in host else host
        self.tunnel = f"https://{shown}" + ("" if port == "443" else f":{port}")
        self.close_connection = False

    def target(self) -> str | None:
        if self.tunnel:
            return self.tunnel + self.path
        parts = urllib.parse.urlsplit(self.path)
        return self.path if parts.scheme == "http" and parts.netloc else None

    def request_body(self, uplink: SharedLink) -> bytes:
        head = len(self.requestline) + len(str(self.headers)) + 2
        uplink.cross(head)
        if "chunked" not in self.headers.get("Transfer-Encoding", "").lower():
            return self._read_exactly(
                int(self.headers.get("Content-Length", "0") or "0"), uplink
            )
        body = bytearray()
        while True:
            size = int(self.rfile.readline().split(b";")[0].strip() or b"0", 16)
            if size == 0:
                while self.rfile.readline().strip():
                    pass
                return bytes(body)
            body += self._read_exactly(size, uplink)
            self.rfile.readline()

    def _read_exactly(self, length: int, uplink: SharedLink) -> bytes:
        body = bytearray()
        while len(body) < length:
            piece = self.rfile.read(min(uplink.slice_bytes(), length - len(body)))
            if not piece:
                break
            uplink.cross(len(piece))
            body += piece
        return bytes(body)

    def send_recorded(self, response: Response, downlink: SharedLink) -> None:
        """Sends exactly `response`: no header of this proxy's own beyond the
        connection's."""
        self.close_connection = True
        if response.status == 0:
            return
        bodiless = response.bodiless(self.command)
        headers = [
            (name, value)
            for name, value in response.headers
            if name.lower() not in HOP_BY_HOP
            and (bodiless or name.lower() != "content-length")
        ]
        if not bodiless:
            headers.append(("Content-Length", str(response.announced_length())))
        headers.append(("Connection", "close"))
        self.send_response_only(response.status, response.reason)
        for name, value in headers:
            self.send_header(name, value)
        downlink.cross(sum(len(name) + len(value) + 4 for name, value in headers) + 19)
        self.end_headers()
        if bodiless:
            return
        step = downlink.slice_bytes()
        for offset in range(0, len(response.body), step):
            piece = response.body[offset : offset + step]
            downlink.cross(len(piece))
            self.wfile.write(piece)
            self.wfile.flush()

    def relay(self) -> None:
        raise NotImplementedError

    def do_GET(self) -> None:  # noqa: N802
        self.relay()

    do_HEAD = do_POST = do_PUT = do_DELETE = do_PATCH = do_OPTIONS = do_GET


class RecordingState(_ProxyState):
    def __init__(self, archive, authority, origin_context: ssl.SSLContext) -> None:
        super().__init__(authority)
        self.archive = archive
        self.origin_context = origin_context


class _RecordingHandler(_ProxyHandler):
    state: RecordingState

    def relay(self) -> None:
        url = self.target()
        if url is None:
            self.send_error(400, "recording proxy needs absolute-form targets")
            return
        unshaped = SharedLink()
        sent = self.request_body(unshaped)
        response = origin_round_trip(
            self.command, url, list(self.headers.items()), sent, self.state.origin_context
        )
        with self.state.lock:
            self.state.archive.add_exchange(
                self.command, url, self.headers.get("Range"), sent, response
            )
        self.send_recorded(response, unshaped)


class ReplayState(_ProxyState):
    def __init__(self, archive, profile: dict[str, float], authority) -> None:
        super().__init__(authority)
        self.archive = archive
        self.latency_s = float(profile["latency_ms"]) / 1000.0
        self.uplink = SharedLink(float(profile["upload_kbps"]))
        self.downlink = SharedLink(float(profile["download_kbps"]))
        self.misses: list[str] = []
        self.tampered: list[str] = []
        self.served = 0
        # Duplicate requests replay in recorded order, then repeat the last.
        self.queues: dict[tuple, list] = {}
        for entry in archive.entries:
            self.queues.setdefault(entry.key(), []).append(entry)


class _ReplayHandler(_ProxyHandler):
    state: ReplayState

    def relay(self) -> None:
        url = self.target()
        sent = self.request_body(self.state.uplink)
        key = request_key(self.command, url or self.path, self.headers.get("Range"), sent)
        with self.state.lock:
            queue = self.state.queues.get(key)
            entry = None
            if queue:
                entry = queue.pop(0) if len(queue) > 1 else queue[0]
            else:
                self.state.misses.append(f"{key[0]} {key[1]}")
        if entry is None:
            self.send_error(504, "not in the recorded archive")
            return
        try:
            body = self.state.archive.read_body(entry)
        except Exception as error:  # a damaged archive answers, and is reported
            with self.state.lock:
                self.state.tampered.append(f"entry {entry.seq}: {error}")
            self.send_error(502, "archived body failed verification")
            return
        with self.state.lock:
            self.state.served += 1
        if self.state.latency_s > 0:
            time.sleep(self.state.latency_s)
        self.send_recorded(entry.response(body), self.state.downlink)


class _Server(http.server.ThreadingHTTPServer):
    # Python's default backlog of 5 drops connections a page opens at once,
    # and the client retries each a second or more later.
    request_queue_size = 128


class ProxyServer:
    """A recording or replaying proxy bound to an ephemeral loopback port."""

    def __init__(self, handler: type, state: _ProxyState) -> None:
        bound = type("BoundHandler", (handler,), {"state": state})
        self.server = _Server(("127.0.0.1", 0), bound)
        self.state = state
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    @property
    def port(self) -> int:
        return self.server.server_address[1]

    def __enter__(self) -> "ProxyServer":
        self.thread.start()
        return self

    def __exit__(self, *exc: object) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=10)
        self.state.close()


def recording_proxy(archive, authority=None, origin_ca=None) -> ProxyServer:
    """Records what passes into `archive`. `origin_ca` adds a root the real
    server may chain to, beside the system's."""
    origin_context = ssl.create_default_context()
    if origin_ca is not None:
        origin_context.load_verify_locations(cafile=str(origin_ca))
    return ProxyServer(
        _RecordingHandler, RecordingState(archive, authority, origin_context)
    )


def replay_proxy(archive, profile: dict[str, float], authority=None) -> ProxyServer:
    return ProxyServer(_ReplayHandler, ReplayState(archive, profile, authority))
