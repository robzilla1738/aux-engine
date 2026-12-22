#!/usr/bin/env python3
"""Tests for `wpt_serve_runner.py` and `wpt_harness.py --wptserve`."""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import wpt_harness  # noqa: E402
import wpt_serve_runner  # noqa: E402


def _corpora_wpt() -> Path | None:
    for base in (REPO_ROOT / ".corpora", Path(os.environ.get("AUX_CORPORA_DIR", ""))):
        if str(base) and (base / "wpt" / "tools" / "serve" / "serve.py").is_file():
            return base / "wpt"
    return None


class WptServeUnitTests(unittest.TestCase):
    def test_url_for_item_selects_scheme_and_port(self) -> None:
        self.assertEqual(
            wpt_serve_runner.url_for_item(
                "/fetch/api/basic/a.any.html",
                is_https=False,
                is_h2=False,
                http_port=8001,
                https_port=8444,
                h2_port=9001,
            ),
            "http://web-platform.test:8001/fetch/api/basic/a.any.html",
        )
        self.assertEqual(
            wpt_serve_runner.url_for_item(
                "cookies/a.https.html",
                is_https=True,
                is_h2=False,
                http_port=8001,
                https_port=8444,
                h2_port=9001,
            ),
            "https://web-platform.test:8444/cookies/a.https.html",
        )
        self.assertEqual(
            wpt_serve_runner.url_for_item(
                "/fetch/api/basic/status.h2.any.html",
                is_https=True,
                is_h2=True,
                http_port=8001,
                https_port=8444,
                h2_port=9001,
            ),
            "https://web-platform.test:9001/fetch/api/basic/status.h2.any.html",
        )

    def test_plan_item_wptserve_routes_https_sub_worker_and_variant_items(self) -> None:
        bins = {name: {"available": True} for name in wpt_harness.RUNNER_FILES}
        samples = [
            {
                "type": "testharness",
                "source": "fetch/api/basic/scheme-data.any.js",
                "url": "/fetch/api/basic/scheme-data.any.worker.html",
            },
            {
                "type": "testharness",
                "source": "fetch/api/basic/status.h2.any.js",
                "url": "/fetch/api/basic/status.h2.any.html",
                "https": True,
            },
            {
                "type": "testharness",
                "source": "cookies/secure/set-from-dom.https.sub.html",
                "url": "/cookies/secure/set-from-dom.https.sub.html",
                "https": True,
                "testdriver": True,
            },
            {
                "type": "testharness",
                "source": "cookies/path/match.html",
                "url": "/cookies/path/match.html?q=1",
            },
            {
                "type": "testharness",
                "source": "cookies/set-and-delete-document-cookie.window.js",
                "url": "/cookies/set-and-delete-document-cookie.window.html",
            },
        ]
        for item in samples:
            planned = wpt_harness.plan_item(
                item,
                binaries=bins,
                excluded_dirs=set(),
                wptserve_enabled=True,
            )
            self.assertEqual(planned["action"], "run", item)
            self.assertEqual(planned["runner"], "dom", item)


class WptServeIntegrationTests(unittest.TestCase):
    def test_live_session_serves_http_https_and_h2(self) -> None:
        wpt_root = _corpora_wpt()
        if wpt_root is None:
            self.skipTest("pinned WPT corpus not present")
        with wpt_serve_runner.WptServeSession(wpt_root) as session:
            probe = session.probe()
            self.assertTrue(probe["available"], probe)
            self.assertTrue(probe["http"]["ok"], probe)
            self.assertTrue(probe["https"]["ok"], probe)
            self.assertEqual(probe["h2"]["alpn"], "h2", probe)

    def test_plan_zero_unmeasured_on_fetch_basic_and_cookies_manifest(self) -> None:
        wpt_root = _corpora_wpt()
        if wpt_root is None:
            self.skipTest("pinned WPT corpus not present")
        manifest_path = wpt_root.parent / "tools" / "MANIFEST.json"
        if not manifest_path.is_file():
            self.skipTest("MANIFEST.json not present")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        bins = {name: {"available": True} for name in wpt_harness.RUNNER_FILES}
        checked = 0
        unmeasured = []
        def walk_manifest(node: dict, prefix: str) -> None:
            for key, value in node.items():
                rel = f"{prefix}/{key}" if prefix else key
                if isinstance(value, dict):
                    walk_manifest(value, rel)
                elif isinstance(value, list) and len(value) >= 2:
                    if not (rel.startswith("fetch/api/basic/") or rel.startswith("cookies/")):
                        continue
                    for entry in value[1:]:
                        if not isinstance(entry, list) or not entry:
                            continue
                        raw_url = entry[0] if isinstance(entry[0], str) else rel
                        url = raw_url if raw_url.startswith("/") else f"/{raw_url}"
                        extras = entry[1] if len(entry) > 1 and isinstance(entry[1], dict) else {}
                        item = {
                            "type": "testharness",
                            "source": rel,
                            "url": url,
                            **extras,
                        }
                        row = wpt_harness.plan_item(
                            item,
                            binaries=bins,
                            excluded_dirs=set(),
                            wptserve_enabled=True,
                        )
                        nonlocal checked
                        checked += 1
                        if row["action"] != "run":
                            unmeasured.append((rel, url, row["reason"]))

        walk_manifest(manifest.get("items", {}).get("testharness", {}), "")
        self.assertGreater(checked, 0)
        self.assertEqual(unmeasured, [])

    def test_probe_dependencies_marks_wptserve_transport_available_when_probed(self) -> None:
        wpt_root = _corpora_wpt()
        if wpt_root is None:
            self.skipTest("pinned WPT corpus not present")
        with tempfile.TemporaryDirectory() as tmp:
            deps, _ = wpt_harness.probe_dependencies(
                REPO_ROOT,
                wpt_root,
                Path(tmp),
                wptserve_probe={
                    "available": True,
                    "http": {"ok": True, "status": 200},
                    "https": {"ok": True, "status_line": "HTTP/1.1 200 OK"},
                    "h2": {"ok": True, "alpn": "h2"},
                },
            )
            by_id = {row["id"]: row for row in deps["receipts"]}
            self.assertTrue(by_id["wptserve:http"]["available"])
            self.assertTrue(by_id["wptserve:https"]["available"])
            self.assertTrue(by_id["wptserve:h2"]["available"])
            self.assertTrue(by_id["wptserve:aux-http-transport"]["available"])


if __name__ == "__main__":
    unittest.main()
