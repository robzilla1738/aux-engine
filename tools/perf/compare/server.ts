// Deterministic local HTTP fixture server for A/A checks, negative controls,
// and committed comparison plans under `tools/perf/compare/`.

import { createHash } from "node:crypto";
import { createServer, type Server } from "node:http";

export interface FixturePage {
  path: string;
  html: string;
}

export interface FixtureServerHandle {
  origin: string;
  pages: string[];
  digest: string;
  close: () => Promise<void>;
}

function mkFixturePage(id: string, nodes: number, workLoops: number): FixturePage {
  const items: string[] = [];
  for (let i = 0; i < nodes; i++) {
    items.push(`<li class="item-${i % 5}">row ${id}-${i}</li>`);
  }
  return {
    path: `/page-${id}.html`,
    html:
      `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Compare ${id}</title>` +
      `<style>body{font:14px sans-serif;margin:16px}ul{display:grid;grid-template-columns:repeat(4,1fr);gap:4px;list-style:none;padding:0}.item-0{color:#111}.item-1{color:#333}</style>` +
      `</head><body><h1>Page ${id}</h1><ul>${items.join("")}</ul>` +
      `<script>var acc=0;for(var i=0;i<${workLoops};i++){acc+=(i*3)%97;}document.body.setAttribute('data-acc',String(acc));</script>` +
      `</body></html>`,
  };
}

export function defaultFixturePages(): FixturePage[] {
  return [
    mkFixturePage("alpha", 120, 40000),
    mkFixturePage("beta", 240, 80000),
    mkFixturePage("gamma", 180, 60000),
    mkFixturePage("delta", 300, 100000),
  ];
}

export async function startFixtureServer(
  pages: FixturePage[] = defaultFixturePages(),
): Promise<FixtureServerHandle> {
  const table = new Map<string, string>();
  const hasher = createHash("sha256");
  const sorted = [...pages].toSorted((a, b) => a.path.localeCompare(b.path));
  for (const page of sorted) {
    table.set(page.path, page.html);
    hasher.update(`${page.path}\0${page.html}\n`);
  }
  const server: Server = createServer((req, res) => {
    const reqUrl = new URL(req.url ?? "/", "http://127.0.0.1");
    const html = table.get(reqUrl.pathname);
    if (html === undefined) {
      res.writeHead(404, { "content-type": "text/plain; charset=utf-8" });
      res.end("not found");
      return;
    }
    res.writeHead(200, {
      "content-type": "text/html; charset=utf-8",
      "cache-control": "no-store",
    });
    res.end(html);
  });

  await new Promise<void>((resolveListen, rejectListen) => {
    server.once("error", rejectListen);
    server.listen(0, "127.0.0.1", () => resolveListen());
  });
  const addr = server.address();
  if (addr === null || !("port" in addr)) {
    server.close();
    throw new Error("fixture server failed to bind TCP port");
  }
  return {
    origin: `http://127.0.0.1:${addr.port}`,
    pages: sorted.map((p) => p.path),
    digest: hasher.digest("hex"),
    close: () =>
      new Promise<void>((resolveClose) => {
        server.close(() => resolveClose());
      }),
  };
}
