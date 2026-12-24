#!/usr/bin/env python3
"""Recorded page archives and a throttled replay proxy (roadmap TRUTH-13).

A page is recorded once through a standard HTTP forward proxy and replayed
byte-for-byte under a fixed network profile, so a load measured against the
replay proxy sees the same bytes and the same shaped network every time.
https sites are recorded and replayed by ending TLS in the proxy under a
certificate authority made for that run alone.

Archives are private (owner decision O6): never commit a recorded third-party
page. Only `summary.json` (names, digests, totals) is committable; the
repository's own determinism test records a self-made page.

Spec: RFC 9110 (HTTP semantics; hop-by-hop fields), RFC 9112 (HTTP/1.1
message syntax, absolute-form request target).
"""

from __future__ import annotations

import argparse
import hashlib
import html.parser
import json
import signal
import subprocess
import sys
import tempfile
import time
import urllib.parse
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[2]
for _directory in (HERE, REPO_ROOT / "tools" / "evidence"):
    if str(_directory) not in sys.path:
        sys.path.insert(0, str(_directory))

import receipt as receipt_v2  # noqa: E402
from authority import AuthorityError, LocalAuthority  # noqa: E402
from proxies import (  # noqa: E402
    HOP_BY_HOP,
    ProxyServer,
    Response,
    proxied_request,
    recording_proxy,
    replay_proxy,
)

MANIFEST_SCHEMA = "aux-engine/page-archive/2"
SUMMARY_SCHEMA = "aux-engine/page-archive-summary/1"
CHECK_SCHEMA = "aux-engine/page-archive-check/1"

#: Longest redirect chain the recorder follows.
MAX_REDIRECTS = 20
REDIRECTS = (301, 302, 303, 307, 308)

#: Longest wait for a driven browser to load one page.
BROWSER_TIMEOUT_S = 120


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


def _refuse_a_repository(directory: Path) -> None:
    """Archives are private (O6), so none is written where it could be
    committed."""
    target = directory.resolve()
    for parent in (target, *target.parents):
        if (parent / ".git").exists():
            raise ArchiveError(f"{target} is inside the repository at {parent}")


@dataclass
class ArchiveEntry:
    """One recorded exchange."""

    seq: int
    method: str
    url: str
    status: int
    reason: str
    headers: list[list[str]]
    body_sha256: str
    body_bytes: int
    request_range: str | None = None
    request_body_sha256: str | None = None
    truncated: bool = False
    declared_length: int | None = None

    def key(self) -> tuple[str, str, str, str]:
        return (
            self.method,
            self.url,
            self.request_range or "",
            self.request_body_sha256 or "",
        )

    def response(self, body: bytes) -> Response:
        return Response(
            status=self.status,
            reason=self.reason,
            headers=[(name, value) for name, value in self.headers],
            body=body,
            truncated=self.truncated,
            declared_length=self.declared_length,
        )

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
            "requestRange": self.request_range,
            "requestBodySha256": self.request_body_sha256,
            "truncated": self.truncated,
            "declaredLength": self.declared_length,
        }

    @staticmethod
    def from_json(raw: object) -> "ArchiveEntry":
        if not isinstance(raw, dict):
            raise ArchiveError("manifest entry is not an object")
        try:
            headers = [[str(k), str(v)] for k, v in raw["headers"]]
            declared = raw["declaredLength"]
            return ArchiveEntry(
                seq=int(raw["seq"]),
                method=str(raw["method"]),
                url=str(raw["url"]),
                status=int(raw["status"]),
                reason=str(raw["reason"]),
                headers=headers,
                body_sha256=str(raw["bodySha256"]),
                body_bytes=int(raw["bodyBytes"]),
                request_range=raw["requestRange"],
                request_body_sha256=raw["requestBodySha256"],
                truncated=bool(raw["truncated"]),
                declared_length=None if declared is None else int(declared),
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
        _refuse_a_repository(directory)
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

    def _store(self, data: bytes) -> str:
        digest = sha256_bytes(data)
        path = self.body_path(digest)
        if not path.exists():
            path.write_bytes(data)
        return digest

    def add_exchange(
        self,
        method: str,
        url: str,
        byte_range: str | None,
        request_body: bytes,
        response: Response,
    ) -> ArchiveEntry:
        entry = ArchiveEntry(
            seq=len(self.entries),
            method=method.upper(),
            url=url,
            status=response.status,
            reason=response.reason,
            headers=[
                [k, v] for k, v in response.headers if k.lower() not in HOP_BY_HOP
            ],
            body_sha256=self._store(response.body),
            body_bytes=len(response.body),
            request_range=byte_range,
            request_body_sha256=self._store(request_body) if request_body else None,
            truncated=response.truncated,
            declared_length=response.declared_length,
        )
        self.entries.append(entry)
        return entry

    def request_body(self, entry: ArchiveEntry) -> bytes:
        if entry.request_body_sha256 is None:
            return b""
        return self.body_path(entry.request_body_sha256).read_bytes()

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
            "truncated": sum(entry.truncated for entry in self.entries),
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
            sent = entry.request_body_sha256
            if sent is not None:
                stored = self.body_path(sent)
                if not stored.is_file() or sha256_bytes(stored.read_bytes()) != sent:
                    problems.append(f"entry {entry.seq}: request body damaged")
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
# Recording
# ---------------------------------------------------------------------------


def normalized_url(url: str) -> str:
    """`url` as a browser requests it, which is how the proxy records it: no
    fragment, a lower-case scheme and host, no default port, a path."""
    parts = urllib.parse.urlsplit(url)
    scheme = parts.scheme.lower()
    host = parts.hostname or ""
    if ":" in host:
        host = f"[{host}]"
    if parts.port is not None and parts.port != {"http": 80, "https": 443}.get(scheme):
        host = f"{host}:{parts.port}"
    return urllib.parse.urlunsplit((scheme, host, parts.path or "/", parts.query, ""))


class _SubresourceParser(html.parser.HTMLParser):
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
    """http(s) subresource URLs referenced by `document`, in order."""
    parser = _SubresourceParser()
    parser.feed(document.decode("utf-8", errors="replace"))
    resolved = []
    for reference in parser.references:
        absolute = urllib.parse.urljoin(base_url, reference)
        if absolute.lower().startswith(("http://", "https://")):
            resolved.append(normalized_url(absolute))
    return resolved


def _redirect_target(url: str, status: int, headers) -> str | None:
    if status not in REDIRECTS:
        return None
    for name, value in headers:
        if name.lower() == "location":
            return normalized_url(urllib.parse.urljoin(url, value))
    return None


def _follow(url: str, proxy: ProxyServer) -> tuple[str, Response]:
    """Fetches `url` through the proxy, following redirects as a browser does."""
    context = proxy.state.authority.client_context()
    response = Response()
    for _ in range(MAX_REDIRECTS):
        response = proxied_request(proxy.port, url, context=context)
        target = _redirect_target(url, response.status, response.headers)
        if target is None:
            break
        url = target
    return url, response


def browser_command(
    browser: Path, profile: str, proxy_port: int, pins: list[str], url: str
) -> list[str]:
    """Loads `url` once in a throwaway profile. The recording authority is
    trusted by its key pins, for this profile alone."""
    return [
        str(browser),
        "--headless=new",
        f"--user-data-dir={profile}",
        f"--proxy-server=http://127.0.0.1:{proxy_port}",
        "--proxy-bypass-list=<-loopback>",
        f"--ignore-certificate-errors-spki-list={','.join(pins)}",
        # Only the page's own requests belong in the archive, and nothing else
        # should leave the machine.
        "--no-first-run",
        "--no-default-browser-check",
        "--no-pings",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-domain-reliability",
        "--disable-extensions",
        "--disable-client-side-phishing-detection",
        "--disable-quic",
        "--disable-sync",
        "--allow-browser-signin=false",
        "--disable-features=AimEnabled,AimServerEligibilityEnabled,"
        "NetworkTimeServiceQuerying,OptimizationHints,MediaRouter,"
        "Translate,AutofillServerCommunication",
        "--dump-dom",
        url,
    ]


def _drive_browser(browser: Path, url: str, proxy: ProxyServer) -> None:
    pins = proxy.state.authority.spki_sha256()
    with tempfile.TemporaryDirectory(prefix="aux-archive-profile-") as profile:
        try:
            subprocess.run(
                browser_command(browser, profile, proxy.port, pins, url),
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=BROWSER_TIMEOUT_S,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise ArchiveError(f"the recording browser failed: {error}") from error


def _require_document(archive: PageArchive, url: str) -> None:
    """A recording without its document, whole and successful, is no page."""
    status = 0
    for _ in range(MAX_REDIRECTS):
        entry = next((e for e in archive.entries if e.url == url), None)
        if entry is None:
            break
        status = entry.status
        target = _redirect_target(url, status, entry.headers)
        if target is None:
            if status == 200 and not entry.truncated:
                return
            break
        url = target
    raise ArchiveError(f"the document was not recorded: it answered {status}")


def record_page(
    url: str,
    out_dir: Path,
    page: str,
    origin_ca: Path | None = None,
    browser: Path | None = None,
) -> PageArchive:
    """Records `url` through the proxy: with `browser`, what it loads;
    without, the document and the subresources its markup names."""
    url = normalized_url(url)
    archive = PageArchive.create(out_dir, page, url)
    with recording_proxy(archive, origin_ca=origin_ca) as proxy:
        if browser is not None:
            _drive_browser(browser, url, proxy)
        else:
            final, response = _follow(url, proxy)
            if response.status == 200 and not response.truncated:
                for subresource in discover_subresources(final, response.body):
                    _follow(subresource, proxy)
    _require_document(archive, url)
    archive.save()
    return archive


def fetch_via_proxy(url: str, proxy_port: int, timeout: float = 60.0) -> tuple[int, bytes]:
    """Fetches plain-http `url` through the loopback proxy."""
    response = proxied_request(proxy_port, url, timeout=timeout)
    return response.status, response.body


# ---------------------------------------------------------------------------
# Determinism check (the gate) and CLI
# ---------------------------------------------------------------------------

#: What a replayed answer is compared on.
COMPARED = ("status", "headers", "body", "completeness")


def _recorded(entry: ArchiveEntry) -> tuple:
    """The answer `entry` must replay as, in `COMPARED` order."""
    response = entry.response(b"")
    bodiless = response.bodiless(entry.method)
    headers = [
        (name, value)
        for name, value in response.headers
        if bodiless or name.lower() != "content-length"
    ]
    if entry.status and not bodiless:
        length = entry.body_bytes
        if entry.truncated:
            declared = entry.declared_length or 0
            length = declared if declared > length else length + 1
        headers.append(("Content-Length", str(length)))
    return entry.status, headers, entry.body_sha256, entry.truncated


def _observed(response: Response) -> tuple:
    headers = [(n, v) for n, v in response.headers if n.lower() != "connection"]
    return response.status, headers, sha256_bytes(response.body), response.truncated


def replay_once(
    archive: PageArchive, profile: dict[str, float], authority: LocalAuthority
) -> tuple[list[tuple], list[str], list[str]]:
    """Replays every recorded request once; returns (answers, misses,
    tampered)."""
    context = authority.client_context()
    answers = []
    with replay_proxy(archive, profile, authority) as proxy:
        for entry in archive.entries:
            sent = archive.request_body(entry)
            headers = [("Range", entry.request_range)] if entry.request_range else []
            response = proxied_request(
                proxy.port, entry.url, entry.method, sent, headers, context
            )
            answers.append(_observed(response))
        state = proxy.state
        return answers, list(state.misses), list(state.tampered)


def _differences(archive: PageArchive, answers: list[tuple], replay: str) -> list[str]:
    problems = []
    for entry, got in zip(archive.entries, answers):
        differing = [
            part
            for part, want, have in zip(COMPARED, _recorded(entry), got)
            if want != have
        ]
        if differing:
            problems.append(
                f"{replay} replay: entry {entry.seq} ({entry.method}) differs from "
                f"the recording in {', '.join(differing)}"
            )
    return problems


def _seal_problems(archive: PageArchive, summary: Path) -> list[str]:
    """The manifest's own digest only finds damage: whoever edits it can seal
    it again. The summary written at recording time names the digest it had."""
    try:
        sealed = json.loads(summary.read_text(encoding="utf-8"))["manifestDigest"]
    except (OSError, ValueError, KeyError, TypeError) as error:
        return [f"no summary to hold the manifest to: {error}"]
    if sealed != archive.manifest()["manifestDigest"]:
        return ["the manifest is not the one the summary names"]
    return []


def check_archive(
    archive_dir: Path, profile: dict[str, float], summary: Path | None = None
) -> dict[str, object]:
    """Holds the manifest to its summary (`summary`, or the one beside it),
    verifies bodies, then replays twice: the recorded answers both times."""
    archive = PageArchive.load(archive_dir)
    problems = _seal_problems(archive, summary or archive_dir / "summary.json")
    problems += archive.verify_bodies()
    if not problems:
        with LocalAuthority() as authority:
            first, misses_a, tampered_a = replay_once(archive, profile, authority)
            second, misses_b, tampered_b = replay_once(archive, profile, authority)
        problems += _differences(archive, first, "first")
        problems += _differences(archive, second, "second")
        if first != second:
            problems.append("the two replays differ from each other")
        if misses_a or misses_b:
            problems.append(f"{len(misses_a) + len(misses_b)} recorded requests missed")
        for tampered in tampered_a + tampered_b:
            problems.append(f"tampered body served: {tampered}")
    return {
        "schema": CHECK_SCHEMA,
        "page": archive.page,
        "entries": len(archive.entries),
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


def _write_check_outputs(
    report: dict[str, object], out: Path, argv: list[str], started_at: str
) -> None:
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
    record.add_argument(
        "--browser",
        type=Path,
        default=None,
        help="a Chromium to load the page with, in a throwaway profile",
    )
    record.add_argument(
        "--origin-ca",
        type=Path,
        default=None,
        help="a further root the site's certificate may chain to",
    )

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
        "--summary",
        type=Path,
        default=None,
        help="the committed summary to hold the manifest to; default: the "
        "archive's own",
    )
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
        archive = record_page(
            args.url, args.out, args.page, args.origin_ca, args.browser
        )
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
        # A measuring tool reads these lines through a pipe.
        sys.stdout.reconfigure(line_buffering=True)
        # Ending it removes what it made, as Ctrl-C does.
        signal.signal(signal.SIGTERM, signal.default_int_handler)
        with replay_proxy(archive, profile) as proxy:
            authority = proxy.state.authority
            print(f"page-archive: replaying {archive.page} on 127.0.0.1:{proxy.port}")
            print(f"page-archive: https clients must trust {authority.ca_path}")
            print(f"page-archive: or pin {','.join(authority.spki_sha256())}")
            print("page-archive: press Ctrl-C to stop")
            try:
                while True:
                    time.sleep(3600)
            except KeyboardInterrupt:
                return 0

    if args.command == "check":
        if args.negative_control:
            tamper_one_body(args.archive)
        started_at = receipt_v2.now_rfc3339_utc()
        report = check_archive(args.archive, profile, args.summary)
        manifest_digest = None
        try:
            manifest_digest = PageArchive.load(args.archive).manifest()["manifestDigest"]
        except ArchiveError:
            pass
        report["manifestDigest"] = manifest_digest
        if args.out is not None:
            _write_check_outputs(report, args.out, [sys.argv[0], *argv], started_at)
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


def _run(argv: list[str]) -> int:
    try:
        return main(argv)
    except (ArchiveError, AuthorityError) as error:
        print(f"page-archive: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(_run(sys.argv[1:]))
