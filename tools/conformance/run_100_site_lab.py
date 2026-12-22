#!/usr/bin/env python3
"""Reproducible 100-site compatibility-lab runner and honest blocker receipt.

Spec: Aux Engine SPEC §1 (100-site replay parity) and §24 (differential oracles
and measured evidence). This wrapper keeps the existing `tools/compat/live-lab.ts`
100-site corpus, its default per-site timeouts and its scoring unchanged. It
performs explicit preflight checks for the pinned Chrome for Testing binary,
CDP launch, auxiliary headless engine smoke, network reachability and the Node
orchestrator; if any prerequisite is missing it writes a deterministic
`blocked` receipt naming every blocker and never fabricates metrics. When all
checks pass it runs the full 100-site corpus and records the resulting evidence
hash and measured summary.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Callable
from urllib.parse import urlsplit

SCHEMA = "aux-engine/conformance/100-site-lab-receipt/1"
REPO_ROOT = Path(__file__).resolve().parents[2]
CORPUS_RELATIVE = "evidence/compat-lab/corpus-100.json"
BASELINE_RELATIVE = "evidence/compat-lab/moonshot02-rc2-100-2026-12-17.json"
LIVE_LAB_RELATIVE = "tools/compat/live-lab.ts"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def display_path(path: Path, repo_root: Path) -> str:
    try:
        relative = os.path.relpath(os.path.abspath(path), os.path.abspath(repo_root))
    except ValueError:
        return f"<external>/{Path(path).name}"
    if relative == ".." or relative.startswith("../") or os.path.isabs(relative):
        return f"<external>/{Path(path).name}"
    return relative.replace(os.sep, "/")


def _sanitize(text: str, replacements: list[tuple[str, str]]) -> str:
    for old, new in replacements:
        if old:
            text = text.replace(old, new)
    return text.strip()[:400]


def _signal_name(returncode: int) -> str:
    try:
        return signal.Signals(-returncode).name
    except ValueError:
        return f"SIG{-returncode}"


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


def chrome_binary_path(repo_root: Path, version: str) -> Path:
    base = repo_root / ".corpora" / "oracles" / "chrome-for-testing" / version
    if sys.platform == "darwin":
        return base / "chrome-mac-arm64" / "Google Chrome for Testing.app" / "Contents" / "MacOS" / "Google Chrome for Testing"
    return base / "chrome-linux64" / "chrome"


def _run_command(
    command: list[str],
    *,
    cwd: Path,
    timeout: float | None,
    env: dict[str, str] | None = None,
) -> dict[str, Any]:
    try:
        completed = subprocess.run(
            command,
            cwd=str(cwd),
            capture_output=True,
            text=True,
            timeout=timeout,
            env=env,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return {"timed_out": True, "exit": None, "signal": None, "stdout": "", "stderr": ""}
    except OSError as error:
        return {"spawn_error": f"{type(error).__name__}: {error}", "exit": None, "signal": None, "stdout": "", "stderr": ""}
    return {
        "timed_out": False,
        "exit": completed.returncode,
        "signal": _signal_name(completed.returncode) if completed.returncode < 0 else None,
        "stdout": completed.stdout,
        "stderr": completed.stderr,
    }


def probe_network(sites: list[dict[str, Any]]) -> dict[str, Any]:
    hosts: list[str] = []
    for site in sites:
        url = str(site.get("url", ""))
        host = urlsplit(url).hostname
        if host and host not in hosts:
            hosts.append(host)
        if len(hosts) >= 3:
            break
    checks: list[dict[str, Any]] = []
    for host in hosts:
        check: dict[str, Any] = {"host": host, "dns_ok": False, "tcp_443_ok": False}
        try:
            addresses = socket.getaddrinfo(host, 443, type=socket.SOCK_STREAM)
            check["dns_ok"] = bool(addresses)
        except OSError as error:
            check["error"] = f"dns:{error.__class__.__name__}:{error.strerror or error}"
            checks.append(check)
            continue
        try:
            with socket.create_connection((host, 443), timeout=4.0):
                check["tcp_443_ok"] = True
        except OSError as error:
            check["error"] = f"tcp:{error.__class__.__name__}:{error.strerror or error}"
        checks.append(check)
    ok = any(check["tcp_443_ok"] for check in checks)
    return {
        "ok": ok,
        "hosts_checked": checks,
        "reason": None if ok else "no corpus host resolved and accepted TCP/443",
    }


def _chrome_launch_probe(binary: Path, repo_root: Path) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix="aux-chrome-probe-") as directory:
        work = Path(directory)
        profile = work / "profile"
        profile.mkdir()
        page = work / "probe.html"
        page.write_text("<!doctype html><title>probe</title><h1>probe</h1>", encoding="utf-8")
        screenshot = work / "probe.png"
        command = [
            str(binary),
            "--headless=new",
            "--disable-gpu",
            "--hide-scrollbars",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--metrics-recording-only",
            "--mute-audio",
            "--user-data-dir=" + str(profile),
            "--window-size=800,600",
            "--screenshot=" + str(screenshot),
            page.as_uri(),
        ]
        result = _run_command(command, cwd=repo_root, timeout=15.0)
        sanitized = _sanitize(
            result.get("stderr", "") or result.get("stdout", ""),
            [(str(work), "<tmp>"), (str(repo_root), "<repo>")],
        )
        return {
            "ok": bool(
                not result.get("timed_out")
                and result.get("exit") == 0
                and screenshot.is_file()
            ),
            "timed_out": bool(result.get("timed_out")),
            "exit": result.get("exit"),
            "signal": result.get("signal"),
            "output_present": screenshot.is_file(),
            "stderr_tail": sanitized,
        }


def _aux_binary_path(repo_root: Path) -> Path:
    target_dir = os.environ.get("CARGO_TARGET_DIR") or "target"
    base = Path(target_dir)
    if not base.is_absolute():
        base = repo_root / base
    release = base / "release" / "ae-shell-headless"
    debug = base / "debug" / "ae-shell-headless"
    return release if release.is_file() else debug


def _aux_local_smoke(binary: Path, repo_root: Path) -> dict[str, Any]:
    fixture = repo_root / "tools" / "compat" / "fixtures" / "pages" / "article.html"
    if not fixture.is_file():
        return {"ok": False, "reason": "local fixture page missing", "fixture": display_path(fixture, repo_root)}
    with tempfile.TemporaryDirectory(prefix="aux-lab-smoke-") as directory:
        work = Path(directory)
        png = work / "article.png"
        report = work / "article.json"
        command = [
            str(binary),
            "render",
            str(fixture),
            str(png),
            "--width",
            "1280",
            "--height",
            "800",
            "--report",
            str(report),
        ]
        result = _run_command(command, cwd=repo_root, timeout=30.0)
        return {
            "ok": bool(not result.get("timed_out") and result.get("exit") == 0 and png.is_file()),
            "timed_out": bool(result.get("timed_out")),
            "exit": result.get("exit"),
            "signal": result.get("signal"),
            "output_present": png.is_file(),
            "output_bytes": png.stat().st_size if png.is_file() else None,
        }


def _baseline_summary(repo_root: Path) -> dict[str, Any] | None:
    path = repo_root / BASELINE_RELATIVE
    if not path.is_file():
        return None
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    metrics = document.get("metrics") if isinstance(document, dict) else None
    summary = {
        "evidence": display_path(path, repo_root),
        "sha256": sha256_file(path),
        "run_label": document.get("runLabel"),
        "engine_sha": document.get("engineSha"),
        "chrome_version": document.get("chromeVersion"),
        "generated_at": document.get("generatedAt"),
    }
    if isinstance(metrics, dict):
        summary["metrics"] = {
            key: metrics.get(key)
            for key in (
                "totalSites",
                "chromeNetworkAvailable",
                "meaningfulRendersDesktop",
                "meaningfulRendersNarrow",
                "recognizablyCorrectDesktop",
                "recognizablyCorrectNarrow",
                "priorityMeaningfulDesktop",
                "priorityRecognizableDesktop",
                "crashes",
                "timeouts",
            )
            if key in metrics
        }
    return summary


def preflight(
    repo_root: Path,
    *,
    node_bin: str | None = None,
    network_probe: Callable[[list[dict[str, Any]]], dict[str, Any]] = probe_network,
    chrome_launch_probe: Callable[[Path, Path], dict[str, Any]] = _chrome_launch_probe,
) -> dict[str, Any]:
    repo_root = Path(repo_root)
    blockers: list[dict[str, str]] = []
    corpus_path = repo_root / CORPUS_RELATIVE
    corpus_info: dict[str, Any] = {
        "path": CORPUS_RELATIVE,
        "exists": corpus_path.is_file(),
    }
    sites: list[dict[str, Any]] = []
    if corpus_path.is_file():
        corpus_info["sha256"] = sha256_file(corpus_path)
        try:
            corpus = json.loads(corpus_path.read_text(encoding="utf-8"))
            corpus_info["version"] = corpus.get("version")
            raw_sites = corpus.get("sites")
            if isinstance(raw_sites, list):
                sites = [site for site in raw_sites if isinstance(site, dict)]
            corpus_info["total_sites"] = len(sites)
        except (OSError, json.JSONDecodeError) as error:
            corpus_info["error"] = type(error).__name__
            blockers.append({"code": "corpus-invalid", "detail": type(error).__name__})
        if corpus_info.get("total_sites") != 100:
            blockers.append(
                {
                    "code": "corpus-denominator-not-100",
                    "detail": f"expected 100 sites, found {corpus_info.get('total_sites')}",
                }
            )
    else:
        blockers.append({"code": "corpus-missing", "detail": CORPUS_RELATIVE})

    pins_path = repo_root / "corpus-pins.toml"
    pins_info: dict[str, Any] = {
        "path": "corpus-pins.toml",
        "exists": pins_path.is_file(),
        "sha256": sha256_file(pins_path) if pins_path.is_file() else None,
    }
    chrome_pin = _chrome_pin(repo_root)
    pins_info["chrome_version"] = chrome_pin
    if chrome_pin is None:
        blockers.append({"code": "chrome-pin-missing", "detail": "corpus-pins.toml lacks chrome-for-testing version"})

    chrome_info: dict[str, Any] = {
        "verification": "not-run",
        "launch": "not-run",
    }
    chrome_binary: Path | None = None
    if chrome_pin is not None:
        candidate = chrome_binary_path(repo_root, chrome_pin)
        chrome_info["binary"] = display_path(candidate, repo_root)
        chrome_info["binary_present"] = candidate.is_file()
        if candidate.is_file():
            chrome_binary = candidate
            chrome_info["sha256"] = sha256_file(candidate)
            version_result = _run_command([str(candidate), "--version"], cwd=repo_root, timeout=10.0)
            version_output = (version_result.get("stdout") or "").strip()[:160]
            chrome_info["verification"] = "run"
            chrome_info["version_output"] = version_output or None
            chrome_info["matches_pin"] = bool(version_result.get("exit") == 0 and version_output.endswith(chrome_pin))
            if not chrome_info["matches_pin"]:
                blockers.append(
                    {
                        "code": "chrome-version-mismatch",
                        "detail": f"expected Chrome {chrome_pin}, got {version_output or 'error'}",
                    }
                )
            launch = chrome_launch_probe(candidate, repo_root)
            chrome_info["launch"] = launch
            if not launch.get("ok"):
                detail = (
                    f"timed out after 15s"
                    if launch.get("timed_out")
                    else f"exit={launch.get('exit')} signal={launch.get('signal')} output_present={launch.get('output_present')}"
                )
                blockers.append({"code": "chrome-launch-failed", "detail": detail})
        else:
            chrome_info["verification"] = "missing"
            blockers.append({"code": "chrome-binary-missing", "detail": chrome_info["binary"]})

    if sites:
        network = network_probe(sites)
    else:
        network = {"ok": False, "hosts_checked": [], "reason": "corpus has no sites"}
    if not network.get("ok"):
        blockers.append(
            {
                "code": "network-unreachable",
                "detail": network.get("reason") or "corpus hosts unresolved/unreachable",
            }
        )

    aux_binary = _aux_binary_path(repo_root)
    aux_info: dict[str, Any] = {
        "binary": display_path(aux_binary, repo_root),
        "exists": aux_binary.is_file(),
        "source": "CARGO_TARGET_DIR" if os.environ.get("CARGO_TARGET_DIR") else "target",
    }
    if aux_binary.is_file():
        aux_info["sha256"] = sha256_file(aux_binary)
        aux_info["local_fixture_smoke"] = _aux_local_smoke(aux_binary, repo_root)
        if not aux_info["local_fixture_smoke"].get("ok"):
            blockers.append(
                {
                    "code": "aux-headless-smoke-failed",
                    "detail": (
                        f"exit={aux_info['local_fixture_smoke'].get('exit')} "
                        f"signal={aux_info['local_fixture_smoke'].get('signal')} "
                        f"timed_out={aux_info['local_fixture_smoke'].get('timed_out')}"
                    ),
                }
            )
    else:
        blockers.append({"code": "aux-headless-binary-missing", "detail": aux_info["binary"]})

    node_path = node_bin or shutil.which("node")
    node_info: dict[str, Any] = {"path": None, "exists": bool(node_path)}
    if node_path:
        node_info["path"] = display_path(Path(node_path), repo_root) if os.path.isabs(node_path) else node_path
        node_result = _run_command([node_path, "--version"], cwd=repo_root, timeout=10.0)
        node_info["version"] = (node_result.get("stdout") or "").strip()[:80] or None
        if node_result.get("exit") != 0:
            blockers.append({"code": "node-version-failed", "detail": f"exit={node_result.get('exit')}"})
    else:
        blockers.append({"code": "node-missing", "detail": "node not found on PATH"})
    live_lab_path = repo_root / LIVE_LAB_RELATIVE
    node_info["live_lab_present"] = live_lab_path.is_file()
    if not live_lab_path.is_file():
        blockers.append({"code": "live-lab-script-missing", "detail": LIVE_LAB_RELATIVE})

    blockers.sort(key=lambda blocker: (blocker["code"], blocker["detail"]))
    return {
        "ok": not blockers,
        "blockers": blockers,
        "corpus": corpus_info,
        "pins": pins_info,
        "chrome": chrome_info,
        "network": network,
        "aux": aux_info,
        "node": node_info,
        "baseline_last_measured": _baseline_summary(repo_root),
        "_site_urls": sites,
    }


def run_full_live_lab(
    repo_root: Path,
    *,
    label: str,
    evidence_path: Path,
    out_dir: Path,
    node_bin: str,
) -> dict[str, Any]:
    live_lab = repo_root / LIVE_LAB_RELATIVE
    evidence_path = Path(evidence_path)
    out_dir = Path(out_dir)
    evidence_path.parent.mkdir(parents=True, exist_ok=True)
    out_dir.mkdir(parents=True, exist_ok=True)
    evidence_arg = display_path(evidence_path, repo_root)
    out_dir_arg = display_path(out_dir, repo_root)
    command = [
        node_bin,
        LIVE_LAB_RELATIVE,
        "--label",
        label,
        "--save-evidence",
        evidence_arg,
        "--out-dir",
        out_dir_arg,
    ]
    result = _run_command(command, cwd=repo_root, timeout=None)
    if result.get("timed_out") or result.get("exit") != 0:
        return {
            "invoked": True,
            "ok": False,
            "command": command[1:],
            "exit": result.get("exit"),
            "timed_out": bool(result.get("timed_out")),
            "blocker": {
                "code": "live-lab-exit",
                "detail": f"exit={result.get('exit')} timed_out={bool(result.get('timed_out'))}",
            },
            "evidence": None,
        }
    if not evidence_path.is_file():
        return {
            "invoked": True,
            "ok": False,
            "command": command[1:],
            "exit": 0,
            "timed_out": False,
            "blocker": {"code": "live-lab-evidence-missing", "detail": evidence_arg},
            "evidence": None,
        }
    try:
        document = json.loads(evidence_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        return {
            "invoked": True,
            "ok": False,
            "command": command[1:],
            "exit": 0,
            "timed_out": False,
            "blocker": {"code": "live-lab-evidence-invalid", "detail": type(error).__name__},
            "evidence": None,
        }
    metrics = document.get("metrics") if isinstance(document, dict) else None
    total_sites = metrics.get("totalSites") if isinstance(metrics, dict) else None
    if total_sites != 100:
        return {
            "invoked": True,
            "ok": False,
            "command": command[1:],
            "exit": 0,
            "timed_out": False,
            "blocker": {
                "code": "live-lab-evidence-denominator-not-100",
                "detail": f"totalSites={total_sites}",
            },
            "evidence": None,
        }
    summary_keys = (
        "totalSites",
        "chromeNetworkAvailable",
        "meaningfulRendersDesktop",
        "meaningfulRendersNarrow",
        "recognizablyCorrectDesktop",
        "recognizablyCorrectNarrow",
        "priorityMeaningfulDesktop",
        "priorityRecognizableDesktop",
        "crashes",
        "timeouts",
    )
    return {
        "invoked": True,
        "ok": True,
        "command": command[1:],
        "exit": 0,
        "timed_out": False,
        "blocker": None,
        "evidence": {
            "path": display_path(evidence_path, repo_root),
            "sha256": sha256_file(evidence_path),
            "schema": document.get("schema"),
            "run_label": document.get("runLabel"),
            "engine_sha": document.get("engineSha"),
            "chrome_version": document.get("chromeVersion"),
            "metrics": {key: metrics[key] for key in summary_keys if key in metrics},
        },
    }


def run_lab(
    repo_root: Path,
    *,
    label: str,
    out_evidence: Path,
    out_dir: Path,
    preflight_only: bool = False,
    node_bin: str | None = None,
    network_probe: Callable[[list[dict[str, Any]]], dict[str, Any]] = probe_network,
    chrome_launch_probe: Callable[[Path, Path], dict[str, Any]] = _chrome_launch_probe,
) -> tuple[dict[str, Any], int]:
    repo_root = Path(repo_root)
    preflight_result = preflight(
        repo_root,
        node_bin=node_bin,
        network_probe=network_probe,
        chrome_launch_probe=chrome_launch_probe,
    )
    site_urls = preflight_result.pop("_site_urls")
    del site_urls
    blockers = list(preflight_result["blockers"])
    live_lab: dict[str, Any] | None = None
    status = "blocked"
    exit_code = 2
    if preflight_result["ok"]:
        if preflight_only:
            status = "preflight-ok"
            exit_code = 0
        else:
            node_path = node_bin or shutil.which("node")
            if not node_path:
                blockers.append({"code": "node-missing", "detail": "node not found on PATH"})
                status = "blocked"
                exit_code = 2
            else:
                live_lab = run_full_live_lab(
                    repo_root,
                    label=label,
                    evidence_path=out_evidence,
                    out_dir=out_dir,
                    node_bin=node_path,
                )
                if live_lab.get("ok"):
                    status = "ran"
                    exit_code = 0
                else:
                    blockers.append(live_lab.get("blocker") or {"code": "live-lab-failed", "detail": "unknown"})
                    status = "failed"
                    exit_code = 1
    blockers.sort(key=lambda blocker: (blocker["code"], blocker["detail"]))
    receipt = {
        "schema": SCHEMA,
        "generator": "tools/conformance/run_100_site_lab.py",
        "label": label,
        "preflight": preflight_result,
        "live_lab": live_lab,
        "status": status,
        "blockers": blockers,
    }
    return receipt, exit_code


def count_evidence_sites(document: dict[str, Any], receipt_v2: Any) -> dict[str, int]:
    """Bucket each site exclusively using per-site status; never fabricate passes."""
    sites = document.get("sites")
    if not isinstance(sites, list) or not sites:
        metrics = document.get("metrics") or {}
        total = int(metrics.get("totalSites", 100))
        crashes = min(total, max(0, int(metrics.get("crashes", 0))))
        timeouts = min(total - crashes, max(0, int(metrics.get("timeouts", 0))))
        unrun = max(0, total - crashes - timeouts)
        return receipt_v2.make_counts(crash=crashes, timeout=timeouts, unrun=unrun)
    passed = failed = crashes = timeouts = skipped = 0
    for site in sites:
        desktop = site.get("desktop") or {}
        narrow = site.get("narrow") or {}
        cats = (desktop.get("auxFailureCategory"), narrow.get("auxFailureCategory"))
        if "engine-crash" in cats or "spawn-error" in cats:
            crashes += 1
        elif "engine-timeout" in cats:
            timeouts += 1
        elif site.get("overallStatus") == "challenge-blocked":
            skipped += 1
        elif site.get("overallStatus") == "recognizably-correct":
            passed += 1
        else:
            failed += 1
    return receipt_v2.make_counts(
        passed=passed,
        failed=failed,
        crash=crashes,
        timeout=timeouts,
        skip=skipped,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", default=str(REPO_ROOT))
    parser.add_argument("--label", default="moonshot05-conformance-100")
    parser.add_argument("--out-receipt", required=True)
    parser.add_argument("--out-evidence", default="")
    parser.add_argument("--out-dir", default="")
    parser.add_argument("--preflight-only", action="store_true")
    parser.add_argument("--node-bin", default="")
    args = parser.parse_args(argv)
    repo_root = Path(args.repo_root).resolve()
    out_receipt = Path(args.out_receipt)
    if not out_receipt.is_absolute():
        out_receipt = Path.cwd() / out_receipt
    out_evidence = (
        Path(args.out_evidence)
        if args.out_evidence
        else repo_root / "evidence" / "moonshot05" / "conformance" / f"100-site-lab-{args.label}.json"
    )
    if not out_evidence.is_absolute():
        out_evidence = Path.cwd() / out_evidence
    out_dir = (
        Path(args.out_dir)
        if args.out_dir
        else repo_root / "target" / "conformance" / "100-site-lab" / args.label
    )
    if not out_dir.is_absolute():
        out_dir = Path.cwd() / out_dir
    sys.path.insert(0, str(REPO_ROOT / "tools" / "evidence"))
    import receipt as receipt_v2

    git_state: dict[str, object] | None = None
    git_error: receipt_v2.ReceiptError | None = None
    try:
        git_state = receipt_v2.probe_git(repo_root)
    except receipt_v2.ReceiptError as error:
        git_error = error
    started_at = receipt_v2.now_rfc3339_utc()
    receipt, exit_code = run_lab(
        repo_root,
        label=args.label,
        out_evidence=out_evidence,
        out_dir=out_dir,
        preflight_only=args.preflight_only,
        node_bin=args.node_bin or None,
    )
    ended_at = receipt_v2.now_rfc3339_utc()
    out_receipt.parent.mkdir(parents=True, exist_ok=True)
    out_receipt.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    if git_error is not None:
        if exit_code == 2 and "not a git repository" in str(git_error):
            print(
                f"100-site-lab: status={receipt['status']} blockers={len(receipt['blockers'])} -> {out_receipt}",
                file=sys.stderr,
            )
            return exit_code
        print(f"100-site-lab: {git_error}", file=sys.stderr)
        return 1
    live = receipt.get("live_lab")
    if isinstance(live, dict) and out_evidence.is_file():
        try:
            evidence_doc = json.loads(out_evidence.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            print(f"100-site-lab: invalid evidence JSON for receipt: {error}", file=sys.stderr)
            return 1
        counts = count_evidence_sites(evidence_doc, receipt_v2)
    else:
        counts = receipt_v2.make_counts(unrun=100)
    aux_bin = repo_root / "target" / "release" / "ae-shell-headless"
    if not aux_bin.is_file():
        aux_bin = repo_root / "target" / "debug" / "ae-shell-headless"
    if not aux_bin.is_file():
        if receipt["status"] == "blocked":
            aux_bin = Path(__file__).resolve()
        else:
            print("100-site-lab: ae-shell-headless binary not found for binarySha256", file=sys.stderr)
            return 1
    try:
        receipt_v2.write_receipt_for_file(
            out_receipt,
            gate="compat-lab/100-sites",
            repo_root=repo_root,
            binary_path=aux_bin,
            argv=[sys.argv[0], *(sys.argv[1:] if argv is None else argv)],
            started_at=started_at,
            ended_at=ended_at,
            corpus=receipt_v2.make_corpus("compat-lab-100"),
            selection=receipt_v2.make_selection("full", args.label, counts["total"]),
            counts=counts,
            process_model="subprocess",
            git_state=git_state,
        )
    except (receipt_v2.ReceiptError, OSError) as error:
        print(f"100-site-lab: {error}", file=sys.stderr)
        return 1
    print(
        f"100-site-lab: status={receipt['status']} blockers={len(receipt['blockers'])} -> {out_receipt}",
        file=sys.stderr,
    )
    for blocker in receipt["blockers"]:
        print(f"  blocker {blocker['code']}: {blocker['detail']}", file=sys.stderr)
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
