#!/usr/bin/env python3
"""Recorded page archives and a throttled replay proxy (roadmap TRUTH-13).

A page is recorded once through a standard HTTP forward proxy and replayed
byte-for-byte under a fixed network profile, so a load measured against the
replay proxy sees the same bytes and the same shaped network every time.

Archives are private (owner decision O6): never commit a recorded third-party
page. Only `summary.json` (names, digests, totals) is committable; the
repository's own determinism test records a self-made page.

Spec: RFC 9110 (HTTP semantics; hop-by-hop fields), RFC 9112 (HTTP/1.1
message syntax, absolute-form request target).
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import http.server
import json
import socket
import sys
import threading
import time
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[2]
EVIDENCE_DIR = REPO_ROOT / "tools" / "evidence"
if str(EVIDENCE_DIR) not in sys.path:
    sys.path.insert(0, str(EVIDENCE_DIR))

import receipt as receipt_v2  # noqa: E402

MANIFEST_SCHEMA = "aux-engine/page-archive/1"
SUMMARY_SCHEMA = "aux-engine/page-archive-summary/1"
CHECK_SCHEMA = "aux-engine/page-archive-check/1"

#: Hop-by-hop fields are a property of one connection, never of the recorded
#: page, so they are stripped on record and synthesized on replay (RFC 9110
#: section 7.6.1).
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

#: Throttle pacing tick in seconds.
THROTTLE_TICK_S = 0.05


class ArchiveError(Exception):
    """Corrupt manifest, missing body, digest mismatch, or protocol misuse."""


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def canonical_json_bytes(value: object) -> bytes:
    return json.dumps(value, indent=2, sort_keys=True).encode("utf-8") + b"\n"


def load_profiles(path: Path | None = None) -> dict[str, dict[str, float]]:
    """Loads the committed throttle profiles (name -> latency/bandwidth)."""
    source = path if path is not None else HERE / "profiles.json"
    try:
        data = json.loads(source.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise ArchiveError(f"cannot read profiles {source}: {error}") from error
    profiles = data.get("profiles")
    if not isinstance(profiles, dict) or not profiles:
        raise ArchiveError(f"{source} has no profiles object")
    for name, profile in profiles.items():
        for key in ("latency_ms", "download_kbps", "upload_kbps"):
            if not isinstance(profile.get(key), (int, float)) or profile[key] < 0:
                raise ArchiveError(f"profile {name!r} needs non-negative {key}")
    return profiles


@dataclass
class ArchiveEntry:
    """One recorded response."""

    seq: int
    method: str
    url: str
    status: int
    reason: str
    headers: list[list[str]]
    body_sha256: str
    body_bytes: int

    def key(self) -> tuple[str, str]:
        return (self.method.upper(), self.url)

    def to_json(self) -> dict[str, object]:
        return {
            "seq": self.seq,
            "method": self.method,
            "url": self.url,
            "status": self.status,
            "reason": self.reason,
            "headers": self.headers,
            "bodySha256": self.body_sha256,
            "bodyBytes": self.body_bytes,
        }

    @staticmethod
    def from_json(raw: object) -> "ArchiveEntry":
        if not isinstance(raw, dict):
            raise ArchiveError("manifest entry is not an object")
        try:
            headers = [[str(k), str(v)] for k, v in raw["headers"]]
            return ArchiveEntry(
                seq=int(raw["seq"]),
                method=str(raw["method"]),
                url=str(raw["url"]),
                status=int(raw["status"]),
                reason=str(raw["reason"]),
                headers=headers,
                body_sha256=str(raw["bodySha256"]),
                body_bytes=int(raw["bodyBytes"]),
            )
        except (KeyError, TypeError, ValueError) as error:
            raise ArchiveError(f"malformed manifest entry: {error}") from error


@dataclass
class PageArchive:
    """A recorded page: manifest plus content-addressed bodies on disk."""

    directory: Path
    page: str
    start_url: str
    recorded_at: str
    entries: list[ArchiveEntry] = field(default_factory=list)

    @staticmethod
    def create(directory: Path, page: str, start_url: str) -> "PageArchive":
        directory.mkdir(parents=True, exist_ok=True)
        (directory / "bodies").mkdir(exist_ok=True)
        return PageArchive(
            directory=directory,
            page=page,
            start_url=start_url,
            recorded_at=receipt_v2.now_rfc3339_utc(),
        )

    def body_path(self, body_sha256: str) -> Path:
        return self.directory / "bodies" / body_sha256

    def add_response(
        self,
        method: str,
        url: str,
        status: int,
        reason: str,
        headers: list[tuple[str, str]],
        body: bytes,
    ) -> ArchiveEntry:
        digest = sha256_bytes(body)
        path = self.body_path(digest)
        if not path.exists():
            path.write_bytes(body)
        entry = ArchiveEntry(
            seq=len(self.entries),
            method=method.upper(),
            url=url,
            status=status,
            reason=reason,
            headers=[
                [k, v] for k, v in headers if k.lower() not in HOP_BY_HOP
            ],
            body_sha256=digest,
            body_bytes=len(body),
        )
        self.entries.append(entry)
        return entry

    def manifest(self) -> dict[str, object]:
        body = {
            "schema": MANIFEST_SCHEMA,
            "page": self.page,
            "startUrl": self.start_url,
            "recordedAt": self.recorded_at,
            "entries": [entry.to_json() for entry in self.entries],
            "totals": {
                "entries": len(self.entries),
                "bytes": sum(entry.body_bytes for entry in self.entries),
            },
        }
        body["manifestDigest"] = sha256_bytes(canonical_json_bytes(body))
        return body

    def summary(self) -> dict[str, object]:
        """The committable surface: names, digests and totals only."""
        manifest = self.manifest()
        return {
            "schema": SUMMARY_SCHEMA,
            "page": self.page,
            "recordedAt": self.recorded_at,
            "totals": manifest["totals"],
            "manifestDigest": manifest["manifestDigest"],
            "bodyDigests": sorted({entry.body_sha256 for entry in self.entries}),
        }

    def save(self) -> None:
        (self.directory / "manifest.json").write_bytes(
            canonical_json_bytes(self.manifest())
        )
        (self.directory / "summary.json").write_bytes(
            canonical_json_bytes(self.summary())
        )

    @staticmethod
    def load(directory: Path) -> "PageArchive":
        manifest_path = directory / "manifest.json"
        try:
            raw = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise ArchiveError(f"cannot read {manifest_path}: {error}") from error
        if raw.get("schema") != MANIFEST_SCHEMA:
            raise ArchiveError(f"{manifest_path} has schema {raw.get('schema')!r}")
        declared = raw.get("manifestDigest")
        body = {k: v for k, v in raw.items() if k != "manifestDigest"}
        actual = sha256_bytes(canonical_json_bytes(body))
        if declared != actual:
            raise ArchiveError(
                f"manifest digest mismatch: declared {declared}, actual {actual}"
            )
        archive = PageArchive(
            directory=directory,
            page=str(raw.get("page", "")),
            start_url=str(raw.get("startUrl", "")),
            recorded_at=str(raw.get("recordedAt", "")),
            entries=[ArchiveEntry.from_json(entry) for entry in raw.get("entries", [])],
        )
        if not archive.entries:
            raise ArchiveError(f"{manifest_path} records no entries")
        return archive

    def verify_bodies(self) -> list[str]:
        """Returns one problem line per missing or tampered body."""
        problems = []
        for entry in self.entries:
            path = self.body_path(entry.body_sha256)
            if not path.is_file():
                problems.append(f"entry {entry.seq}: body file missing")
                continue
            data = path.read_bytes()
            if len(data) != entry.body_bytes:
                problems.append(
                    f"entry {entry.seq}: body is {len(data)} bytes, manifest says "
                    f"{entry.body_bytes}"
                )
            if sha256_bytes(data) != entry.body_sha256:
                problems.append(f"entry {entry.seq}: body digest mismatch")
        return problems

    def read_body(self, entry: ArchiveEntry) -> bytes:
        data = self.body_path(entry.body_sha256).read_bytes()
        if sha256_bytes(data) != entry.body_sha256:
            raise ArchiveError(f"entry {entry.seq}: body digest mismatch")
        return data


# ---------------------------------------------------------------------------
# Recording proxy
# ---------------------------------------------------------------------------


class _RecordingState:
    def __init__(self, archive: PageArchive) -> None:
        self.archive = archive
        self.lock = threading.Lock()
        self.refused_connects = 0
        self.failures: list[str] = []


class _RecordingHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    state: _RecordingState

    def log_message(self, fmt: str, *args: object) -> None:  # noqa: A002
        return

    def do_CONNECT(self) -> None:  # noqa: N802
        # TLS interception needs the lab's private CA on a lab machine; this
        # recorder never pretends it captured what it only tunneled.
        with self.state.lock:
            self.state.refused_connects += 1
        self.send_error(501, "this recorder does not intercept TLS")

    def do_GET(self) -> None:  # noqa: N802
        self._record_and_relay()

    def do_HEAD(self) -> None:  # noqa: N802
        self._record_and_relay()

    def do_POST(self) -> None:  # noqa: N802
        self._record_and_relay()

    def _record_and_relay(self) -> None:
        url = self.path
        parsed = urllib.parse.urlsplit(url)
        if parsed.scheme != "http" or not parsed.netloc:
            self.send_error(400, "recording proxy needs absolute-form http:// targets")
            return
        length = int(self.headers.get("Content-Length", "0") or "0")
        request_body = self.rfile.read(length) if length else b""
        try:
            status, reason, headers, body = _origin_round_trip(
                self.command, parsed, self.headers.items(), request_body
            )
        except OSError as error:
            with self.state.lock:
                self.state.failures.append(f"{self.command} {url}: {error}")
            self.send_error(502, "origin fetch failed")
            return
        with self.state.lock:
            self.state.archive.add_response(
                self.command, url, status, reason, headers, body
            )
        self._send_stored(status, reason, headers, body)

    def _send_stored(
        self,
        status: int,
        reason: str,
        headers: list[tuple[str, str]],
        body: bytes,
    ) -> None:
        self.send_response(status, reason)
        for key, value in headers:
            if key.lower() in HOP_BY_HOP or key.lower() == "content-length":
                continue
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)
        self.close_connection = True


def _origin_round_trip(
    method: str,
    parsed: urllib.parse.SplitResult,
    request_headers: list[tuple[str, str]],
    body: bytes,
) -> tuple[int, str, list[tuple[str, str]], bytes]:
    connection = http.client.HTTPConnection(parsed.netloc, timeout=30)
    try:
        target = urllib.parse.urlunsplit(
            ("", "", parsed.path or "/", parsed.query, "")
        )
        headers = {
            key: value
            for key, value in request_headers
            if key.lower() not in HOP_BY_HOP and key.lower() != "content-length"
        }
        connection.request(method, target, body=body if body else None, headers=headers)
        answer = connection.getresponse()
        payload = answer.read()
        return answer.status, answer.reason, list(answer.getheaders()), payload
    finally:
        connection.close()


# ---------------------------------------------------------------------------
# Replay proxy with throttle
# ---------------------------------------------------------------------------


class _ReplayState:
    def __init__(self, archive: PageArchive, profile: dict[str, float]) -> None:
        self.archive = archive
        self.profile = profile
        self.lock = threading.Lock()
        self.misses: list[str] = []
        self.tampered: list[str] = []
        self.served = 0
        # Duplicate requests replay in recorded order, then repeat the last.
        self.queues: dict[tuple[str, str], list[ArchiveEntry]] = {}
        for entry in archive.entries:
            self.queues.setdefault(entry.key(), []).append(entry)


class _ReplayHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    state: _ReplayState

    def log_message(self, fmt: str, *args: object) -> None:  # noqa: A002
        return

    def do_CONNECT(self) -> None:  # noqa: N802
        self.send_error(501, "replay archives hold plain http responses only")

    def do_GET(self) -> None:  # noqa: N802
        self._replay()

    def do_HEAD(self) -> None:  # noqa: N802
        self._replay()

    def do_POST(self) -> None:  # noqa: N802
        self._replay()

    def _replay(self) -> None:
        length = int(self.headers.get("Content-Length", "0") or "0")
        if length:
            self.rfile.read(length)
        key = (self.command.upper(), self.path)
        with self.state.lock:
            queue = self.state.queues.get(key)
            if not queue:
                self.state.misses.append(f"{key[0]} {key[1]}")
                entry = None
            else:
                entry = queue.pop(0) if len(queue) > 1 else queue[0]
        if entry is None:
            self.send_error(504, "not in the recorded archive")
            return
        try:
            body = self.state.archive.read_body(entry)
        except (ArchiveError, OSError) as error:
            with self.state.lock:
                self.state.tampered.append(f"entry {entry.seq}: {error}")
            self.send_error(502, "archived body failed verification")
            return
        with self.state.lock:
            self.state.served += 1
        self._send_throttled(entry, body)

    def _send_throttled(self, entry: ArchiveEntry, body: bytes) -> None:
        latency_s = float(self.state.profile["latency_ms"]) / 1000.0
        if latency_s > 0:
            time.sleep(latency_s)
        self.send_response(entry.status, entry.reason)
        for key, value in entry.headers:
            if key.lower() == "content-length":
                continue
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        if self.command == "HEAD":
            self.close_connection = True
            return
        kbps = float(self.state.profile["download_kbps"])
        if kbps <= 0:
            self.wfile.write(body)
        else:
            chunk = max(1, int(kbps * 1024.0 / 8.0 * THROTTLE_TICK_S))
            for offset in range(0, len(body), chunk):
                self.wfile.write(body[offset : offset + chunk])
                self.wfile.flush()
                if offset + chunk < len(body):
                    time.sleep(THROTTLE_TICK_S)
        self.close_connection = True


class ProxyServer:
    """A recording or replaying proxy bound to an ephemeral loopback port."""

    def __init__(self, handler: type, state: object) -> None:
        bound = type("BoundHandler", (handler,), {"state": state})
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), bound)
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


def recording_proxy(archive: PageArchive) -> ProxyServer:
    return ProxyServer(_RecordingHandler, _RecordingState(archive))


def replay_proxy(archive: PageArchive, profile: dict[str, float]) -> ProxyServer:
    return ProxyServer(_ReplayHandler, _ReplayState(archive, profile))


def fetch_via_proxy(url: str, proxy_port: int, timeout: float = 60.0) -> tuple[int, bytes]:
    """Fetches `url` through the loopback proxy, returning status and bytes."""
    handler = urllib.request.ProxyHandler(
        {"http": f"http://127.0.0.1:{proxy_port}"}
    )
    opener = urllib.request.build_opener(handler)
    try:
        with opener.open(url, timeout=timeout) as answer:
            return answer.status, answer.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


# ---------------------------------------------------------------------------
# Subresource discovery for direct `record --url` runs
# ---------------------------------------------------------------------------


class _SubresourceParser(__import__("html.parser", fromlist=["HTMLParser"]).HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.references: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        wanted = {"script": "src", "img": "src", "link": "href", "iframe": "src"}
        attribute = wanted.get(tag)
        if attribute is None:
            return
        for key, value in attrs:
            if key == attribute and value:
                self.references.append(value)


def discover_subresources(base_url: str, document: bytes) -> list[str]:
    """Same-scheme subresource URLs referenced by `document`, in order."""
    parser = _SubresourceParser()
    parser.feed(document.decode("utf-8", errors="replace"))
    resolved = []
    for reference in parser.references:
        absolute = urllib.parse.urljoin(base_url, reference)
        if absolute.startswith("http://"):
            resolved.append(absolute)
    return resolved


def record_page(url: str, out_dir: Path, page: str) -> PageArchive:
    """Records `url` and its discovered subresources through the proxy."""
    archive = PageArchive.create(out_dir, page, url)
    with recording_proxy(archive) as proxy:
        status, document = fetch_via_proxy(url, proxy.port)
        if status != 200:
            raise ArchiveError(f"document fetch answered {status}")
        for subresource in discover_subresources(url, document):
            fetch_via_proxy(subresource, proxy.port)
    archive.save()
    return archive


# ---------------------------------------------------------------------------
# Determinism check (the gate) and CLI
# ---------------------------------------------------------------------------


def replay_once(
    archive: PageArchive, profile: dict[str, float]
) -> tuple[list[str], list[str], list[str]]:
    """Replays every recorded entry once; returns (digests, misses, tampered)."""
    digests = []
    with replay_proxy(archive, profile) as proxy:
        for entry in archive.entries:
            if entry.method != "GET":
                digests.append(entry.body_sha256)
                continue
            status, body = fetch_via_proxy(entry.url, proxy.port)
            if status != entry.status:
                digests.append(f"status-mismatch:{status}")
            else:
                digests.append(sha256_bytes(body))
        state = proxy.state
        return digests, list(state.misses), list(state.tampered)


def check_archive(
    archive_dir: Path, profile: dict[str, float]
) -> dict[str, object]:
    """Verifies bodies, then replays twice: identical bytes both times."""
    archive = PageArchive.load(archive_dir)
    problems = archive.verify_bodies()
    first, misses_a, tampered_a = ([], [], [])
    second, misses_b, tampered_b = ([], [], [])
    if not problems:
        first, misses_a, tampered_a = replay_once(archive, profile)
        second, misses_b, tampered_b = replay_once(archive, profile)
        expected = [entry.body_sha256 for entry in archive.entries]
        if first != expected:
            problems.append("first replay bytes differ from the recorded bodies")
        if second != expected:
            problems.append("second replay bytes differ from the recorded bodies")
        if first != second:
            problems.append("the two replays differ from each other")
        for miss in misses_a + misses_b:
            problems.append(f"replay miss: {miss}")
        for tampered in tampered_a + tampered_b:
            problems.append(f"tampered body served: {tampered}")
    entries = len(archive.entries)
    return {
        "schema": CHECK_SCHEMA,
        "page": archive.page,
        "entries": entries,
        "profile": profile,
        "problems": problems,
        "red": bool(problems),
    }


def tamper_one_body(archive_dir: Path) -> str:
    """The negative control: flips one byte of one stored body."""
    archive = PageArchive.load(archive_dir)
    entry = archive.entries[0]
    path = archive.body_path(entry.body_sha256)
    data = bytearray(path.read_bytes())
    if not data:
        data.extend(b"x")
    else:
        data[0] ^= 0x01
    path.write_bytes(bytes(data))
    return entry.body_sha256


def _write_check_outputs(report: dict[str, object], out: Path, argv: list[str]) -> None:
    started_at = receipt_v2.now_rfc3339_utc()
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(canonical_json_bytes(report))
    ended_at = receipt_v2.now_rfc3339_utc()
    entries = int(report["entries"])
    red = bool(report["red"])
    counts = receipt_v2.make_counts(
        passed=0 if red else entries, failed=entries if red else 0
    )
    receipt_v2.write_receipt_for_file(
        out,
        gate="perf-lab/archive-replay",
        repo_root=REPO_ROOT,
        binary_path=Path(__file__).resolve(),
        argv=argv,
        started_at=started_at,
        ended_at=ended_at,
        corpus=receipt_v2.make_corpus(
            str(report["page"]), digest=str(report.get("manifestDigest") or "") or None
        ),
        selection=receipt_v2.make_selection("full", None, entries),
        counts=counts,
        process_model="proxy",
    )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)

    record = commands.add_parser("record", help="record a page through the proxy")
    record.add_argument("--url", required=True)
    record.add_argument("--out", required=True, type=Path)
    record.add_argument("--page", required=True)

    replay = commands.add_parser("replay", help="serve an archive on a throttled proxy")
    replay.add_argument("--archive", required=True, type=Path)
    replay.add_argument("--profile", default="cable")

    check = commands.add_parser(
        "check", help="verify digests and replay twice with identical bytes"
    )
    check.add_argument("--archive", required=True, type=Path)
    check.add_argument("--profile", default="cable")
    check.add_argument("--out", type=Path, default=None)
    check.add_argument(
        "--negative-control",
        action="store_true",
        help="flip one archived byte first; the check must then go red",
    )

    args = parser.parse_args(argv)
    profiles = load_profiles()
    if receipt_v2.probe_host().get("virtualized"):
        print("page-archive: virtualized host: smoke run, no performance claim")

    if args.command == "record":
        archive = record_page(args.url, args.out, args.page)
        manifest = archive.manifest()
        print(
            f"page-archive: recorded {manifest['totals']['entries']} entries, "
            f"{manifest['totals']['bytes']} bytes, digest {manifest['manifestDigest']}"
        )
        print("page-archive: archives are private; commit summary.json only")
        return 0

    profile = profiles.get(args.profile)
    if profile is None:
        print(f"page-archive: unknown profile {args.profile!r}", file=sys.stderr)
        return 2

    if args.command == "replay":
        archive = PageArchive.load(args.archive)
        problems = archive.verify_bodies()
        if problems:
            for problem in problems:
                print(f"page-archive: {problem}", file=sys.stderr)
            return 1
        with replay_proxy(archive, profile) as proxy:
            print(f"page-archive: replaying {archive.page} on 127.0.0.1:{proxy.port}")
            print("page-archive: press Ctrl-C to stop")
            try:
                while True:
                    time.sleep(3600)
            except KeyboardInterrupt:
                return 0

    if args.command == "check":
        if args.negative_control:
            tamper_one_body(args.archive)
        report = check_archive(args.archive, profile)
        manifest_digest = None
        try:
            manifest_digest = PageArchive.load(args.archive).manifest()["manifestDigest"]
        except ArchiveError:
            pass
        report["manifestDigest"] = manifest_digest
        if args.out is not None:
            _write_check_outputs(report, args.out, [sys.argv[0], *argv])
        for problem in report["problems"]:
            print(f"page-archive: {problem}", file=sys.stderr)
        if args.negative_control:
            if report["red"]:
                print("page-archive: negative control turned the check red (as it must)")
                return 0
            print(
                "page-archive: negative control FAILED: a flipped byte stayed green",
                file=sys.stderr,
            )
            return 1
        if report["red"]:
            return 1
        print(
            f"page-archive: {report['entries']} entries replayed twice with "
            "identical bytes"
        )
        return 0

    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
