#!/usr/bin/env python3
"""Full-suite WPT conformance harness with an honest whole-corpus denominator.

Spec: Aux Engine SPEC §1 (WPT north-star pass floor and per-directory gates)
and §24 (conformance suites, wpt.fyi-style evidence).

The harness:
1. Discovers all WPT top-level directories and every manifest test item
   (including `.any.js` global variants and HTTPS/worker/module variants) with
   `wpt_inventory.py`, without editing `wpt-exclusions.toml`.
2. Runs the available Aux in-process runners for the test shapes they really
   support: `wpt_dom_runner` (testharness HTML, window `.any.js`, and `.window.js`),
   `wpt_idlharness_runner` (window `.idlharness.*.js`), `wpt_wasm_runner`
   (`wasm/jsapi` window `.any.js`), `wpt_reftest_runner` (reftests) and the
   `ae-shell-headless` crashtest adapter.
3. Classifies every other item as an explicit `unmeasured` result with a reason
   (missing dependency, unsupported variant, manual test) instead of silently
   dropping it or counting it as a pass. Unrun and unsupported items are never
   passes and remain part of the included denominator.
4. Probes browser/wptserve/testdriver/worker dependencies and records explicit
   receipts for what is present and what is missing on this host.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import gzip
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import wpt_inventory
import wpt_serve_runner
from crashtest_runner import CRASHTEST_TIMEOUT_MS, _signal_name, run_crashtest

REPO_ROOT = Path(__file__).resolve().parents[2]
_EVIDENCE_DIR = REPO_ROOT / "tools" / "evidence"
if str(_EVIDENCE_DIR) not in sys.path:
    sys.path.insert(0, str(_EVIDENCE_DIR))
import receipt as receipt_v2  # noqa: E402

SCHEMA = "aux-engine/conformance/wpt-full-suite/1"
RUNNER_FILES = {
    "dom": "wpt_dom_runner",
    "idlharness": "wpt_idlharness_runner",
    "wasm": "wpt_wasm_runner",
    "reftest": "wpt_reftest_runner",
    "crashtest": "ae-shell-headless",
    "test262": "test262_runner",
}
MARKUP_CANDIDATE_EXTENSIONS = {".html", ".htm", ".xht", ".xhtml", ".xml", ".svg"}
REFTEST_EXTENSIONS = {".html", ".xht", ".xhtml", ".xml"}
DOM_HTML_EXTENSIONS = {".html"}

# Static dependency/limitation receipts. Each maps to an explicit plan reason
# so an unavailable capability can never masquerade as a conformance pass.
STATIC_LIMITATIONS = {
    "worker-dedicated-runtime": "no in-process dedicated-worker test runner",
    "worker-shared-runtime": "no in-process shared-worker test runner",
    "worker-service-runtime": "no in-process service-worker test runner",
    "worker-module-runtime": "no module-worker test runner",
    "shadowrealm-runtime": "no ShadowRealm test runner",
    "module-script-runner": "in-process HTML runner skips type=module scripts",
    "jsshell-runner": "no jsshell Test262 runner",
    "extension-runner": "no WebExtension test runner",
    "https-server": "offline in-process runners do not serve HTTPS/wptserve",
    "wptserve-substitution": "offline runners do not implement .sub server substitution",
    "reftest-extension": "reftest runner supports .html/.xht/.xhtml/.xml only",
    "html-extension-runner": "DOM runner executes .html, not .htm/.xht/.xhtml/.svg",
    "reftest-viewport": "reftest runner is fixed at WPT's 800x600 viewport",
    "reftest-dpi": "reftest runner is fixed at 1x device pixel ratio",
    "reftest-testdriver": "reftest runner has no testdriver/browser session",
    "crashtest-testdriver": "crashtest adapter has no testdriver/browser session",
    "crashtest-extension": "crashtest adapter renders HTML documents only",
    "print-reftest-runner": "no print/PDF reftest runner",
    "webdriver-browser": "no wptrunner/browser WebDriver session for wdspec",
    "aamtest-runner": "no accessibility API mapping test runner",
    "conformance-checker": "no HTML conformance-checker runner",
    "visual-browser-runner": "no browser visual-test runner",
    "wpt-test262-browser-runner": "WPT vendored Test262 wrapper needs a browser/wptrunner product",
}


class HarnessError(Exception):
    """Fatal argument, corpus, or runner failure."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def display_path(path: Path, repo_root: Path) -> str:
    """Render a path for a deterministic receipt without leaking host roots."""
    try:
        relative = os.path.relpath(os.path.abspath(path), os.path.abspath(repo_root))
    except ValueError:
        return f"<external>/{Path(path).name}"
    if relative == ".." or relative.startswith("../") or os.path.isabs(relative):
        return f"<external>/{Path(path).name}"
    return relative.replace(os.sep, "/")


def _chrome_pin(repo_root: Path) -> str | None:
    pins = repo_root / "corpus-pins.toml"
    if not pins.is_file():
        return None
    match = re.search(
        r'^\[oracle\.chrome-for-testing\][^\[]*?^version\s*=\s*"([\d.]+)"',
        pins.read_text(encoding="utf-8"),
        re.MULTILINE | re.DOTALL,
    )
    return match.group(1) if match else None


def _corpora_root(repo_root: Path) -> Path:
    local = repo_root / ".corpora"
    if local.exists():
        return local
    env_dir = os.environ.get("AUX_CORPORA_DIR", "")
    if env_dir:
        return Path(env_dir)
    return local


def _chrome_binary(repo_root: Path, version: str) -> Path:
    base = _corpora_root(repo_root) / "oracles" / "chrome-for-testing" / version
    if sys.platform == "darwin":
        return base / "chrome-mac-arm64" / "Google Chrome for Testing.app" / "Contents" / "MacOS" / "Google Chrome for Testing"
    return base / "chrome-linux64" / "chrome"


def _chromedriver_binary(repo_root: Path, version: str) -> Path | None:
    base = _corpora_root(repo_root) / "oracles" / "chromedriver" / version
    candidates = [
        base / "chromedriver-mac-arm64" / "chromedriver",
        base / "chromedriver-linux64" / "chromedriver",
        base / "chromedriver-linux-arm64" / "chromedriver",
    ]
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    found = shutil.which("chromedriver")
    return Path(found) if found else None


def _run_probe(command: list[str], timeout: float = 20.0) -> dict[str, Any]:
    try:
        completed = subprocess.run(
            command,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return {"ok": False, "error": f"timeout after {timeout:g}s"}
    except OSError as error:
        return {"ok": False, "error": f"{type(error).__name__}: {error}"}
    if completed.returncode != 0:
        message = (completed.stderr or completed.stdout).strip().splitlines()
        tail = message[-1] if message else ""
        return {
            "ok": False,
            "exit": completed.returncode,
            "error": tail[:240],
        }
    return {"ok": True, "exit": 0, "stdout": completed.stdout.strip()}


def probe_wptserve(corpus_root: Path) -> dict[str, Any]:
    tools_dir = corpus_root / "tools"
    if not (tools_dir / "localpaths.py").is_file() or not (corpus_root / "tools" / "wptserve" / "wptserve" / "__init__.py").is_file():
        return {
            "available": False,
            "reason": "vendored tools/wptserve not present in this corpus",
        }
    script = r"""
import sys
from urllib.request import urlopen
tools, root = sys.argv[1], sys.argv[2]
sys.path.insert(0, tools)
import localpaths
from wptserve import server
httpd = server.WebTestHttpd(host="127.0.0.1", port=0, doc_root=root)
httpd.start()
try:
    with urlopen(f"http://127.0.0.1:{httpd.port}/common/blank.html", timeout=5) as response:
        body = response.read()
        print(f"status={response.status} bytes={len(body)}")
finally:
    httpd.stop()
"""
    probe = _run_probe([sys.executable, "-B", "-c", script, str(tools_dir), str(corpus_root)], timeout=30.0)
    if not probe["ok"]:
        error = probe.get("error", "unknown failure")
        return {
            "available": False,
            "reason": "wptserve import/start failed",
            "error": error.replace(str(corpus_root), "<corpus>").replace(str(tools_dir), "<tools>"),
        }
    line = probe.get("stdout", "").splitlines()[-1] if probe.get("stdout") else ""
    match = re.fullmatch(r"status=(\d+) bytes=(\d+)", line)
    if not match:
        return {"available": False, "reason": "wptserve probe produced unexpected output"}
    return {
        "available": True,
        "http_status": int(match.group(1)),
        "blank_html_bytes": int(match.group(2)),
        "serves_http": int(match.group(1)) == 200,
    }


def probe_wptrunner(corpus_root: Path) -> dict[str, Any]:
    tools_dir = corpus_root / "tools"
    if not (tools_dir / "localpaths.py").is_file():
        return {"importable": False, "reason": "tools/localpaths.py absent"}
    script = (
        "import sys; sys.path.insert(0, sys.argv[1]); import localpaths; "
        "import wptrunner; print('wptrunner-import-ok')"
    )
    probe = _run_probe([sys.executable, "-B", "-c", script, str(tools_dir)], timeout=15.0)
    if not probe["ok"]:
        return {
            "importable": False,
            "reason": probe.get("error", "wptrunner import failed").replace(str(corpus_root), "<corpus>"),
        }
    return {"importable": True, "reason": None}


def probe_browsers(repo_root: Path) -> dict[str, Any]:
    version = _chrome_pin(repo_root)
    chrome_path = _chrome_binary(repo_root, version) if version else None
    chrome: dict[str, Any] = {
        "installed": bool(chrome_path and chrome_path.is_file()),
        "pin_version": version,
        "automation_ready": False,
    }
    if chrome_path and chrome_path.is_file():
        version_probe = _run_probe([str(chrome_path), "--version"], timeout=10.0)
        chrome["binary_present"] = True
        chrome["version_output"] = (version_probe.get("stdout") or "").strip()[:120] if version_probe["ok"] else None
        chrome["matches_pin"] = bool(
            version_probe["ok"] and chrome["version_output"] and chrome["version_output"].endswith(version or "")
        )
        chrome["path"] = display_path(chrome_path, repo_root)
    else:
        chrome["binary_present"] = False
        chrome["matches_pin"] = False
    chrome_driver = _chromedriver_binary(repo_root, version) if version else (
        Path(found) if (found := shutil.which("chromedriver")) else None
    )
    chrome["driver_present"] = chrome_driver is not None
    if chrome_driver is not None:
        chrome["driver_path"] = display_path(chrome_driver, repo_root)
    chrome["missing"] = []
    if not chrome["installed"]:
        chrome["missing"].append("chrome-binary")
    if not chrome_driver:
        chrome["missing"].append("chromedriver")
    chrome["missing"].append("wptrunner-aux-product")
    chrome["reason"] = "no Chromium WebDriver session and no wptrunner product for Aux Engine"

    firefox_candidates = [
        shutil.which("firefox"),
        "/Applications/Firefox.app/Contents/MacOS/firefox",
    ]
    firefox_binary = next((Path(item) for item in firefox_candidates if item and Path(item).is_file()), None)
    geckodriver = shutil.which("geckodriver")
    firefox = {
        "installed": firefox_binary is not None,
        "binary_present": firefox_binary is not None,
        "driver_present": bool(geckodriver),
        "automation_ready": False,
    }
    if firefox_binary:
        version_probe = _run_probe([str(firefox_binary), "--version"], timeout=10.0)
        firefox["version_output"] = (version_probe.get("stdout") or "").strip()[:120] if version_probe["ok"] else None
    firefox["missing"] = []
    if not firefox_binary:
        firefox["missing"].append("firefox-binary")
    if not geckodriver:
        firefox["missing"].append("geckodriver")
    firefox["missing"].append("wptrunner-aux-product")
    firefox["reason"] = "no Gecko WebDriver session and no wptrunner product for Aux Engine"

    safari_path = Path("/Applications/Safari.app")
    safaridriver = shutil.which("safaridriver") or (
        "/usr/bin/safaridriver" if Path("/usr/bin/safaridriver").is_file() else None
    )
    safari = {
        "installed": safari_path.exists(),
        "app_present": safari_path.exists(),
        "driver_present": bool(safaridriver),
        "automation_ready": False,
        "missing": [],
        "reason": "wptrunner Safari session is not enabled/integrated for Aux Engine",
    }
    if not safari["installed"]:
        safari["missing"].append("safari-app")
    if not safaridriver:
        safari["missing"].append("safaridriver")
    safari["missing"].append("wptrunner-aux-product")

    return {"chrome": chrome, "firefox": firefox, "safari": safari}


def resolve_binaries(runner_dir: Path, repo_root: Path, headless_override: Path | None = None) -> dict[str, Any]:
    binaries: dict[str, Any] = {}
    for key, filename in RUNNER_FILES.items():
        if key == "crashtest" and headless_override is not None:
            path = Path(headless_override)
        else:
            path = runner_dir / filename
        available = path.is_file() and os.access(path, os.X_OK)
        record: dict[str, Any] = {
            "name": filename,
            "available": available,
            "path": display_path(path, repo_root),
        }
        if available:
            record["sha256"] = sha256_file(path)
            record["bytes"] = path.stat().st_size
        binaries[key] = record
    return binaries


def probe_dependencies(
    repo_root: Path,
    corpus_root: Path,
    runner_dir: Path,
    headless_override: Path | None = None,
    *,
    wptserve_probe: dict[str, Any] | None = None,
) -> tuple[dict[str, Any], dict[str, Path]]:
    binaries = resolve_binaries(runner_dir, repo_root, headless_override)
    paths = {
        key: (Path(headless_override) if key == "crashtest" and headless_override is not None else runner_dir / filename)
        for key, filename in RUNNER_FILES.items()
    }
    wptserve = wptserve_probe if wptserve_probe is not None else probe_wptserve(corpus_root)
    wptrunner = probe_wptrunner(corpus_root)
    browsers = probe_browsers(repo_root)
    receipts: list[dict[str, Any]] = []
    for key, record in sorted(binaries.items()):
        receipts.append(
            {
                "id": f"runner:{key}",
                "available": bool(record["available"]),
                "detail": record.get("name", key),
            }
        )
    receipts.append(
        {
            "id": "wptserve:http",
            "available": bool(wptserve.get("available")),
            "detail": wptserve.get("reason") or f"HTTP {wptserve.get('http_status') or wptserve.get('http', {}).get('status')}",
        }
    )
    if wptserve_probe is not None:
        https_info = wptserve.get("https", {})
        h2_info = wptserve.get("h2", {})
        receipts.append(
            {
                "id": "wptserve:https",
                "available": bool(https_info.get("ok")),
                "detail": str(https_info.get("status_line") or "HTTPS CA-verified probe"),
            }
        )
        receipts.append(
            {
                "id": "wptserve:h2",
                "available": bool(h2_info.get("ok")),
                "detail": f"ALPN {h2_info.get('alpn')}",
            }
        )
        receipts.append(
            {
                "id": "wptserve:aux-http-transport",
                "available": bool(wptserve.get("available")),
                "detail": "wpt_dom_runner --wptserve-* uses ae-net HTTP/1.1, TLS, HTTP/2, and CookieStore",
            }
        )
    else:
        receipts.append(
            {
                "id": "wptserve:aux-http-transport",
                "available": False,
                "detail": "Aux in-process runners load from disk; no HTTP/wptserve-backed runner exists",
            }
        )
    receipts.append(
        {
            "id": "wptrunner:import",
            "available": bool(wptrunner.get("importable")),
            "detail": wptrunner.get("reason") or "importable",
        }
    )
    for browser_name, record in browsers.items():
        receipts.append(
            {
                "id": f"browser:{browser_name}:installed",
                "available": bool(record.get("installed")),
                "detail": record.get("reason") or "installed",
            }
        )
        receipts.append(
            {
                "id": f"browser:{browser_name}:automation",
                "available": bool(record.get("automation_ready")),
                "detail": record.get("reason") or "ready",
            }
        )
    testdriver_subset = (
        [
            "click",
            "get_computed_label",
            "get_computed_role",
            "delete_all_cookies",
            "get_all_cookies",
            "get_named_cookie",
            "set_test_context",
        ]
        if wptserve_probe is not None and wptserve.get("available")
        else ["click", "get_computed_label", "get_computed_role"]
    )
    receipts.append(
        {
            "id": "testdriver:in-process-subset",
            "available": True,
            "detail": f"DOM prelude implements {', '.join(testdriver_subset)}",
        }
    )
    receipts.append(
        {
            "id": "testdriver:full-browser",
            "available": False,
            "detail": "needs a browser/wptrunner WebDriver session",
        }
    )
    for dependency, detail in sorted(STATIC_LIMITATIONS.items()):
        receipts.append({"id": dependency, "available": False, "detail": detail})
    receipts.sort(key=lambda row: row["id"])
    missing = sorted(row["id"] for row in receipts if not row["available"])
    dependencies = {
        "schema": "aux-engine/conformance/wpt-dependencies/1",
        "binaries": binaries,
        "wptserve": wptserve,
        "wptrunner": wptrunner,
        "browsers": browsers,
        "testdriver": {
            "in_process_subset": testdriver_subset,
            "full_browser": False,
        },
        "receipts": receipts,
        "missing_dependencies": missing,
    }
    return dependencies, paths


def _binary_reason(runner: str) -> str:
    return f"missing-dependency:runner:{runner}"


def _is_idlharness_source(filename: str) -> bool:
    return filename.endswith(".js") and (
        filename.startswith("idlharness") or ".idlharness." in filename
    )


def _static_reason(dependency: str) -> str:
    return f"missing-dependency:{dependency}"


def _variant_info(item: dict[str, Any]) -> dict[str, Any]:
    source = str(item["source"])
    url = urlsplit(str(item["url"]))
    path = url.path
    query = url.query
    fragment = url.fragment
    filename = source.rsplit("/", 1)[-1]
    ext = os.path.splitext(filename)[1].lower()
    source_url = "/" + source
    is_https = bool(item.get("https")) or ".https." in source or ".h2." in source
    has_variant = bool(query or fragment)
    kind = "unknown"
    if item["type"] == "testharness":
        if source.endswith(".any.js"):
            if bool(item.get("jsshell")) or path == source_url:
                kind = "jsshell"
            elif "-module" in path or "module" in filename:
                kind = "module"
            elif "shadowrealm" in path or "shadowrealm" in filename:
                kind = "shadowrealm"
            elif path.endswith(".any.worker.html"):
                kind = "dedicatedworker"
            elif path.endswith(".any.serviceworker.html"):
                kind = "serviceworker"
            elif path.endswith(".any.sharedworker.html"):
                kind = "sharedworker"
            elif path.endswith(".any.html"):
                kind = "window"
            else:
                kind = "unknown-any"
        elif source.endswith(".window.js"):
            kind = "window-js" if path.endswith(".window.html") else "unknown-window"
        elif source.endswith(".worker.js"):
            kind = "dedicatedworker" if path.endswith(".worker.html") else "unknown-worker"
        elif source.endswith(".extension.js"):
            kind = "extension" if path.endswith(".extension.html") else "unknown-extension"
        elif ext in MARKUP_CANDIDATE_EXTENSIONS:
            kind = "markup" if path == source_url else "variant-markup"
        else:
            kind = "unknown"
    return {
        "source": source,
        "path": path,
        "query": query,
        "fragment": fragment,
        "has_variant": has_variant,
        "is_https": is_https,
        "filename": filename,
        "ext": ext,
        "source_url": source_url,
        "path_matches_source": path == source_url,
        "kind": kind,
        "has_testdriver": bool(item.get("testdriver")),
        "jsshell": bool(item.get("jsshell")),
    }


def plan_item(
    item: dict[str, Any],
    *,
    binaries: dict[str, Any],
    excluded_dirs: set[str],
    wptserve_enabled: bool = False,
) -> dict[str, Any]:
    """Decide the honest execution path for one manifest test item."""
    source = str(item["source"])
    directory = source.split("/", 1)[0] if "/" in source else "."
    base = {
        "id": f"{item['type']}:{item['url']}",
        "type": item["type"],
        "url": item["url"],
        "source": source,
        "directory": directory,
        "action": "unrun",
        "runner": None,
        "reason": None,
    }
    if directory in excluded_dirs:
        base["action"] = "excluded"
        base["reason"] = "excluded:wpt-exclusions.toml"
        return base

    info = _variant_info(item)
    item_type = item["type"]

    def unrun(reason: str) -> dict[str, Any]:
        base["reason"] = reason
        return base

    def run(runner: str) -> dict[str, Any]:
        if not binaries.get(runner, {}).get("available"):
            return unrun(_binary_reason(runner))
        base["action"] = "run"
        base["runner"] = runner
        return base

    if item_type == "testharness":
        if wptserve_enabled:
            if info["kind"] == "jsshell":
                return unrun(_static_reason("jsshell-runner"))
            if info["kind"] == "extension":
                return unrun(_static_reason("extension-runner"))
            offline_compatible = (
                not info["has_variant"]
                and not info["is_https"]
                and ".sub." not in info["filename"]
            )
            if offline_compatible:
                if info["kind"] == "window-js" and _is_idlharness_source(info["filename"]):
                    return run("idlharness")
                if info["kind"] == "window" and source.endswith(".any.js"):
                    if _is_idlharness_source(info["filename"]):
                        return run("idlharness")
                    if source.startswith("wasm/jsapi/"):
                        return run("wasm")
            return run("dom")
        if info["kind"] == "jsshell":
            return unrun(_static_reason("jsshell-runner"))
        if info["kind"] == "module":
            return unrun(_static_reason("module-script-runner"))
        if info["kind"] == "shadowrealm":
            return unrun(_static_reason("shadowrealm-runtime"))
        if info["kind"] in ("dedicatedworker", "worker"):
            return unrun(_static_reason("worker-dedicated-runtime"))
        if info["kind"] == "serviceworker":
            return unrun(_static_reason("worker-service-runtime"))
        if info["kind"] == "sharedworker":
            return unrun(_static_reason("worker-shared-runtime"))
        if info["kind"] == "extension":
            return unrun(_static_reason("extension-runner"))
        if info["kind"] == "window-js":
            if _is_idlharness_source(info["filename"]):
                return run("idlharness")
            # The DOM runner executes `.window.js` files as window-scope
            # testharness scripts, the only scope a window test has.
            return run("dom")
        if info["kind"] not in ("window", "markup"):
            return unrun("unsupported-variant")
        if info["has_variant"]:
            return unrun("unsupported-variant:query-or-fragment")
        if info["is_https"]:
            return unrun(_static_reason("https-server"))
        if ".sub." in info["filename"]:
            return unrun(_static_reason("wptserve-substitution"))
        if info["kind"] == "window":
            if source.endswith(".any.js"):
                if _is_idlharness_source(info["filename"]):
                    return run("idlharness")
                if source.startswith("wasm/jsapi/"):
                    return run("wasm")
                return run("dom")
            if info["ext"] == ".html":
                return run("dom")
            return unrun(_static_reason("html-extension-runner"))
        # markup testharness item
        if info["path_matches_source"] and info["ext"] == ".html":
            return run("dom")
        return unrun(_static_reason("html-extension-runner"))

    if item_type == "reftest":
        if not info["path_matches_source"] or info["has_variant"]:
            return unrun("unsupported-variant:query-or-fragment")
        if info["ext"] not in REFTEST_EXTENSIONS:
            return unrun("missing-dependency:reftest-extension")
        if ".sub." in info["filename"]:
            return unrun(_static_reason("wptserve-substitution"))
        if info["is_https"]:
            return unrun(_static_reason("https-server"))
        viewport = item.get("viewport_size")
        if viewport is not None and str(viewport).replace(" ", "") != "800x600":
            return unrun(_static_reason("reftest-viewport"))
        if item.get("dpi") is not None:
            return unrun(_static_reason("reftest-dpi"))
        if info["has_testdriver"]:
            return unrun(_static_reason("reftest-testdriver"))
        return run("reftest")

    if item_type == "crashtest":
        if not info["path_matches_source"] or info["has_variant"]:
            return unrun("unsupported-variant:query-or-fragment")
        if info["ext"] not in (".html", ".htm"):
            return unrun(_static_reason("crashtest-extension"))
        if ".sub." in info["filename"]:
            return unrun(_static_reason("wptserve-substitution"))
        if info["is_https"]:
            return unrun(_static_reason("https-server"))
        if info["has_testdriver"]:
            return unrun(_static_reason("crashtest-testdriver"))
        return run("crashtest")

    if item_type == "manual":
        return unrun("manual-test")
    if item_type == "print-reftest":
        return unrun(_static_reason("print-reftest-runner"))
    if item_type == "wdspec":
        return unrun(_static_reason("webdriver-browser"))
    if item_type == "aamtest":
        return unrun(_static_reason("aamtest-runner"))
    if item_type == "conformancechecker":
        return unrun(_static_reason("conformance-checker"))
    if item_type == "visual":
        return unrun(_static_reason("visual-browser-runner"))
    if item_type == "test262":
        return unrun(_static_reason("wpt-test262-browser-runner"))
    return unrun(f"unsupported-test-type:{item_type}")


def _subtest_verdict(counts: dict[str, Any], *, skipped_externals: list[Any] | None = None, notes: list[Any] | None = None) -> tuple[str, str | None, dict[str, Any]]:
    passed = int(counts.get("PASS", 0) or 0)
    failed = int(counts.get("FAIL", 0) or 0)
    errored = int(counts.get("ERROR", 0) or 0)
    unsupported = int(counts.get("UNSUPPORTED", 0) or 0)
    total = passed + failed + errored + unsupported
    skipped_count = len(skipped_externals or [])
    note_list = [str(note) for note in (notes or [])]
    module_note = any("module" in note.lower() for note in note_list)
    detail = {
        "subtests": total,
        "pass": passed,
        "fail": failed,
        "error": errored,
        "unsupported": unsupported,
        "skipped_externals": skipped_count,
        "notes": len(note_list),
    }
    if total == 0:
        return "fail", "runner-no-subtests", detail
    if failed or errored:
        return "fail", "subtest-failure", detail
    if unsupported:
        return "fail", "subtest-unsupported", detail
    if module_note:
        return "fail", "module-script-skipped", detail
    if skipped_count:
        return "fail", "external-include-skipped", detail
    return "pass", None, detail


def _parse_dom_like_report(report_path: Path, expected: list[tuple[str, str]]) -> dict[str, dict[str, Any]]:
    """Map expected source paths to verdicts from a DOM/WASM/IDL report.

    expected is [(source_relative_path, row_path_label)]. A missing report row
    is an explicit error for that item, never a silent pass.
    """
    results: dict[str, dict[str, Any]] = {}
    try:
        document = json.loads(report_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        for source, _ in expected:
            results[source] = {
                "status": "error",
                "reason": f"runner-report-unreadable:{type(error).__name__}",
                "detail": {},
            }
        return results
    files = document.get("files")
    rows = files if isinstance(files, list) else []
    by_path: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for row in rows:
        if isinstance(row, dict):
            by_path[str(row.get("path", ""))].append(row)
    for source, label in expected:
        candidates = by_path.get(label, [])
        if not candidates and label != os.path.basename(source):
            candidates = by_path.get(os.path.basename(source), [])
        if not candidates:
            results[source] = {"status": "error", "reason": "runner-missing-file-row", "detail": {}}
            continue
        row = candidates[0]
        subtest_list = row.get("subtests", [])
        if isinstance(row.get("counts"), dict):
            counts = row["counts"]
        else:
            counts = Counter()
            for subtest in subtest_list:
                if isinstance(subtest, dict):
                    counts[str(subtest.get("status", ""))] += 1
            counts = dict(counts)
        subtest_statuses = _normalize_subtest_map(subtest_list) if isinstance(subtest_list, list) else {}
        status, reason, detail = _subtest_verdict(
            counts,
            skipped_externals=row.get("skipped_external") if isinstance(row.get("skipped_external"), list) else [],
            notes=row.get("notes") if isinstance(row.get("notes"), list) else [],
        )
        if subtest_statuses:
            detail["subtest_statuses"] = dict(sorted(subtest_statuses.items()))
        results[source] = {"status": status, "reason": reason, "detail": detail}
    return results


def _run_process(
    command: list[str],
    *,
    cwd: Path,
    timeout_ms: int,
) -> subprocess.CompletedProcess[str]:
    timeout_s = max(timeout_ms, 1) / 1000.0
    kwargs: dict[str, Any] = {
        "cwd": str(cwd),
        "stdout": subprocess.PIPE,
        "stderr": subprocess.PIPE,
        "text": True,
    }
    if os.name == "posix":
        kwargs["start_new_session"] = True
    with subprocess.Popen(command, **kwargs) as proc:
        try:
            stdout, stderr = proc.communicate(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            if os.name == "posix":
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            else:
                proc.kill()
            proc.communicate()
            raise
        return subprocess.CompletedProcess(command, proc.returncode, stdout, stderr)


def _timeout_outcome(runner: str, timeout_ms: int) -> dict[str, Any]:
    return {
        "status": "fail",
        "reason": f"timeout-{timeout_ms}ms",
        "detail": {"runner": runner, "timed_out": True, "timeout_ms": timeout_ms},
    }


def _exit_failure_outcome(runner: str, returncode: int) -> dict[str, Any]:
    if returncode < 0:
        sig_name = _signal_name(returncode)
        return {
            "status": "fail",
            "reason": f"crash-signal:{sig_name}",
            "detail": {"runner": runner, "exit_code": returncode, "signal": sig_name},
        }
    return {
        "status": "error",
        "reason": f"runner-exit:{returncode}",
        "detail": {"runner": runner, "exit_code": returncode},
    }


def _is_ref_filename(name: str) -> bool:
    stem = os.path.splitext(name)[0]
    return stem.endswith("-ref") or stem.endswith("-notref")


def _stage_reftest_dir(source_path: Path, parent_dir: Path, stage_dir: Path) -> Path:
    """Return `parent_dir` when `basename` matches no colliding sibling test.

    `wpt_reftest_runner --filter` performs substring matching, so when another
    test in the same tree contains `basename`, stage a symlink view omitting
    colliding non-reference files so one bad neighbor cannot crash this item.
    """
    basename = source_path.name
    has_collision = False
    for dirpath, _dirnames, filenames in os.walk(parent_dir):
        cur = Path(dirpath)
        for name in filenames:
            candidate = cur / name
            if candidate == source_path or _is_ref_filename(name):
                continue
            if basename in name:
                has_collision = True
                break
        if has_collision:
            break
    if not has_collision:
        return parent_dir

    if stage_dir.exists():
        shutil.rmtree(stage_dir)
    stage_dir.mkdir(parents=True)
    source_text = source_path.read_text(encoding="utf-8", errors="replace")
    for dirpath, _dirnames, filenames in os.walk(parent_dir):
        rel = Path(dirpath).relative_to(parent_dir)
        dest_dir = stage_dir / rel
        dest_dir.mkdir(parents=True, exist_ok=True)
        for name in filenames:
            src_file = Path(dirpath) / name
            keep = (
                src_file == source_path
                or _is_ref_filename(name)
                or basename not in name
                or name in source_text
            )
            if not keep:
                continue
            dst_file = dest_dir / name
            if not dst_file.exists():
                try:
                    os.symlink(src_file, dst_file)
                except OSError:
                    shutil.copy2(src_file, dst_file)
    return stage_dir


def _load_checkpoint(
    checkpoint_path: Path,
    *,
    items_digest: str,
    timeout_ms: int,
    runner_hashes: dict[str, str],
) -> dict[str, dict[str, dict[str, Any]]]:
    completed: dict[str, dict[str, dict[str, Any]]] = {}
    if not checkpoint_path.is_file():
        return completed
    torn = 0
    try:
        raw_lines = checkpoint_path.read_text(encoding="utf-8").splitlines()
    except OSError:
        return completed
    for line in raw_lines:
        stripped = line.strip()
        if not stripped:
            continue
        try:
            record = json.loads(stripped)
        except json.JSONDecodeError:
            torn += 1
            continue
        if not isinstance(record, dict):
            torn += 1
            continue
        key = record.get("key")
        runner = record.get("runner")
        results = record.get("results")
        if (
            not isinstance(key, str)
            or not isinstance(runner, str)
            or not isinstance(results, dict)
        ):
            continue
        if record.get("items_digest") != items_digest:
            continue
        if record.get("timeout_ms") != timeout_ms:
            continue
        if record.get("runner_sha256") != runner_hashes.get(runner):
            continue
        completed[key] = results
    if torn:
        print(f"wpt-harness: ignored {torn} torn checkpoint line(s)", file=sys.stderr)
    return completed


def _invoke_dom_like(
    binary: Path,
    runner: str,
    source: Path,
    corpus_root: Path,
    report_path: Path,
    repo_root: Path,
    *,
    timeout_ms: int = CRASHTEST_TIMEOUT_MS,
    wptserve_url: str | None = None,
    wptserve_args: list[str] | None = None,
) -> subprocess.CompletedProcess[str]:
    if wptserve_url is not None and wptserve_args is not None:
        command = [
            str(binary),
            "--wptserve-url",
            wptserve_url,
            *wptserve_args,
            "--corpus-root",
            str(corpus_root),
            "--out",
            str(report_path),
        ]
    elif runner == "wasm":
        command = [
            str(binary),
            "--tests",
            str(source),
            "--root",
            str(corpus_root),
            "--out",
            str(report_path),
        ]
    else:
        command = [
            str(binary),
            "--tests",
            str(source),
            "--corpus-root",
            str(corpus_root),
            "--out",
            str(report_path),
        ]
    return _run_process(command, cwd=repo_root, timeout_ms=timeout_ms)


def _safe_slug(text: str) -> str:
    return re.sub(r"[^A-Za-z0-9._-]+", "_", text)[:60].strip("_") or "x"


def execute_planned(
    plan_rows: list[dict[str, Any]],
    *,
    corpus_root: Path,
    repo_root: Path,
    runners: dict[str, Path],
    work_dir: Path,
    jobs: int,
    selection_mode: bool,
    timeout_ms: int = CRASHTEST_TIMEOUT_MS,
    shard_index: int = 0,
    shard_count: int = 1,
    resume: bool = False,
    items_digest: str = "",
    runner_hashes: dict[str, str] | None = None,
    wptserve_session: wpt_serve_runner.WptServeSession | None = None,
    wptserve_https_by_url: dict[str, bool] | None = None,
) -> dict[str, dict[str, Any]]:
    """Execute planned `run` rows with per-file isolation, timeouts, sharding, and resume."""
    del selection_mode
    run_rows = [row for row in plan_rows if row["action"] == "run"]
    results: dict[str, dict[str, Any]] = {}
    sources_by_runner: dict[str, dict[str, list[str]]] = defaultdict(lambda: defaultdict(list))
    url_source_map: dict[str, str] = {}
    for row in run_rows:
        target = row["url"] if (wptserve_session is not None and row["runner"] == "dom") else row["source"]
        sources_by_runner[row["runner"]][target].append(row["id"])
        if wptserve_session is not None and row["runner"] == "dom":
            url_source_map[target] = row["source"]

    work_dir.mkdir(parents=True, exist_ok=True)
    effective_hashes = runner_hashes or {
        key: sha256_file(path) for key, path in runners.items() if path.is_file()
    }

    def run_dom_like(runner: str, source: str) -> dict[str, dict[str, Any]]:
        use_wptserve = wptserve_session is not None and runner == "dom"
        report_path = work_dir / f"{runner}-{hashlib.sha256(source.encode()).hexdigest()[:16]}.json"
        binary = runners[runner]
        stage_dir: Path | None = None
        source_path = corpus_root / source
        invocation_source = source_path
        item_ids = sources_by_runner[runner][source]
        wptserve_url: str | None = None
        wptserve_args: list[str] | None = None
        expected_label = os.path.basename(source)
        try:
            if use_wptserve:
                assert wptserve_session is not None
                orig_source = url_source_map.get(source, source)
                is_h2 = ".h2." in orig_source or ".h2." in source
                is_https = (
                    is_h2
                    or (wptserve_https_by_url or {}).get(source, False)
                    or ".https." in orig_source
                    or ".https." in source
                )
                wptserve_url = wpt_serve_runner.url_for_item(
                    source,
                    is_https=is_https,
                    is_h2=is_h2,
                    http_port=wptserve_session.http_port,
                    https_port=wptserve_session.https_port,
                    h2_port=wptserve_session.h2_port,
                )
                wptserve_args = wptserve_session.runner_args()
                parsed_item = urlsplit(source)
                expected_label = parsed_item.path + (f"?{parsed_item.query}" if parsed_item.query else "")
            elif runner == "wasm":
                stage_dir = work_dir / f"wasm-stage-{hashlib.sha256(source.encode()).hexdigest()[:16]}"
                if stage_dir.exists():
                    shutil.rmtree(stage_dir)
                stage_dir.mkdir(parents=True)
                staged = stage_dir / os.path.basename(source)
                try:
                    os.link(source_path, staged)
                except OSError:
                    shutil.copy2(source_path, staged)
                invocation_source = stage_dir
            completed = _invoke_dom_like(
                binary,
                runner,
                invocation_source,
                corpus_root,
                report_path,
                repo_root,
                timeout_ms=timeout_ms,
                wptserve_url=wptserve_url,
                wptserve_args=wptserve_args,
            )
        except subprocess.TimeoutExpired:
            outcome = _timeout_outcome(runner, timeout_ms)
            return {item_id: dict(outcome) for item_id in item_ids}
        except OSError as error:
            return {
                item_id: {"status": "error", "reason": f"runner-spawn-failed:{type(error).__name__}", "detail": {}}
                for item_id in item_ids
            }
        finally:
            if stage_dir is not None and stage_dir.exists():
                shutil.rmtree(stage_dir, ignore_errors=True)
        if completed.returncode != 0:
            outcome = _exit_failure_outcome(runner, completed.returncode)
            return {item_id: dict(outcome) for item_id in item_ids}
        mapped = _parse_dom_like_report(report_path, [(source, expected_label)])
        item_outcome = mapped[source]
        return {item_id: dict(item_outcome) for item_id in item_ids}

    def run_crashtest_item(source: str) -> dict[str, dict[str, Any]]:
        outcome = run_crashtest(runners["crashtest"], corpus_root / source, timeout_ms=timeout_ms)
        return {item_id: dict(outcome) for item_id in sources_by_runner["crashtest"][source]}

    def run_reftest_single(source: str) -> dict[str, dict[str, Any]]:
        source_path = corpus_root / source
        parent_dir = source_path.parent
        basename = source_path.name
        digest = hashlib.sha256(source.encode()).hexdigest()[:16]
        report_path = work_dir / f"reftest-{digest}.json"
        stage_dir = work_dir / f"reftest-stage-{digest}"
        item_ids = sources_by_runner["reftest"][source]
        target_dir = _stage_reftest_dir(source_path, parent_dir, stage_dir)
        command = [
            str(runners["reftest"]),
            "--tests",
            str(target_dir),
            "--corpus-root",
            str(corpus_root),
            "--artifact-paths",
            "none",
            "--filter",
            basename,
            "--out",
            str(report_path),
        ]
        try:
            completed = _run_process(command, cwd=repo_root, timeout_ms=timeout_ms)
        except subprocess.TimeoutExpired:
            outcome = _timeout_outcome("reftest", timeout_ms)
            return {item_id: dict(outcome) for item_id in item_ids}
        except OSError as error:
            error_row = {
                "status": "error",
                "reason": f"runner-spawn-failed:{type(error).__name__}",
                "detail": {"runner": "reftest"},
            }
            return {item_id: dict(error_row) for item_id in item_ids}
        finally:
            if target_dir == stage_dir and stage_dir.exists():
                shutil.rmtree(stage_dir, ignore_errors=True)
        if completed.returncode != 0:
            outcome = _exit_failure_outcome("reftest", completed.returncode)
            return {item_id: dict(outcome) for item_id in item_ids}
        try:
            document = json.loads(report_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            error_row = {"status": "error", "reason": f"runner-report-unreadable:{type(error).__name__}", "detail": {}}
            return {item_id: dict(error_row) for item_id in item_ids}
        rows = document.get("tests", [])
        by_name = {str(row.get("name")): row for row in rows if isinstance(row, dict)}
        row = by_name.get(basename)
        if row is None:
            mapped = {"status": "error", "reason": "runner-missing-test-row", "detail": {"label": basename}}
        else:
            runner_status = str(row.get("status", ""))
            if runner_status == "pass":
                mapped = {
                    "status": "pass",
                    "reason": None,
                    "detail": {
                        "runner_status": "pass",
                        "differing_pixels": row.get("differing_pixels"),
                        "max_channel_delta": row.get("max_channel_delta"),
                    },
                }
            elif runner_status == "fail":
                mapped = {
                    "status": "fail",
                    "reason": "pixel-mismatch",
                    "detail": {
                        "runner_status": "fail",
                        "differing_pixels": row.get("differing_pixels"),
                        "max_channel_delta": row.get("max_channel_delta"),
                    },
                }
            elif runner_status == "skip":
                mapped = {
                    "status": "fail",
                    "reason": f"runner-skip:{str(row.get('reason', 'unsupported'))[:100]}",
                    "detail": {"runner_status": "skip"},
                }
            else:
                mapped = {
                    "status": "error",
                    "reason": f"runner-status:{runner_status}",
                    "detail": {"runner_status": runner_status},
                }
        return {item_id: dict(mapped) for item_id in item_ids}

    work_units: list[tuple[str, str]] = []
    for runner in ("dom", "idlharness", "wasm", "reftest", "crashtest"):
        for source in sorted(sources_by_runner.get(runner, {})):
            work_units.append((runner, source))

    assigned_units: list[tuple[str, str]] = []
    for idx, (runner, source) in enumerate(work_units):
        owner = idx % shard_count
        if shard_count > 1 and owner != shard_index:
            skipped = {
                "status": "unmeasured",
                "reason": "other-shard",
                "detail": {"shard_owner": owner, "shard_count": shard_count},
            }
            for item_id in sources_by_runner[runner][source]:
                results[item_id] = dict(skipped)
            continue
        assigned_units.append((runner, source))

    checkpoint_path = work_dir / "checkpoint.jsonl"
    cached_units = (
        _load_checkpoint(
            checkpoint_path,
            items_digest=items_digest,
            timeout_ms=timeout_ms,
            runner_hashes=effective_hashes,
        )
        if resume
        else {}
    )
    pending_units: list[tuple[str, str]] = []
    for runner, source in assigned_units:
        unit_key = f"{runner}:{source}"
        if unit_key in cached_units:
            for item_id in sources_by_runner[runner][source]:
                if item_id in cached_units[unit_key]:
                    results[item_id] = dict(cached_units[unit_key][item_id])
            if all(item_id in results for item_id in sources_by_runner[runner][source]):
                continue
        pending_units.append((runner, source))

    lock = threading.Lock()
    checkpoint_stream = checkpoint_path.open("a", encoding="utf-8") if resume else None

    def run_unit(unit: tuple[str, str]) -> dict[str, dict[str, Any]]:
        runner, source = unit
        if runner in ("dom", "idlharness", "wasm"):
            partial = run_dom_like(runner, source)
        elif runner == "reftest":
            partial = run_reftest_single(source)
        else:
            partial = run_crashtest_item(source)
        if checkpoint_stream is not None:
            record = {
                "key": f"{runner}:{source}",
                "runner": runner,
                "items_digest": items_digest,
                "runner_sha256": effective_hashes.get(runner),
                "timeout_ms": timeout_ms,
                "results": partial,
            }
            line = json.dumps(record, sort_keys=True) + "\n"
            with lock:
                checkpoint_stream.write(line)
                checkpoint_stream.flush()
        return partial

    try:
        if jobs <= 1:
            for unit in pending_units:
                results.update(run_unit(unit))
        else:
            with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
                for partial in pool.map(run_unit, pending_units):
                    results.update(partial)
    finally:
        if checkpoint_stream is not None:
            checkpoint_stream.close()
    return results


def _selection_matches(source: str, url: str, selectors: dict[str, list[str]]) -> bool:
    for selector in selectors.get("source_prefixes", []):
        if source == selector or source.startswith(selector):
            return True
    for selector in selectors.get("url_prefixes", []):
        if url == selector or url.startswith(selector):
            return True
    return False


def _load_json_maybe_gzip(path: Path) -> Any:
    opener = gzip.open if path.suffix == ".gz" else open
    try:
        with opener(path, "rt", encoding="utf-8") as stream:
            return json.load(stream)
    except (OSError, json.JSONDecodeError) as error:
        raise HarnessError(f"cannot read JSON {path}: {error}") from error


def _normalize_subtest_map(entries: list[Any]) -> dict[str, str]:
    subtests: dict[str, str] = {}
    seen: Counter[str] = Counter()
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        raw_name = str(entry.get("name", ""))
        seen[raw_name] += 1
        key = raw_name if seen[raw_name] == 1 else f"{raw_name}#{seen[raw_name]}"
        subtests[key] = str(entry.get("status", "")).upper()
    return subtests


def _index_reference_report(document: Any) -> dict[str, dict[str, Any]]:
    if not isinstance(document, dict) or not isinstance(document.get("results"), list):
        raise HarnessError("reference wptreport must be a JSON object with a 'results' list")
    indexed: dict[str, dict[str, Any]] = {}
    for row in document["results"]:
        if not isinstance(row, dict) or "test" not in row:
            raise HarnessError("reference wptreport entry missing 'test'")
        subsuite = str(row.get("subsuite", "") or "")
        if subsuite:
            continue
        test_url = str(row["test"])
        if test_url in indexed:
            raise HarnessError(f"duplicate test entry {test_url!r} in reference wptreport")
        subtests_raw = row.get("subtests")
        subtests = _normalize_subtest_map(subtests_raw) if isinstance(subtests_raw, list) else {}
        indexed[test_url] = {
            "status": str(row.get("status", "")).upper(),
            "subtests": subtests,
        }
    return indexed


def _index_actual_results(document: Any) -> dict[str, dict[str, Any]]:
    rows: list[Any]
    if isinstance(document, dict) and isinstance(document.get("run"), dict) and isinstance(document["run"].get("results"), list):
        rows = document["run"]["results"]
    elif isinstance(document, dict) and isinstance(document.get("results"), list):
        rows = document["results"]
    elif isinstance(document, list):
        rows = document
    else:
        raise HarnessError("actual results must be wptreport, wpt-item-results/1, or wpt-full-suite/1")

    indexed: dict[str, dict[str, Any]] = {}
    for row in rows:
        if not isinstance(row, dict):
            continue
        if "test" in row:
            if row.get("subsuite"):
                continue
            url = str(row["test"])
            subtests_raw = row.get("subtests")
            subtests = _normalize_subtest_map(subtests_raw) if isinstance(subtests_raw, list) else {}
            indexed[url] = {
                "status": str(row.get("status", "")).upper(),
                "subtests": subtests,
            }
            continue
        if "url" not in row:
            continue
        url = str(row["url"])
        detail = row.get("detail") if isinstance(row.get("detail"), dict) else {}
        raw_map = detail.get("subtest_statuses")
        subtests = {str(k): str(v).upper() for k, v in raw_map.items()} if isinstance(raw_map, dict) else {}
        indexed[url] = {
            "status": str(row.get("status", "")).upper(),
            "subtests": subtests,
        }
    return indexed


def compare_against_reference(
    reference_path: Path,
    actual_document: Any,
    *,
    repo_root: Path,
    selectors: dict[str, list[str]] | None = None,
) -> dict[str, Any]:
    """Compare per-test and per-subtest results against a reference wptreport.

    Any test or subtest that passes in the reference and does not pass (or is
    missing) in the actual results is recorded as a regression.
    """
    reference = _index_reference_report(_load_json_maybe_gzip(reference_path))
    actual = _index_actual_results(actual_document)
    active_selectors = selectors or {"source_prefixes": [], "url_prefixes": []}
    selection_active = bool(active_selectors.get("source_prefixes") or active_selectors.get("url_prefixes"))

    tests_compared = 0
    tests_matched = 0
    subtests_compared = 0
    subtests_matched = 0
    regressions: list[dict[str, Any]] = []

    for test_url in sorted(reference):
        source = test_url.lstrip("/")
        if selection_active and not _selection_matches(source, test_url, active_selectors):
            continue
        ref_row = reference[test_url]
        ref_status = ref_row["status"]
        ref_subtests = ref_row["subtests"]
        actual_row = actual.get(test_url)
        tests_compared += 1

        if ref_subtests:
            test_regressed = False
            actual_subtests = actual_row["subtests"] if actual_row is not None else {}
            for subtest_name in sorted(ref_subtests):
                ref_sub_status = ref_subtests[subtest_name]
                if ref_sub_status != "PASS":
                    continue
                subtests_compared += 1
                actual_sub_status = actual_subtests.get(subtest_name, "MISSING")
                if actual_sub_status == "PASS":
                    subtests_matched += 1
                else:
                    test_regressed = True
                    regressions.append(
                        {
                            "test": test_url,
                            "subtest": subtest_name,
                            "reference": ref_sub_status,
                            "actual": actual_sub_status,
                        }
                    )
            actual_status = actual_row["status"] if actual_row is not None else "MISSING"
            if not test_regressed and actual_status in ("PASS", "OK"):
                tests_matched += 1
            elif not test_regressed and ref_status in ("PASS", "OK"):
                regressions.append(
                    {
                        "test": test_url,
                        "subtest": None,
                        "reference": ref_status,
                        "actual": actual_status,
                    }
                )
        else:
            if ref_status not in ("PASS", "OK"):
                continue
            actual_status = actual_row["status"] if actual_row is not None else "MISSING"
            if actual_status in ("PASS", "OK"):
                tests_matched += 1
            else:
                regressions.append(
                    {
                        "test": test_url,
                        "subtest": None,
                        "reference": ref_status,
                        "actual": actual_status,
                    }
                )

    if selection_active and tests_compared == 0:
        raise HarnessError("selection matched 0 tests in reference wptreport")
    regressions.sort(key=lambda row: (row["test"], row["subtest"] or ""))
    return {
        "schema": "aux-engine/conformance/wpt-reference-comparison/1",
        "reference_path": display_path(reference_path, repo_root),
        "reference_sha256": sha256_file(reference_path),
        "tests_compared": tests_compared,
        "tests_matched": tests_matched,
        "subtests_compared": subtests_compared,
        "subtests_matched": subtests_matched,
        "regressions": len(regressions),
        "regression_details": regressions,
    }


def _aggregate_run(
    rows: list[dict[str, Any]],
    *,
    by_directory_inventory: dict[str, dict[str, int]],
    excluded_dirs: set[str],
    excluded_items: int,
    binaries: dict[str, Any],
    include_item_fn: Any,
) -> dict[str, Any]:
    all_counts: Counter[str] = Counter()
    included_counts: Counter[str] = Counter()
    by_directory: dict[str, dict[str, Any]] = {}
    by_type: dict[str, Counter[str]] = defaultdict(Counter)
    unmeasured_reasons: Counter[str] = Counter()
    unmeasured_by_dependency: Counter[str] = Counter()
    item_rows_for_digest: list[str] = []
    item_results: list[dict[str, Any]] = []
    directory_totals: dict[str, dict[str, Any]] = {}
    for directory in sorted(by_directory_inventory):
        directory_totals[directory] = {
            "excluded": directory in excluded_dirs,
            "total": sum(by_directory_inventory.get(directory, {}).values()),
            "types": dict(sorted(by_directory_inventory.get(directory, {}).items())),
            "statuses": Counter(),
            "unmeasured_reasons": Counter(),
        }
    executed_runner_counts: Counter[str] = Counter()
    for row in rows:
        status = str(row["status"])
        reason = row.get("reason")
        all_counts[status] += 1
        if status != "excluded":
            included_counts[status] += 1
        by_type[row["type"]][status] += 1
        directory = row["directory"]
        directory_totals.setdefault(
            directory,
            {
                "excluded": False,
                "total": 0,
                "types": {},
                "statuses": Counter(),
                "unmeasured_reasons": Counter(),
            },
        )
        directory_totals[directory]["statuses"][status] += 1
        if status == "unmeasured" and reason:
            unmeasured_reasons[str(reason)] += 1
            directory_totals[directory]["unmeasured_reasons"][str(reason)] += 1
            if str(reason).startswith("missing-dependency:"):
                dependency_id = str(reason).split("missing-dependency:", 1)[1]
                unmeasured_by_dependency[dependency_id] += 1
        if status != "unmeasured" and row.get("runner"):
            executed_runner_counts[str(row["runner"])] += 1
        item_rows_for_digest.append(f"{row['id']}\t{status}\t{reason or ''}")
        if include_item_fn(row):
            item_results.append(
                {
                    "id": row["id"],
                    "type": row["type"],
                    "url": row["url"],
                    "source": row["source"],
                    "directory": directory,
                    "status": status,
                    "reason": reason,
                    "runner": row.get("runner"),
                    "detail": row.get("detail", {}),
                }
            )
    for directory, record in directory_totals.items():
        record["statuses"] = dict(sorted(record["statuses"].items()))
        record["unmeasured_reasons"] = dict(sorted(record["unmeasured_reasons"].items()))
        by_directory[directory] = record

    results_digest = hashlib.sha256("\n".join(sorted(item_rows_for_digest)).encode("utf-8")).hexdigest()
    included_total = (
        included_counts["pass"]
        + included_counts["fail"]
        + included_counts["error"]
        + included_counts["unmeasured"]
    )
    whole_total = sum(all_counts.values())
    run_block: dict[str, Any] = {
        "runner_binaries": binaries,
        "execution_mode": "in-process-aux-runners+headless-crashtest-adapter",
        "status_counts": {
            "whole_corpus": dict(sorted(all_counts.items())),
            "included": dict(sorted(included_counts.items())),
        },
        "denominator": {
            "whole_corpus_items": whole_total,
            "excluded_items": excluded_items,
            "included_items": included_total,
        },
        "pass_rate": {
            "passed": included_counts["pass"],
            "denominator": included_total,
            "permille": (included_counts["pass"] * 1000 // included_total) if included_total else 0,
        },
        "by_type": {key: dict(sorted(counts.items())) for key, counts in sorted(by_type.items())},
        "by_directory": by_directory,
        "unmeasured_reasons": dict(sorted(unmeasured_reasons.items())),
        "unmeasured_by_dependency": dict(sorted(unmeasured_by_dependency.items())),
        "executed_runner_counts": dict(sorted(executed_runner_counts.items())),
        "results_digest": results_digest,
        "results_included": bool(item_results),
    }
    if item_results:
        run_block["results"] = sorted(item_results, key=lambda row: row["id"])
    return run_block


def merge_shard_receipts(shard_paths: list[Path], *, out_path: Path) -> dict[str, Any]:
    """Merge complete disjoint shard receipts into one full-corpus receipt."""
    if not shard_paths:
        raise HarnessError("--merge-shards requires at least one shard file")
    docs = [_load_json_maybe_gzip(path) for path in shard_paths]
    first = docs[0]
    if not isinstance(first, dict) or first.get("schema") != SCHEMA:
        raise HarnessError(f"shard {shard_paths[0]} is not {SCHEMA}")
    first_selection = first.get("selection")
    if not isinstance(first_selection, dict) or first_selection.get("mode") != "shard":
        raise HarnessError(f"shard {shard_paths[0]} has selection.mode != 'shard'")
    shard_count = int(first_selection.get("shard_count", 0))
    if shard_count < 1:
        raise HarnessError("invalid shard_count in shard receipt")
    first_corpus = first.get("corpus")
    if not isinstance(first_corpus, dict):
        raise HarnessError("shard receipt missing corpus block")
    items_digest = first_corpus.get("items_digest")
    revision = first_corpus.get("revision")
    exclusions_sha = first_corpus.get("exclusion_manifest_sha256")
    binaries = first.get("dependencies", {}).get("binaries", {})
    seen_indices: set[int] = set()
    merged_by_id: dict[str, dict[str, Any]] = {}

    for path, doc in zip(shard_paths, docs, strict=True):
        if not isinstance(doc, dict) or doc.get("schema") != SCHEMA:
            raise HarnessError(f"shard {path} is not {SCHEMA}")
        sel = doc.get("selection")
        if not isinstance(sel, dict) or sel.get("mode") != "shard":
            raise HarnessError(f"shard {path} has selection.mode != 'shard'")
        if int(sel.get("shard_count", 0)) != shard_count:
            raise HarnessError(f"shard {path} shard_count mismatch")
        idx = int(sel.get("shard_index", -1))
        if idx < 0 or idx >= shard_count or idx in seen_indices:
            raise HarnessError(f"invalid or duplicate shard_index {idx} in {path}")
        seen_indices.add(idx)
        corpus = doc.get("corpus", {})
        if (
            corpus.get("items_digest") != items_digest
            or corpus.get("revision") != revision
            or corpus.get("exclusion_manifest_sha256") != exclusions_sha
        ):
            raise HarnessError(f"shard {path} corpus metadata mismatch")
        if doc.get("dependencies", {}).get("binaries", {}) != binaries:
            raise HarnessError(f"shard {path} runner binaries mismatch")
        rows = doc.get("run", {}).get("results")
        if not isinstance(rows, list):
            raise HarnessError(f"shard {path} missing run.results (run with --include-results)")
        for row in rows:
            item_id = str(row["id"])
            reason = row.get("reason")
            is_other = row.get("status") == "unmeasured" and reason == "other-shard"
            prev = merged_by_id.get(item_id)
            if prev is None:
                merged_by_id[item_id] = dict(row)
                continue
            prev_other = prev.get("status") == "unmeasured" and prev.get("reason") == "other-shard"
            if is_other:
                continue
            if prev_other:
                merged_by_id[item_id] = dict(row)
                continue
            if prev != row:
                raise HarnessError(f"conflicting results for item {item_id} across shards")

    expected = set(range(shard_count))
    if seen_indices != expected:
        missing = sorted(expected - seen_indices)
        raise HarnessError(f"missing shard(s): {missing}")
    merged_rows = sorted(merged_by_id.values(), key=lambda row: row["id"])
    for row in merged_rows:
        if row.get("status") == "unmeasured" and row.get("reason") in ("other-shard", "not-selected"):
            raise HarnessError(f"merged shard receipt still has {row['reason']} item {row['id']}")

    denominator_summary = first_corpus.get("denominator", {})
    excluded_dirs = set(denominator_summary.get("exclusions", {}).get("excluded_directories", []))
    by_directory_inv = {
        directory: dict(record.get("types", {}))
        for directory, record in first.get("run", {}).get("by_directory", {}).items()
    }
    run_block = _aggregate_run(
        merged_rows,
        by_directory_inventory=by_directory_inv,
        excluded_dirs=excluded_dirs,
        excluded_items=int(first.get("run", {}).get("denominator", {}).get("excluded_items", 0)),
        binaries=binaries,
        include_item_fn=lambda _row: True,
    )
    receipt: dict[str, Any] = {
        "schema": SCHEMA,
        "generator": "tools/conformance/wpt_harness.py",
        "corpus": first_corpus,
        "selection": {
            "mode": "full",
            "is_full_corpus": True,
            "selectors": {"source_prefixes": [], "url_prefixes": []},
            "selected_items": len(merged_rows),
        },
        "dependencies": first["dependencies"],
        "run": run_block,
    }
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return receipt


def run_harness(
    *,
    repo_root: Path,
    corpus_root: Path,
    exclusions_path: Path,
    out_path: Path,
    runner_dir: Path,
    work_dir: Path,
    headless_override: Path | None = None,
    classifier: str = "auto",
    jobs: int = 1,
    select_source_prefixes: list[str] | None = None,
    select_url_prefixes: list[str] | None = None,
    include_results: bool = False,
    results_out: Path | None = None,
    inventory_jobs: int | None = None,
    timeout_ms: int = CRASHTEST_TIMEOUT_MS,
    shard_index: int = 0,
    shard_count: int = 1,
    resume: bool = False,
    wptserve_session: wpt_serve_runner.WptServeSession | None = None,
) -> dict[str, Any]:
    if timeout_ms < 1:
        raise HarnessError("--timeout-ms must be >= 1")
    if shard_count < 1 or not (0 <= shard_index < shard_count):
        raise HarnessError("--shard-count must be >= 1 and 0 <= --shard-index < --shard-count")
    inventory = wpt_inventory.classify_corpus(corpus_root, classifier=classifier, jobs=inventory_jobs)
    inventory["corpus_revision"] = wpt_inventory._corpus_revision(corpus_root)
    exclusions_data = wpt_inventory.load_exclusions(corpus_root, exclusions_path, inventory)
    denominator_summary = wpt_inventory.summarize_inventory(inventory, exclusions_data)
    denominator_summary["corpus_root"] = display_path(corpus_root, repo_root)
    denominator_summary["exclusion_notes"] = exclusions_data["exclusion_manifest"]["entries"]
    denominator_summary["missing_exclusion_directories"] = exclusions_data["missing_exclusion_directories"]

    wptserve_probe = wptserve_session.probe() if wptserve_session is not None else None
    if wptserve_probe is not None and not wptserve_probe.get("available"):
        raise HarnessError(f"wptserve live probe failed: {wptserve_probe}")
    dependencies, runner_paths = probe_dependencies(
        repo_root,
        corpus_root,
        runner_dir,
        headless_override,
        wptserve_probe=wptserve_probe,
    )
    excluded_dirs = set(exclusions_data["excluded_directories"])
    items = inventory["items"]
    wptserve_enabled = wptserve_session is not None
    wptserve_https_by_url = {
        str(item["url"]): bool(item.get("https"))
        for item in items
        if wptserve_enabled and item.get("https")
    }
    plan_rows = [
        plan_item(
            item,
            binaries=dependencies["binaries"],
            excluded_dirs=excluded_dirs,
            wptserve_enabled=wptserve_enabled,
        )
        for item in items
    ]

    selectors = {
        "source_prefixes": sorted(select_source_prefixes or []),
        "url_prefixes": sorted(select_url_prefixes or []),
    }
    selection_active = bool(selectors["source_prefixes"] or selectors["url_prefixes"])
    if shard_count > 1 and selection_active:
        raise HarnessError("cannot combine --shard-count > 1 with --select-source/--select-url")

    # Mark unselected items explicitly; they stay in the whole denominator.
    selected_ids: set[str] = set()
    for item, row in zip(items, plan_rows, strict=True):
        if selection_active:
            if _selection_matches(row["source"], row["url"], selectors):
                selected_ids.add(row["id"])
            elif row["action"] != "excluded":
                row["action"] = "unselected"
                row["runner"] = None
                row["reason"] = "not-selected"
        else:
            selected_ids.add(row["id"])

    runner_hashes = {
        key: str(record["sha256"])
        for key, record in dependencies["binaries"].items()
        if record.get("available") and record.get("sha256")
    }
    execution_results = execute_planned(
        [row for row in plan_rows if row["action"] == "run"],
        corpus_root=corpus_root,
        repo_root=repo_root,
        runners=runner_paths,
        work_dir=work_dir,
        jobs=jobs,
        selection_mode=selection_active,
        timeout_ms=timeout_ms,
        shard_index=shard_index,
        shard_count=shard_count,
        resume=resume,
        items_digest=str(inventory["items_digest"]),
        runner_hashes=runner_hashes,
        wptserve_session=wptserve_session,
        wptserve_https_by_url=wptserve_https_by_url,
    )

    combined_rows: list[dict[str, Any]] = []
    for item, row in zip(items, plan_rows, strict=True):
        if row["action"] == "excluded":
            outcome = {"status": "excluded", "reason": row["reason"], "detail": {}}
        elif row["action"] == "unselected":
            outcome = {"status": "unmeasured", "reason": "not-selected", "detail": {}}
        elif row["action"] == "unrun":
            outcome = {"status": "unmeasured", "reason": row["reason"], "detail": {}}
        else:
            outcome = execution_results.get(row["id"]) or {
                "status": "error",
                "reason": "runner-result-missing",
                "detail": {},
            }
        combined_rows.append(
            {
                "id": row["id"],
                "type": item["type"],
                "url": item["url"],
                "source": row["source"],
                "directory": row["directory"],
                "action": row["action"],
                "runner": row.get("runner"),
                "status": outcome["status"],
                "reason": outcome.get("reason"),
                "detail": outcome.get("detail", {}),
            }
        )

    keep_results = include_results or results_out is not None or shard_count > 1
    run_block = _aggregate_run(
        combined_rows,
        by_directory_inventory=inventory["by_directory"],
        excluded_dirs=excluded_dirs,
        excluded_items=exclusions_data["excluded_items"],
        binaries=dependencies["binaries"],
        include_item_fn=lambda row: keep_results or (selection_active and row["action"] != "unselected"),
    )
    if shard_count > 1:
        selection_block: dict[str, Any] = {
            "mode": "shard",
            "is_full_corpus": False,
            "selectors": selectors,
            "selected_items": sum(
                1
                for row in combined_rows
                if not (row["status"] == "unmeasured" and row["reason"] == "other-shard")
            ),
            "shard_index": shard_index,
            "shard_count": shard_count,
        }
    else:
        selection_block = {
            "mode": "filtered" if selection_active else "full",
            "is_full_corpus": not selection_active,
            "selectors": selectors,
            "selected_items": len(selected_ids),
        }

    receipt: dict[str, Any] = {
        "schema": SCHEMA,
        "generator": "tools/conformance/wpt_harness.py",
        "corpus": {
            "root": display_path(corpus_root, repo_root),
            "revision": inventory.get("corpus_revision"),
            "classifier": inventory["classifier"],
            "items_digest": inventory["items_digest"],
            "exclusion_manifest_sha256": exclusions_data["exclusion_manifest"]["sha256"],
            "denominator": denominator_summary,
        },
        "selection": selection_block,
        "dependencies": dependencies,
        "run": run_block,
    }

    if results_out is not None:
        results_out.parent.mkdir(parents=True, exist_ok=True)
        rows_out = run_block.get("results", [])
        results_out.write_text(
            json.dumps({"schema": "aux-engine/conformance/wpt-item-results/1", "results": rows_out}, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return receipt


def _receipt_counts(receipt: dict[str, Any]) -> dict[str, int]:
    run_block = receipt["run"]
    rows = run_block.get("results")
    if isinstance(rows, list):
        passed = failed = error = timeout = crash = unrun = manual = 0
        for row in rows:
            status = row.get("status")
            reason = str(row.get("reason") or "")
            if status == "excluded":
                continue
            if status == "pass":
                passed += 1
            elif status == "fail":
                if reason.startswith("timeout-"):
                    timeout += 1
                elif reason.startswith("crash-signal:"):
                    crash += 1
                else:
                    failed += 1
            elif status == "error":
                error += 1
            elif status == "unmeasured":
                if reason == "manual-test":
                    manual += 1
                else:
                    unrun += 1
        return receipt_v2.make_counts(
            passed=passed,
            failed=failed,
            error=error,
            timeout=timeout,
            crash=crash,
            unrun=unrun,
            manual=manual,
        )
    included = run_block["status_counts"]["included"]
    manual = int(run_block["unmeasured_reasons"].get("manual-test", 0))
    unrun = max(0, int(included.get("unmeasured", 0)) - manual)
    return receipt_v2.make_counts(
        passed=int(included.get("pass", 0)),
        failed=int(included.get("fail", 0)),
        error=int(included.get("error", 0)),
        unrun=unrun,
        manual=manual,
    )


def _emit_receipt_sidecar(
    out_path: Path,
    receipt: dict[str, Any],
    *,
    repo_root: Path,
    binary_path: Path,
    argv: list[str],
    started_at: str,
    ended_at: str,
    timeout_ms: int | None,
    git_state: dict[str, object],
) -> Path:
    selection = receipt["selection"]
    mode = str(selection.get("mode", "full"))
    selectors = selection.get("selectors", {})
    expr_parts: list[str] = []
    if mode == "shard":
        expr_parts.append(f"shard:{selection.get('shard_index')}/{selection.get('shard_count')}")
    for prefix in selectors.get("source_prefixes", []):
        expr_parts.append(f"source:{prefix}")
    for prefix in selectors.get("url_prefixes", []):
        expr_parts.append(f"url:{prefix}")
    return receipt_v2.write_receipt_for_file(
        out_path,
        gate="conformance/wpt-full-suite",
        repo_root=repo_root,
        binary_path=binary_path,
        argv=argv,
        started_at=started_at,
        ended_at=ended_at,
        corpus=receipt_v2.make_corpus(
            "wpt",
            revision=receipt["corpus"].get("revision"),
            digest=receipt["corpus"].get("items_digest"),
        ),
        selection=receipt_v2.make_selection(
            "full" if selection.get("is_full_corpus") else "subset",
            ",".join(expr_parts) or None,
            int(receipt["run"]["denominator"]["included_items"]),
        ),
        counts=_receipt_counts(receipt),
        process_model="subprocess-per-file",
        timeout_ms=timeout_ms,
        git_state=git_state,
    )


def main(argv: list[str] | None = None) -> int:
    raw_argv = [sys.argv[0], *(sys.argv[1:] if argv is None else argv)]
    started_at = receipt_v2.now_rfc3339_utc()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", default=str(REPO_ROOT))
    parser.add_argument("--corpus-root", default=".corpora/wpt")
    parser.add_argument("--exclusions", default="wpt-exclusions.toml")
    parser.add_argument("--out", required=True)
    parser.add_argument("--runner-dir", default="")
    parser.add_argument("--headless-bin", default="")
    parser.add_argument("--work-dir", default="target/conformance/wpt-work")
    parser.add_argument("--classifier", choices=("auto", "wpt-manifest", "builtin"), default="auto")
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument("--inventory-jobs", type=int, default=0)
    parser.add_argument("--timeout-ms", type=int, default=CRASHTEST_TIMEOUT_MS)
    parser.add_argument("--shard-index", type=int, default=0)
    parser.add_argument("--shard-count", type=int, default=1)
    parser.add_argument("--merge-shards", nargs="+", default=None)
    parser.add_argument("--resume", action="store_true")
    parser.add_argument("--select-source", action="append", default=[])
    parser.add_argument("--select-url", action="append", default=[])
    parser.add_argument("--include-results", action="store_true")
    parser.add_argument("--results-out", default="")
    parser.add_argument("--reference", default="")
    parser.add_argument("--compare-results", default="")
    parser.add_argument("--probe-only", action="store_true")
    parser.add_argument("--wptserve", action="store_true")
    args = parser.parse_args(argv)
    repo_root = Path(args.repo_root).resolve()
    corpus_root = Path(args.corpus_root)
    if not corpus_root.is_absolute():
        corpus_root = (repo_root / corpus_root).resolve() if not (Path.cwd() / corpus_root).exists() else (Path.cwd() / corpus_root).resolve()
    exclusions_path = Path(args.exclusions)
    if not exclusions_path.is_absolute():
        exclusions_path = (Path.cwd() / exclusions_path).resolve() if (Path.cwd() / exclusions_path).exists() else (repo_root / exclusions_path).resolve()
    out_path = Path(args.out)
    if not out_path.is_absolute():
        out_path = Path.cwd() / out_path
    runner_dir = Path(args.runner_dir) if args.runner_dir else repo_root / "target" / "debug"
    if not runner_dir.is_absolute():
        runner_dir = Path.cwd() / runner_dir
    headless = Path(args.headless_bin) if args.headless_bin else None
    if headless is not None and not headless.is_absolute():
        headless = Path.cwd() / headless
    work_dir = Path(args.work_dir)
    if not work_dir.is_absolute():
        work_dir = Path.cwd() / work_dir
    reference_path = Path(args.reference) if args.reference else None
    if reference_path is not None and not reference_path.is_absolute():
        reference_path = (Path.cwd() / reference_path).resolve()
    compare_results_path = Path(args.compare_results) if args.compare_results else None
    if compare_results_path is not None and not compare_results_path.is_absolute():
        compare_results_path = (Path.cwd() / compare_results_path).resolve()
    try:
        if compare_results_path is not None and reference_path is None:
            raise HarnessError("--compare-results requires --reference")
        if args.merge_shards is not None:
            git_state = receipt_v2.probe_git(repo_root)
            shard_paths = [
                Path(raw) if Path(raw).is_absolute() else (Path.cwd() / raw).resolve()
                for raw in args.merge_shards
            ]
            receipt = merge_shard_receipts(shard_paths, out_path=out_path)
            _emit_receipt_sidecar(
                out_path,
                receipt,
                repo_root=repo_root,
                binary_path=Path(__file__).resolve(),
                argv=raw_argv,
                started_at=started_at,
                ended_at=receipt_v2.now_rfc3339_utc(),
                timeout_ms=None,
                git_state=git_state,
            )
            included = receipt["run"]["status_counts"]["included"]
            print(
                "wpt-harness merge: "
                f"denominator {receipt['run']['denominator']['included_items']} included items "
                f"(whole corpus {receipt['run']['denominator']['whole_corpus_items']}), "
                f"pass={included.get('pass', 0)} fail={included.get('fail', 0)} "
                f"error={included.get('error', 0)} unmeasured={included.get('unmeasured', 0)} "
                f"-> {out_path}",
                file=sys.stderr,
            )
            return 0
        if args.probe_only:
            if args.wptserve:
                with wpt_serve_runner.WptServeSession(corpus_root) as srv:
                    deps, _ = probe_dependencies(
                        repo_root,
                        corpus_root,
                        runner_dir,
                        headless,
                        wptserve_probe=srv.probe(),
                    )
            else:
                deps, _ = probe_dependencies(repo_root, corpus_root, runner_dir, headless)
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(json.dumps(deps, indent=2, sort_keys=True) + "\n", encoding="utf-8")
            print(
                f"wpt-harness probe: {len(deps['missing_dependencies'])} missing dependencies -> {out_path}",
                file=sys.stderr,
            )
            return 0
        if compare_results_path is not None and reference_path is not None:
            selectors = {
                "source_prefixes": sorted(args.select_source),
                "url_prefixes": sorted(args.select_url),
            }
            actual_doc = _load_json_maybe_gzip(compare_results_path)
            comparison = compare_against_reference(
                reference_path,
                actual_doc,
                repo_root=repo_root,
                selectors=selectors,
            )
            receipt = {
                "schema": SCHEMA,
                "generator": "tools/conformance/wpt_harness.py",
                "mode": "compare-results",
                "actual_path": display_path(compare_results_path, repo_root),
                "reference_comparison": comparison,
            }
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
            print(
                f"wpt-harness compare: subtests {comparison['subtests_matched']}/{comparison['subtests_compared']}, "
                f"tests {comparison['tests_matched']}/{comparison['tests_compared']}, "
                f"regressions={comparison['regressions']} -> {out_path}",
                file=sys.stderr,
            )
            return 1 if comparison["regressions"] > 0 else 0
        git_state = receipt_v2.probe_git(repo_root)
        run_kwargs: dict[str, Any] = {
            "repo_root": repo_root,
            "corpus_root": corpus_root,
            "exclusions_path": exclusions_path,
            "out_path": out_path,
            "runner_dir": runner_dir,
            "work_dir": work_dir,
            "headless_override": headless,
            "classifier": args.classifier,
            "jobs": max(1, args.jobs),
            "select_source_prefixes": args.select_source,
            "select_url_prefixes": args.select_url,
            "include_results": args.include_results or reference_path is not None,
            "results_out": Path(args.results_out) if args.results_out else None,
            "inventory_jobs": args.inventory_jobs or None,
            "timeout_ms": args.timeout_ms,
            "shard_index": args.shard_index,
            "shard_count": args.shard_count,
            "resume": args.resume,
        }
        if args.wptserve:
            with wpt_serve_runner.WptServeSession(corpus_root) as srv:
                receipt = run_harness(**run_kwargs, wptserve_session=srv)
        else:
            receipt = run_harness(**run_kwargs)
        if reference_path is not None:
            comparison = compare_against_reference(
                reference_path,
                receipt,
                repo_root=repo_root,
                selectors=receipt["selection"]["selectors"],
            )
            receipt["reference_comparison"] = comparison
            out_path.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        receipt_bin = next(
            (
                candidate
                for candidate in (
                    runner_dir / "wpt_dom_runner",
                    runner_dir / "wpt_reftest_runner",
                    headless if headless is not None else runner_dir / "ae-shell-headless",
                    runner_dir / "wpt_idlharness_runner",
                    runner_dir / "wpt_wasm_runner",
                )
                if candidate.is_file() and os.access(candidate, os.X_OK)
            ),
            Path(__file__).resolve(),
        )
        _emit_receipt_sidecar(
            out_path,
            receipt,
            repo_root=repo_root,
            binary_path=receipt_bin,
            argv=raw_argv,
            started_at=started_at,
            ended_at=receipt_v2.now_rfc3339_utc(),
            timeout_ms=args.timeout_ms,
            git_state=git_state,
        )
    except (wpt_inventory.InventoryError, HarnessError, receipt_v2.ReceiptError, OSError, ValueError) as error:
        print(f"wpt-harness: {error}", file=sys.stderr)
        return 2
    included = receipt["run"]["status_counts"]["included"]
    print(
        "wpt-harness: "
        f"denominator {receipt['run']['denominator']['included_items']} included items "
        f"(whole corpus {receipt['run']['denominator']['whole_corpus_items']}), "
        f"pass={included.get('pass', 0)} fail={included.get('fail', 0)} "
        f"error={included.get('error', 0)} unmeasured={included.get('unmeasured', 0)}, "
        f"selection={receipt['selection']['mode']} -> {out_path}",
        file=sys.stderr,
    )
    if reference_path is not None:
        comparison = receipt["reference_comparison"]
        print(
            f"wpt-harness compare: subtests {comparison['subtests_matched']}/{comparison['subtests_compared']}, "
            f"tests {comparison['tests_matched']}/{comparison['tests_compared']}, "
            f"regressions={comparison['regressions']}",
            file=sys.stderr,
        )
        if comparison["regressions"] > 0:
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
