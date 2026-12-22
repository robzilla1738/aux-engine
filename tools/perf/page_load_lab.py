#!/usr/bin/env python3
"""Deterministic page-loading lab for `ae-shell-headless`.

Serves five generated pages from a local HTTP server with fixed response
delays, renders each one with one or two engine binaries, and prints the median
phase times. The pages never touch the live network and are generated from
fixed arithmetic, so both binaries receive the same bytes.

Pages:
  article    a long reference article whose scripts alternate small DOM
             changes with `getComputedStyle` and geometry reads
  hydration  an application shell whose post-load task renders a component
             tree in batches, reading layout between batches
  long       the same shell with more batches than the evaluation deadline
             allows a slow engine; it requests `/finished` when it completes,
             so a render that stopped early shows `finished: false`
  modules    an ES module graph (static chain, fan-out, and `import()`)
             whose every response is delayed
  settled    a page whose scripts read style and layout and change nothing

Usage:
  page_load_lab.py BINARY [--baseline BINARY] [--runs N] [--page NAME]
                   [--delay-ms N] [--keep DIR] [--json FILE]
"""

from __future__ import annotations

import argparse
import hashlib
import http.server
import json
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

PAGES = ("article", "hydration", "long", "modules", "settled")
SIGNALS_COMPLETION = ("hydration", "long")
PHASES = ("fetch", "script_run", "style", "layout", "idle_wait")


def article_css() -> str:
    rules = [
        ":root{--bg:#fff;--ink:#202122;--link:#36c;--rule:#a2a9b1;--gap:8px}",
        "html,body{margin:0;background:var(--bg);color:var(--ink);"
        "font:16px/1.6 Arial,sans-serif}",
        ".page{display:grid;grid-template-columns:200px 1fr;gap:24px}",
        ".content p{margin:.5em 0 1em}",
        ".content a{color:var(--link);text-decoration:none}",
        ".infobox{float:right;width:260px;border:1px solid var(--rule);"
        "padding:var(--gap)}",
        ".toc li{list-style:none;padding:2px 0}",
        ".toc.is-open li{padding:3px 0}",
        ".client-js .fallback{display:none}",
        ".sticky .bar{background:#f8f9fa}",
        ".note{background:#eef;border-left:4px solid var(--link);padding:4px}",
    ]
    for index in range(1400):
        rules.append(
            f".mod-{index} .part-{index % 97}>span,.skin-{index}:not(.off) li:first-child"
            f"{{color:#{index * 37 % 4096:03x};padding:{index % 9}px "
            f"{index % 7}px;margin-left:{index % 5}px}}"
        )
    for index in range(60):
        rules.append(
            f".section-{index} h2{{border-bottom:1px solid var(--rule);"
            f"font-size:{20 + index % 6}px;margin:{12 + index % 5}px 0}}"
        )
    return "\n".join(rules)


def article_html(with_changes: bool) -> str:
    toc = "".join(
        f"<li><a href='#s{index}'>Section {index}</a></li>" for index in range(60)
    )
    sections = []
    for index in range(60):
        paragraphs = []
        for part in range(6):
            words = " ".join(
                f"word{(index * 31 + part * 7 + step) % 997}" for step in range(40)
            )
            paragraphs.append(
                f"<p>{words} <a href='/w/{index}-{part}' title='t'>link {part}</a> "
                f"<b>bold {part}</b> <i class='part-{part}'><span>text</span></i>"
                f"<sup class='ref'><a href='#r{index}'>[{index}]</a></sup></p>"
            )
        sections.append(
            f"<section class='section-{index} mod-{index}' id='s{index}'>"
            f"<h2>Heading {index}</h2>{''.join(paragraphs)}"
            "<ul>" + "".join(f"<li>entry {n}</li>" for n in range(8)) + "</ul></section>"
        )
    if with_changes:
        script = (
            "var root=document.documentElement,toc=document.querySelector('.toc');"
            "var log=document.getElementById('log');var total=0;"
            "root.classList.add('client-js');"
            "function read(e,p){return getComputedStyle(e).getPropertyValue(p);}"
            "read(toc,'display');"
            "window.addEventListener('load',function(){"
            "toc.classList.add('is-open');total+=toc.offsetHeight;"
            "toc.setAttribute('data-ready','1');read(log,'color');"
            "requestAnimationFrame(function(){"
            "document.body.classList.add('sticky');total+=log.offsetTop;"
            "var n=document.createElement('div');n.className='note';"
            "n.textContent='notice';log.parentNode.insertBefore(n,log);"
            "total+=n.offsetHeight;read(n,'padding-left');"
            "setTimeout(function(){n.setAttribute('aria-hidden','false');"
            "read(n,'display');log.textContent='height '+total;"
            "},0);});});"
        )
    else:
        script = (
            "var all=document.querySelectorAll('section'),total=0;"
            "getComputedStyle(document.body).color;"
            "for(var i=0;i<all.length;i++){total+=all[i].offsetHeight;}"
            "window.total=total;"
        )
    return (
        "<!doctype html><html><head><meta charset=utf-8><title>Article</title>"
        "<link rel=stylesheet href='/article.css'></head><body>"
        "<div class='page'><nav><ul class='toc'>"
        f"{toc}</ul></nav><main class='content'>"
        "<div class='infobox'><b>Facts</b><p>Fallback</p></div>"
        "<p id='log'>pending</p>"
        f"{''.join(sections)}</main></div><script>{script}</script></body></html>"
    )


def hydration_css() -> str:
    rules = [
        ":root{" + "".join(f"--c{n}:#{n * 53 % 4096:03x};" for n in range(240)) + "}",
        "body{margin:0;font:14px/1.5 Arial,sans-serif;color:var(--c9)}",
        ".row{display:flex;gap:8px;border-bottom:1px solid var(--c3);padding:4px}",
        ".cell{flex:1 1 0;min-width:0}",
        "[data-state=ready] .spinner{display:none}",
    ]
    for index in range(2600):
        rules.append(f".u-{index}{{padding:{index % 11}px;color:var(--c{index % 240})}}")
    for index in range(700):
        rules.append(
            f".Box-{index}:hover .Label-{index},.Box-{index}>.Label-{index}"
            f"{{background-color:var(--c{index % 240})}}"
        )
    return "\n".join(rules)


def hydration_html(batches: int) -> str:
    rows = "".join(
        f"<div class='row Box-{n % 700}'><span class='cell u-{n % 2600}'>file{n}</span>"
        f"<span class='cell Label-{n % 700}'>message {n}</span></div>"
        for n in range(500)
    )
    script = (
        "window.addEventListener('load',function(){requestAnimationFrame(function(){"
        "var app=document.getElementById('app'),widths=0;"
        "function work(n){var h=0;for(var i=0;i<n;i++){h=(h*31+i)%1000003;}return h;}"
        f"for(var b=0;b<{batches};b++){{var box=document.createElement('section');"
        "for(var r=0;r<60;r++){var row=document.createElement('div');"
        "row.className='row Box-'+((b*60+r)%700);"
        "for(var c=0;c<4;c++){var cell=document.createElement('span');"
        "cell.className='cell u-'+((b*61+r*7+c)%2600);"
        "cell.textContent='item '+b+'.'+r+'.'+c+' '+work(120);row.appendChild(cell);}"
        "box.appendChild(row);}app.appendChild(box);"
        "widths+=box.offsetHeight;getComputedStyle(box).color;}"
        "document.body.setAttribute('data-state','ready');"
        "document.getElementById('status').textContent='Ready '+widths;"
        "fetch('/finished');"
        "});});"
    )
    return (
        "<!doctype html><html><head><meta charset=utf-8><title>App</title>"
        "<link rel=stylesheet href='/hydration.css'></head><body>"
        "<h1 id='status'>Loading</h1><div class='spinner'>wait</div>"
        f"<div id='app'>{rows}</div><script>{script}</script></body></html>"
    )


def module_files() -> dict[str, str]:
    """A 45-file graph: a 6-deep chain, a 24-wide layer, and lazy features."""
    files = {}
    for index in range(24):
        files[f"/m/leaf-{index}.js"] = f"export const value={index};\n"
    for index in range(6):
        leaves = "".join(
            f"import{{value as v{n}}}from'./leaf-{index * 4 + n}.js';" for n in range(4)
        )
        after = (
            f"import{{sum as next}}from'./chain-{index + 1}.js';"
            if index < 5
            else "const next=0;"
        )
        files[f"/m/chain-{index}.js"] = (
            f"{leaves}{after}export const sum=next+v0+v1+v2+v3;\n"
        )
    for index in range(4):
        files[f"/m/lazy-{index}.js"] = (
            f"import{{part}}from'./lazy-dep-{index}.js';"
            f"import{{tail}}from'./lazy-tail-{index}.js';"
            f"export function mount(e){{const d=document.createElement('p');"
            f"d.textContent='lazy {index} '+part+tail;e.appendChild(d);}}\n"
        )
        files[f"/m/lazy-dep-{index}.js"] = f"export const part='part{index}';\n"
        files[f"/m/lazy-tail-{index}.js"] = f"export const tail='tail{index}';\n"
    files["/m/main.js"] = (
        "import{sum}from'./chain-0.js';"
        "document.getElementById('out').textContent='sum '+sum;"
        "const box=document.getElementById('lazy');"
        "for(const name of ['0','1','2','3']){"
        "import(`./lazy-${name}.js`).then((m)=>m.mount(box));}\n"
    )
    return files


def modules_html() -> str:
    return (
        "<!doctype html><html><head><meta charset=utf-8><title>Modules</title>"
        "<script type=module src='/m/main.js'></script></head><body>"
        "<h1 id='out'>pending</h1><div id='lazy'></div></body></html>"
    )


def responses() -> dict[str, tuple[str, bytes]]:
    table = {
        "/article": ("text/html", article_html(True)),
        "/settled": ("text/html", article_html(False)),
        "/article.css": ("text/css", article_css()),
        "/hydration": ("text/html", hydration_html(8)),
        "/long": ("text/html", hydration_html(20)),
        "/finished": ("text/plain", "ok"),
        "/hydration.css": ("text/css", hydration_css()),
        "/modules": ("text/html", modules_html()),
    }
    for path, source in module_files().items():
        table[path] = ("text/javascript", source)
    return {path: (kind, text.encode("utf-8")) for path, (kind, text) in table.items()}


class LabServer(http.server.ThreadingHTTPServer):
    """Keep-alive server that delays every module response by a fixed time."""

    daemon_threads = True

    def __init__(self, delay_ms: int) -> None:
        super().__init__(("127.0.0.1", 0), LabHandler)
        self.table = responses()
        self.delay_ms = delay_ms
        self.finished = 0


class LabHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    # Headers and body are separate writes; without this, Nagle's algorithm
    # adds an unrelated 40 ms to every kept-alive response.
    disable_nagle_algorithm = True

    def do_GET(self) -> None:
        kind, body = self.server.table.get(self.path, ("text/plain", b""))
        status = 200 if self.path in self.server.table else 404
        self.server.finished += self.path == "/finished"
        if self.path.startswith("/m/"):
            time.sleep(self.server.delay_ms / 1000)
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args: object) -> None:
        return


def render(
    server: LabServer, binary: str, page: str, out: Path
) -> dict[str, float | str | int]:
    png, report = out / "page.png", out / "page.json"
    url = f"http://127.0.0.1:{server.server_address[1]}/{page}"
    server.finished = 0
    subprocess.run(
        [binary, "render", url, "--width", "1280", "--report", str(report), str(png)],
        check=True,
        capture_output=True,
        timeout=120,
    )
    data = json.loads(report.read_text())
    if "phase_trace" not in data:
        raise SystemExit(f"{binary} failed on {url}: {data.get('error')}")
    phases = data["phase_trace"]["phases"]
    row: dict[str, float | str | int] = {
        "total_ms": data["phase_trace"]["total_ns"] / 1e6,
        "png": hashlib.sha256(png.read_bytes()).hexdigest()[:16],
        "script_errors": data["script_errors"],
        "cutoffs": data.get("script_cutoffs", "not reported"),
    }
    if page in SIGNALS_COMPLETION:
        row["finished"] = server.finished > 0
    for phase in PHASES:
        row[f"{phase}_ms"] = phases[phase]["total_ns"] / 1e6
        row[f"{phase}_count"] = phases[phase]["count"]
    return row


def summarize(rows: list[dict[str, float | str | int]]) -> dict[str, object]:
    summary: dict[str, object] = {"runs": len(rows)}
    for key in rows[0]:
        values = [row[key] for row in rows]
        if key.endswith("_ms"):
            summary[key] = round(statistics.median(values), 1)
        elif len(set(values)) == 1:
            summary[key] = values[0]
        else:
            summary[key] = sorted({str(value) for value in values})
    totals = [row["total_ms"] for row in rows]
    summary["total_min_ms"] = round(min(totals), 1)
    summary["total_max_ms"] = round(max(totals), 1)
    return summary


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary")
    parser.add_argument("--baseline")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--page", choices=PAGES, action="append")
    parser.add_argument("--delay-ms", type=int, default=60)
    parser.add_argument("--keep", type=Path)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    repo_root = Path(__file__).resolve().parents[2]
    sys.path.insert(0, str(repo_root / "tools" / "evidence"))
    import receipt as receipt_v2

    git_state = None
    if args.json:
        try:
            git_state = receipt_v2.probe_git(repo_root)
        except receipt_v2.ReceiptError as error:
            print(f"page_load_lab: {error}", file=sys.stderr)
            return 1
    started_at = receipt_v2.now_rfc3339_utc()
    server = LabServer(args.delay_ms)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    binaries = {"after" if args.baseline else "run": args.binary}
    if args.baseline:
        binaries = {"before": args.baseline, **binaries}
    results: dict[str, dict[str, object]] = {}
    status = 0
    passed_pages = 0
    failed_pages = 0
    selected_pages = args.page or list(PAGES)
    for page in selected_pages:
        rows: dict[str, list[dict[str, float | str | int]]] = {n: [] for n in binaries}
        with tempfile.TemporaryDirectory() as scratch:
            # Alternate the binaries so machine drift affects both alike.
            for _ in range(args.runs):
                for name, binary in binaries.items():
                    out = args.keep / f"{page}-{name}" if args.keep else Path(scratch)
                    out.mkdir(parents=True, exist_ok=True)
                    rows[name].append(render(server, binary, page, out))
        results[page] = {name: summarize(entries) for name, entries in rows.items()}
        for name in binaries:
            print(f"{page:10} {name:7} {json.dumps(results[page][name])}")
        if len(binaries) == 2:
            before, after = results[page]["before"], results[page]["after"]
            same = before["png"] == after["png"]
            print(f"{page:10} identical image: {same}")
            # A render that stopped early has nothing comparable to show.
            comparable = before.get("finished", True) is True
            complete = after.get("finished", True) is True
            page_ok = complete and (same or not comparable)
            status |= 0 if page_ok else 1
        else:
            page_ok = results[page]["run"].get("finished", True) is True
        if page_ok:
            passed_pages += 1
        else:
            failed_pages += 1
    ended_at = receipt_v2.now_rfc3339_utc()
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(results, indent=2) + "\n")
        is_subset = bool(args.page)
        try:
            receipt_v2.write_receipt_for_file(
                args.json,
                gate="perf/page-load-lab",
                repo_root=repo_root,
                binary_path=Path(args.binary),
                argv=sys.argv,
                started_at=started_at,
                ended_at=ended_at,
                corpus=receipt_v2.make_corpus("page-load-lab"),
                selection=receipt_v2.make_selection(
                    "subset" if is_subset else "full",
                    ",".join(selected_pages) if is_subset else None,
                    len(PAGES),
                ),
                counts=receipt_v2.make_counts(passed=passed_pages, failed=failed_pages),
                process_model="subprocess",
                design={"runs": args.runs, "launches": args.runs, "order": "alternating", "seed": None},
                git_state=git_state,
            )
        except (receipt_v2.ReceiptError, OSError) as error:
            print(f"page_load_lab: {error}", file=sys.stderr)
            server.shutdown()
            return 1
    server.shutdown()
    return status


if __name__ == "__main__":
    sys.exit(main())
