#!/usr/bin/env python3
"""The replay proxy shapes one link and answers every recorded request as
recorded. Records self-made pages only (owner decision O6).

The client here is its own: it follows no redirect and adds no header, so it
sees exactly what the proxies send."""

from __future__ import annotations

import concurrent.futures
import http.client
import http.server
import json
import os
import select
import shutil
import signal
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import page_archive as pa

BIG = bytes(200_000)
SMALL = b"s" * 500
OPEN = {"latency_ms": 0, "download_kbps": 0, "upload_kbps": 0}
DATE = "Tue, 22 Dec 2026 10:00:00 GMT"


class _Origin(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args: object) -> None:  # noqa: A002
        return

    def _answer(self, status: int, body: bytes, extra: tuple = ()) -> None:
        self.send_response_only(status)
        self.send_header("Server", "fixture")
        self.send_header("Date", DATE)
        for name, value in extra:
            self.send_header(name, value)
        if status != 204:
            self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)
        self.close_connection = True

    def _request_body(self) -> bytes:
        return self.rfile.read(int(self.headers.get("Content-Length", "0")))

    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/moved":
            self._answer(302, b"", (("Location", "/page"),))
        elif self.path == "/page":
            self._answer(200, b'<script src="/cut.js"></script><img src="/ok">')
        elif self.path == "/cut.js":
            self.send_response_only(200)
            self.send_header("Content-Length", "1000")
            self.end_headers()
            self.wfile.write(b"var cut = 1;")
            self.close_connection = True
        elif self.path == "/cut-chunked":
            self.send_response_only(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            self.wfile.write(b"4\r\nhalf\r\n")
            self.close_connection = True
        elif self.path == "/scripted":
            self._answer(
                200,
                b"<!DOCTYPE html><script>fetch('/by-script',"
                b"{method:'POST',body:'asked'})</script>",
                (("Content-Type", "text/html"),),
            )
        elif self.path == "/range":
            wanted = self.headers.get("Range", "")
            self._answer(206, b"R:" + wanted.encode())
        elif self.path.startswith("/big"):
            self._answer(200, BIG)
        elif self.path == "/small":
            self._answer(200, SMALL)
        else:
            self._answer(200, b"ok")

    def do_HEAD(self) -> None:  # noqa: N802
        self._answer(200, b"x" * 4321)

    def do_POST(self) -> None:  # noqa: N802
        self._answer(200, b"posted:" + self._request_body()[:32])

    def do_PUT(self) -> None:  # noqa: N802
        self._answer(201, b"put:" + self._request_body()[:32])

    def do_OPTIONS(self) -> None:  # noqa: N802
        self._answer(204, b"", (("Allow", "GET, PUT"),))


class Origin:
    def __init__(self, context: ssl.SSLContext | None = None) -> None:
        self.context = context

    def __enter__(self) -> "Origin":
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Origin)
        scheme = "http"
        if self.context is not None:
            self.server.socket = self.context.wrap_socket(
                self.server.socket, server_side=True
            )
            scheme = "https"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.url = f"{scheme}://127.0.0.1:{self.server.server_address[1]}"
        return self

    def __exit__(self, *exc: object) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=10)


def ask(proxy_port, url, method="GET", body=None, headers=(), context=None):
    """One request through the proxy: (status, header list, body, complete)."""
    if url.startswith("https://"):
        authority, _, path = url[len("https://") :].partition("/")
        host, _, port = authority.rpartition(":")
        connection = http.client.HTTPSConnection(
            "127.0.0.1", proxy_port, timeout=30, context=context
        )
        connection.set_tunnel(host, int(port))
        target = f"/{path}"
    else:
        connection = http.client.HTTPConnection("127.0.0.1", proxy_port, timeout=30)
        target = url
    try:
        connection.request(method, target, body=body, headers=dict(headers))
        answer = connection.getresponse()
        try:
            return answer.status, answer.getheaders(), answer.read(), True
        except http.client.IncompleteRead as error:
            return answer.status, answer.getheaders(), error.partial, False
    finally:
        connection.close()


class SharedLinkTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name) / "arch"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def record(self, *requests: tuple) -> tuple[pa.PageArchive, str]:
        """Records `(method, path, body, headers)` requests; returns the
        archive and the origin's base URL."""
        archive = pa.PageArchive.create(self.dir, "self-made", "http://fixture/")
        with Origin() as origin, pa.recording_proxy(archive) as proxy:
            for method, path, body, headers in requests:
                ask(proxy.port, origin.url + path, method, body, headers)
        archive.save()
        return pa.PageArchive.load(self.dir), origin.url

    def get(self, *paths: str) -> tuple[pa.PageArchive, str]:
        return self.record(*[("GET", path, None, ()) for path in paths])

    def check(self) -> dict:
        return pa.check_archive(self.dir, OPEN)

    def test_parallel_downloads_share_one_link(self) -> None:
        archive, base = self.get(*[f"/big{n}" for n in range(6)])
        profile = {**OPEN, "download_kbps": 8000}
        with pa.replay_proxy(archive, profile) as proxy:
            started = time.monotonic()
            with concurrent.futures.ThreadPoolExecutor(6) as pool:
                bodies = list(
                    pool.map(lambda n: ask(proxy.port, f"{base}/big{n}")[2], range(6))
                )
            elapsed = time.monotonic() - started
        self.assertEqual([len(body) for body in bodies], [len(BIG)] * 6)
        # 1.2 MB at 1,024,000 bytes a second.
        self.assertGreaterEqual(elapsed, 1.1)
        self.assertLess(elapsed, 3.0)

    def test_small_bodies_are_paced(self) -> None:
        archive, base = self.get("/small")
        profile = {**OPEN, "download_kbps": 80}
        with pa.replay_proxy(archive, profile) as proxy:
            started = time.monotonic()
            ask(proxy.port, f"{base}/small")
            elapsed = time.monotonic() - started
        # 500 bytes at 10,240 bytes a second.
        self.assertGreaterEqual(elapsed, 0.048)

    def test_uploads_cross_the_uplink(self) -> None:
        payload = b"u" * 40_000
        archive, base = self.record(("POST", "/form", payload, ()))
        profile = {**OPEN, "upload_kbps": 800}
        with pa.replay_proxy(archive, profile) as proxy:
            started = time.monotonic()
            status, _, _, _ = ask(proxy.port, f"{base}/form", "POST", payload)
            elapsed = time.monotonic() - started
        self.assertEqual(status, 200)
        # 40,000 bytes at 102,400 bytes a second.
        self.assertGreaterEqual(elapsed, 0.39)

    def test_a_redirect_replays_and_checks_green(self) -> None:
        with Origin() as origin:
            archive = pa.record_page(f"{origin.url}/moved", self.dir, "self-made")
        self.assertEqual(archive.entries[0].status, 302)
        self.assertEqual(self.check()["problems"], [])

    def test_a_url_is_recorded_as_a_browser_requests_it(self) -> None:
        self.assertEqual(
            pa.normalized_url("HTTPS://Example.ORG:443/a?b=1#c"),
            "https://example.org/a?b=1",
        )
        self.assertEqual(pa.normalized_url("http://[::1]:8080"), "http://[::1]:8080/")
        with Origin() as origin:
            archive = pa.record_page(origin.url, self.dir, "self-made")
        self.assertEqual(archive.entries[0].url, f"{origin.url}/")

    def test_other_methods_are_recorded_and_compared(self) -> None:
        archive, _ = self.record(
            ("POST", "/a", b"one", ()),
            ("PUT", "/a", b"two", ()),
            ("OPTIONS", "/a", None, ()),
            ("HEAD", "/a", None, ()),
        )
        self.assertEqual(
            [(e.method, e.status) for e in archive.entries],
            [("POST", 200), ("PUT", 201), ("OPTIONS", 204), ("HEAD", 200)],
        )
        self.assertEqual(self.check()["problems"], [])

    def test_a_post_that_replays_other_bytes_turns_the_check_red(self) -> None:
        self.record(("GET", "/a", None, ()), ("POST", "/a", b"one", ()))
        real = pa.PageArchive.read_body

        def other_bytes(archive, entry):
            body = real(archive, entry)
            return b"different" if entry.method == "POST" else body

        with mock.patch.object(pa.PageArchive, "read_body", other_bytes):
            report = self.check()
        self.assertTrue(report["red"], report)

    def test_range_and_request_body_select_the_answer(self) -> None:
        archive, base = self.record(
            ("GET", "/range", None, (("Range", "bytes=0-9"),)),
            ("GET", "/range", None, (("Range", "bytes=10-19"),)),
            ("POST", "/q", b"first", ()),
            ("POST", "/q", b"second", ()),
        )
        with pa.replay_proxy(archive, OPEN) as proxy:
            for wanted in ("bytes=10-19", "bytes=0-9"):
                _, _, body, _ = ask(
                    proxy.port, f"{base}/range", headers=(("Range", wanted),)
                )
                self.assertEqual(body, b"R:" + wanted.encode())
            for sent in (b"second", b"first"):
                _, _, body, _ = ask(proxy.port, f"{base}/q", "POST", sent)
                self.assertEqual(body, b"posted:" + sent)
            for other in (
                ask(proxy.port, f"{base}/range", headers=(("Range", "bytes=5-6"),)),
                ask(proxy.port, f"{base}/range"),
                ask(proxy.port, f"{base}/q", "POST", b"third"),
            ):
                self.assertEqual(other[0], 504)
        self.assertEqual(self.check()["problems"], [])

    def test_replayed_headers_are_the_recorded_ones(self) -> None:
        archive, base = self.get("/a")
        seen = []
        with pa.replay_proxy(archive, OPEN) as proxy:
            for _ in range(2):
                seen.append(ask(proxy.port, f"{base}/a")[1])
                time.sleep(1.1)
        self.assertEqual(seen[0], seen[1])
        self.assertEqual(
            seen[0],
            [
                ("Server", "fixture"),
                ("Date", DATE),
                ("Content-Length", "2"),
                ("Connection", "close"),
            ],
        )

    def test_head_keeps_the_recorded_length(self) -> None:
        archive, base = self.record(("HEAD", "/a", None, ()))
        with pa.replay_proxy(archive, OPEN) as proxy:
            status, headers, body, _ = ask(proxy.port, f"{base}/a", "HEAD")
        self.assertEqual((status, body), (200, b""))
        self.assertEqual(dict(headers)["Content-Length"], "4321")

    def test_a_truncated_subresource_is_recorded_as_such(self) -> None:
        with Origin() as origin:
            archive = pa.record_page(f"{origin.url}/page", self.dir, "self-made")
        by_path = {e.url.rsplit("/", 1)[1]: e for e in archive.entries}
        self.assertEqual(sorted(by_path), ["cut.js", "ok", "page"])
        self.assertTrue(by_path["cut.js"].truncated)
        self.assertFalse(by_path["ok"].truncated)
        with pa.replay_proxy(archive, OPEN) as proxy:
            _, _, body, complete = ask(proxy.port, f"{origin.url}/cut.js")
        self.assertEqual((body, complete), (b"var cut = 1;", False))
        self.assertEqual(self.check()["problems"], [])

    def test_a_truncated_chunked_body_replays_truncated(self) -> None:
        archive, base = self.get("/cut-chunked")
        self.assertTrue(archive.entries[0].truncated)
        with pa.replay_proxy(archive, OPEN) as proxy:
            _, _, body, complete = ask(proxy.port, f"{base}/cut-chunked")
        self.assertEqual((body, complete), (b"half", False))


class HttpsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name) / "arch"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_an_https_page_is_recorded_and_replayed(self) -> None:
        with pa.LocalAuthority() as site:
            origin_ca = Path(self.tmp.name) / "origin-ca.pem"
            origin_ca.write_bytes(site.ca_path.read_bytes())
            with Origin(site.server_context("127.0.0.1")) as origin:
                archive = pa.record_page(
                    f"{origin.url}/page", self.dir, "self-made", origin_ca=origin_ca
                )
        self.assertEqual(
            sorted(e.url.startswith("https://") for e in archive.entries),
            [True, True, True],
        )
        self.assertEqual(pa.check_archive(self.dir, OPEN)["problems"], [])
        with pa.LocalAuthority() as ours:
            with pa.replay_proxy(archive, OPEN, ours) as proxy:
                status, _, body, _ = ask(
                    proxy.port, archive.entries[0].url, context=ours.client_context()
                )
                with self.assertRaises(ssl.SSLCertVerificationError):
                    ask(
                        proxy.port,
                        archive.entries[0].url,
                        context=ssl.create_default_context(),
                    )
        self.assertEqual(status, 200)
        self.assertIn(b"cut.js", body)

    def test_an_origin_that_does_not_verify_is_not_recorded(self) -> None:
        with pa.LocalAuthority() as site:
            with Origin(site.server_context("127.0.0.1")) as origin:
                with self.assertRaises(pa.ArchiveError):
                    pa.record_page(f"{origin.url}/page", self.dir, "self-made")

    @unittest.skipUnless(os.environ.get("AUX_CHROME_BIN"), "no AUX_CHROME_BIN")
    def test_a_browser_records_what_the_page_does(self) -> None:
        with pa.LocalAuthority() as site:
            origin_ca = Path(self.tmp.name) / "origin-ca.pem"
            origin_ca.write_bytes(site.ca_path.read_bytes())
            with Origin(site.server_context("127.0.0.1")) as origin:
                archive = pa.record_page(
                    f"{origin.url}/scripted",
                    self.dir,
                    "self-made",
                    origin_ca=origin_ca,
                    browser=Path(os.environ["AUX_CHROME_BIN"]),
                )
        ours = [
            (e.method, e.url.rsplit("/", 1)[1], e.status)
            for e in archive.entries
            if e.url.startswith(origin.url) and not e.url.endswith("favicon.ico")
        ]
        self.assertEqual(ours, [("GET", "scripted", 200), ("POST", "by-script", 200)])
        self.assertEqual(pa.check_archive(self.dir, OPEN)["problems"], [])

    def test_a_browser_trusts_the_authority_in_one_throwaway_profile(self) -> None:
        command = pa.browser_command(
            Path("/b/chrome"), "/tmp/profile", 8080, ["pinA", "pinB"], "https://h/"
        )
        self.assertIn("--user-data-dir=/tmp/profile", command)
        self.assertIn("--ignore-certificate-errors-spki-list=pinA,pinB", command)
        self.assertNotIn("--ignore-certificate-errors", command)
        self.assertEqual(command[-1], "https://h/")

    def test_the_authority_is_new_each_time_and_leaves_nothing(self) -> None:
        with pa.LocalAuthority() as first, pa.LocalAuthority() as second:
            self.assertNotEqual(
                first.ca_path.read_bytes(), second.ca_path.read_bytes()
            )
            kept = first.ca_path
        self.assertFalse(kept.exists())
        self.assertFalse(kept.parent.exists())

    def test_the_recorder_refuses_a_tunnel_it_cannot_name(self) -> None:
        archive = pa.PageArchive.create(self.dir, "self-made", "http://fixture/")
        with pa.recording_proxy(archive) as proxy:
            connection = http.client.HTTPConnection("127.0.0.1", proxy.port, timeout=10)
            connection.request("CONNECT", "bad,DNS:other:443")
            self.assertEqual(connection.getresponse().status, 400)
            connection.close()
            self.assertEqual(proxy.state.refused_connects, 1)


class HardeningTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name) / "arch"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def small_files(self, count: int) -> tuple[pa.PageArchive, list[str]]:
        archive = pa.PageArchive.create(self.dir, "self-made", "http://fixture/")
        urls = [f"http://fixture/{n}" for n in range(count)]
        for url in urls:
            archive.add_exchange(
                "GET", url, None, b"", pa.Response(200, "OK", [], b"x" * 1000)
            )
        archive.save()
        return archive, urls

    def test_many_requests_at_once_are_all_accepted(self) -> None:
        archive, urls = self.small_files(60)
        shaped = {"latency_ms": 150, "download_kbps": 1600, "upload_kbps": 768}
        with pa.replay_proxy(archive, shaped) as proxy:
            started = time.monotonic()
            with concurrent.futures.ThreadPoolExecutor(60) as pool:
                statuses = list(pool.map(lambda url: ask(proxy.port, url)[0], urls))
            elapsed = time.monotonic() - started
        self.assertEqual(statuses, [200] * 60)
        # A dropped connection is retried a second or more later.
        self.assertLess(elapsed, 1.0)

    def test_an_edited_and_resealed_manifest_turns_the_check_red(self) -> None:
        self.small_files(3)
        manifest_path = self.dir / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest.pop("manifestDigest")
        manifest["entries"] = manifest["entries"][:1]
        manifest["totals"] = {"entries": 1, "bytes": 1000}
        manifest["manifestDigest"] = pa.sha256_bytes(pa.canonical_json_bytes(manifest))
        manifest_path.write_bytes(pa.canonical_json_bytes(manifest))
        report = pa.check_archive(self.dir, OPEN)
        self.assertTrue(report["red"], report)

    def test_a_copy_of_the_summary_held_elsewhere_is_the_anchor(self) -> None:
        self.small_files(2)
        kept = Path(self.tmp.name) / "kept.json"
        kept.write_bytes((self.dir / "summary.json").read_bytes())
        self.assertEqual(pa.check_archive(self.dir, OPEN, kept)["problems"], [])
        self.small_files(1)
        self.assertTrue(pa.check_archive(self.dir, OPEN, kept)["red"])

    def test_an_archive_inside_the_repository_is_refused(self) -> None:
        inside = pa.REPO_ROOT / "tools" / "perf" / "archive" / "never-recorded"
        with self.assertRaises(pa.ArchiveError):
            pa.PageArchive.create(inside, "self-made", "http://fixture/")
        self.assertFalse(inside.exists())

    def test_a_killed_replay_leaves_no_private_key(self) -> None:
        script = (
            "import time, authority\n"
            "ca = authority.LocalAuthority(); ca.server_context('example.test')\n"
            "print(ca.ca_path.parent, flush=True); time.sleep(60)\n"
        )
        child = subprocess.Popen(
            [sys.executable, "-B", "-c", script],
            cwd=pa.HERE,
            stdout=subprocess.PIPE,
            text=True,
        )
        left = Path(child.stdout.readline().strip())
        child.send_signal(signal.SIGKILL)
        child.wait(timeout=10)
        child.stdout.close()
        self.addCleanup(shutil.rmtree, left, True)
        keys = [p.name for p in left.glob("*") if b"PRIVATE KEY" in p.read_bytes()]
        self.assertEqual(keys, [])

    def test_a_piped_replay_says_where_it_listens(self) -> None:
        self.small_files(1)
        child = subprocess.Popen(
            [sys.executable, "-B", str(pa.HERE / "page_archive.py"),
             "replay", "--archive", str(self.dir)],
            stdout=subprocess.PIPE,
            text=True,
        )
        try:
            ready, _, _ = select.select([child.stdout], [], [], 20)
            self.assertTrue(ready, "nothing within 20 seconds")
            self.assertIn("127.0.0.1", child.stdout.readline() + child.stdout.readline())
        finally:
            child.send_signal(signal.SIGTERM)
            child.wait(timeout=10)
            child.stdout.close()

    def test_a_check_is_timed_from_before_it_starts(self) -> None:
        self.small_files(1)
        events = []
        real_check, real_now = pa.check_archive, pa.receipt_v2.now_rfc3339_utc

        def check(*args, **kwargs):
            events.append("check")
            return real_check(*args, **kwargs)

        def now():
            events.append("now")
            return real_now()

        out = Path(self.tmp.name) / "check.json"
        with mock.patch.object(pa, "check_archive", check):
            with mock.patch.object(pa.receipt_v2, "now_rfc3339_utc", now):
                with mock.patch.object(pa.receipt_v2, "write_receipt_for_file"):
                    pa.main(["check", "--archive", str(self.dir), "--out", str(out)])
        self.assertEqual(events[0], "now", events)


if __name__ == "__main__":
    unittest.main()
