#!/usr/bin/env python3
"""Unit tests for the page archive recorder, replay proxy, and check gate.

Records a self-made page only (owner decision O6: archives stay private)."""

from __future__ import annotations

import http.server
import tempfile
import threading
import time
import unittest
import urllib.request
from pathlib import Path

import page_archive as pa

PAGE_HTML = (
    b"<!DOCTYPE html><html><head><title>self-made</title>"
    b'<script src="/app.js"></script></head>'
    b'<body><h1>archive fixture</h1><img src="/pixel.bin"></body></html>'
)
APP_JS = b"window.__fixture = 'self-made';\n"
PIXEL = bytes(range(256)) * 64


class _OriginHandler(http.server.BaseHTTPRequestHandler):
    routes = {
        "/page.html": ("text/html; charset=utf-8", PAGE_HTML),
        "/app.js": ("text/javascript", APP_JS),
        "/pixel.bin": ("application/octet-stream", PIXEL),
    }

    def log_message(self, fmt: str, *args: object) -> None:  # noqa: A002
        return

    def do_GET(self) -> None:  # noqa: N802
        found = self.routes.get(self.path)
        if found is None:
            self.send_error(404)
            return
        content_type, body = found
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class OriginServer:
    def __enter__(self) -> "OriginServer":
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _OriginHandler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        return self

    def __exit__(self, *exc: object) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=10)


class PageArchiveTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def record_fixture(self) -> pa.PageArchive:
        with OriginServer() as origin:
            return pa.record_page(
                f"{origin.url}/page.html", self.dir / "arch", "self-made-fixture"
            )

    def test_record_captures_page_and_subresources(self) -> None:
        archive = self.record_fixture()
        urls = [entry.url for entry in archive.entries]
        self.assertEqual(len(urls), 3)
        self.assertTrue(urls[0].endswith("/page.html"))
        self.assertTrue(any(url.endswith("/app.js") for url in urls))
        self.assertTrue(any(url.endswith("/pixel.bin") for url in urls))
        reloaded = pa.PageArchive.load(self.dir / "arch")
        self.assertEqual(reloaded.verify_bodies(), [])
        self.assertEqual(
            [entry.body_sha256 for entry in reloaded.entries],
            [entry.body_sha256 for entry in archive.entries],
        )

    def test_recording_twice_yields_identical_body_digests(self) -> None:
        with OriginServer() as origin:
            first = pa.record_page(
                f"{origin.url}/page.html", self.dir / "a", "self-made-fixture"
            )
            second = pa.record_page(
                f"{origin.url}/page.html", self.dir / "b", "self-made-fixture"
            )
        self.assertEqual(
            [entry.body_sha256 for entry in first.entries],
            [entry.body_sha256 for entry in second.entries],
        )

    def test_summary_is_names_digests_and_totals_only(self) -> None:
        archive = self.record_fixture()
        summary = archive.summary()
        self.assertEqual(summary["schema"], pa.SUMMARY_SCHEMA)
        self.assertNotIn("entries", summary)
        self.assertNotIn("startUrl", summary)
        self.assertEqual(summary["totals"]["entries"], 3)
        self.assertEqual(len(summary["bodyDigests"]), 3)

    def test_check_replays_twice_with_identical_bytes(self) -> None:
        self.record_fixture()
        profile = {"latency_ms": 0, "download_kbps": 0, "upload_kbps": 0}
        report = pa.check_archive(self.dir / "arch", profile)
        self.assertEqual(report["problems"], [])
        self.assertFalse(report["red"])
        self.assertEqual(report["entries"], 3)

    def test_throttle_shapes_latency(self) -> None:
        self.record_fixture()
        archive = pa.PageArchive.load(self.dir / "arch")
        profile = {"latency_ms": 120, "download_kbps": 0, "upload_kbps": 0}
        with pa.replay_proxy(archive, profile) as proxy:
            started = time.monotonic()
            status, body = pa.fetch_via_proxy(archive.entries[0].url, proxy.port)
            elapsed = time.monotonic() - started
        self.assertEqual(status, 200)
        self.assertEqual(pa.sha256_bytes(body), archive.entries[0].body_sha256)
        self.assertGreaterEqual(elapsed, 0.12)

    def test_replay_misses_unrecorded_requests(self) -> None:
        self.record_fixture()
        archive = pa.PageArchive.load(self.dir / "arch")
        profile = {"latency_ms": 0, "download_kbps": 0, "upload_kbps": 0}
        with pa.replay_proxy(archive, profile) as proxy:
            base = archive.entries[0].url.rsplit("/", 1)[0]
            status, _ = pa.fetch_via_proxy(f"{base}/never-recorded", proxy.port)
            misses = list(proxy.state.misses)
        self.assertEqual(status, 504)
        self.assertEqual(len(misses), 1)

    def test_negative_control_tampered_body_turns_the_check_red(self) -> None:
        self.record_fixture()
        pa.tamper_one_body(self.dir / "arch")
        profile = {"latency_ms": 0, "download_kbps": 0, "upload_kbps": 0}
        report = pa.check_archive(self.dir / "arch", profile)
        self.assertTrue(report["red"])
        self.assertTrue(
            any("digest mismatch" in problem for problem in report["problems"])
        )

    def test_manifest_tampering_is_rejected_on_load(self) -> None:
        self.record_fixture()
        manifest_path = self.dir / "arch" / "manifest.json"
        text = manifest_path.read_text(encoding="utf-8")
        manifest_path.write_text(
            text.replace("self-made-fixture", "self-made-forgery"), encoding="utf-8"
        )
        with self.assertRaises(pa.ArchiveError):
            pa.PageArchive.load(self.dir / "arch")

    def test_connect_is_refused_and_counted(self) -> None:
        archive = pa.PageArchive.create(self.dir / "c", "connect-test", "http://x/")
        with pa.recording_proxy(archive) as proxy:
            request = urllib.request.Request(
                f"http://127.0.0.1:{proxy.port}/", method="CONNECT"
            )
            request.set_proxy(f"127.0.0.1:{proxy.port}", "http")
            try:
                urllib.request.urlopen(request, timeout=10)
            except urllib.error.HTTPError as error:
                self.assertEqual(error.code, 501)
            refused = proxy.state.refused_connects
        self.assertEqual(refused, 1)

    def test_profiles_file_is_valid(self) -> None:
        profiles = pa.load_profiles()
        self.assertIn("cable", profiles)
        self.assertIn("3g-fast", profiles)
        for profile in profiles.values():
            self.assertGreaterEqual(profile["latency_ms"], 0)


if __name__ == "__main__":
    unittest.main()
