import assert from "node:assert/strict";
import { createServer, type Server } from "node:http";
import test from "node:test";

import { startFixtureServer } from "./server.ts";
import {
  classifyClaim,
  clusterBootstrapCi,
  evaluateAaCheck,
  generateAbbaSchedule,
  mannWhitneyU,
  summarizeComparison,
  type PairedSample,
} from "./stats.ts";
import { WebDriverClient } from "./webdriver.ts";

function makeSamples(
  ratios: number[],
  baseMs = 50,
  pages = ["p1", "p2", "p3", "p4"],
): PairedSample[] {
  const out: PairedSample[] = [];
  for (let launch = 0; launch < ratios.length; launch++) {
    for (const page of pages) {
      out.push({
        page,
        launch,
        run: 0,
        order: launch % 2 === 0 ? "AB" : "BA",
        valueA: baseMs * ratios[launch],
        valueB: baseMs,
        errorA: null,
        errorB: null,
      });
    }
  }
  return out;
}

test("generateAbbaSchedule produces balanced interleaved ABBA blocks reproducibly", () => {
  const s1 = generateAbbaSchedule(8, ["/a", "/b", "/c"], 1234);
  const s2 = generateAbbaSchedule(8, ["/a", "/b", "/c"], 1234);
  assert.deepEqual(s1, s2);
  assert.deepEqual(
    s1.map((x) => x.slot),
    ["a", "b", "b", "a", "a", "b", "b", "a"],
  );
  for (const launch of s1) {
    assert.deepEqual([...launch.pages].toSorted(), ["/a", "/b", "/c"]);
  }
});

test("clusterBootstrapCi distinguishes null, faster, and slower distributions", () => {
  const identical = clusterBootstrapCi(makeSamples([1, 1, 1, 1, 1]), 500, 7);
  assert.ok(identical !== null);
  assert.equal(identical.ratio, 1);
  assert.equal(identical.ciLow, 1);
  assert.equal(identical.ciHigh, 1);

  const slower = clusterBootstrapCi(makeSamples([1.48, 1.52, 1.49, 1.51, 1.5]), 500, 7);
  assert.ok(slower !== null);
  assert.ok(slower.ciLow > 1.4, `expected ciLow > 1.4, got ${slower.ciLow}`);
  assert.ok(slower.ciHigh < 1.6, `expected ciHigh < 1.6, got ${slower.ciHigh}`);

  const faster = clusterBootstrapCi(makeSamples([0.78, 0.81, 0.79, 0.82, 0.8]), 500, 7);
  assert.ok(faster !== null);
  assert.ok(faster.ciHigh < 1.0);
});

test("mannWhitneyU handles identical, tied, and well-separated samples", () => {
  const same = mannWhitneyU([10, 10, 10, 10], [10, 10, 10, 10]);
  assert.ok(same !== null);
  assert.equal(same.pValue, 1);

  const separated = mannWhitneyU(
    [10, 11, 12, 13, 14, 15],
    [100, 101, 102, 103, 104, 105],
  );
  assert.ok(separated !== null);
  assert.ok(separated.pValue < 0.01, `expected p < 0.01, got ${separated.pValue}`);
});

test("classifyClaim enforces ROADMAP §9.1 item 7 for both metric directions", () => {
  assert.equal(classifyClaim(0.99, 1.01, "lower-is-better", 0.05), "parity");
  assert.equal(classifyClaim(0.7, 0.9, "lower-is-better", 0.05), "faster");
  assert.equal(classifyClaim(1.1, 1.3, "lower-is-better", 0.05), "slower");
  assert.equal(classifyClaim(0.85, 1.15, "lower-is-better", 0.05), "inconclusive");
  assert.equal(classifyClaim(1.08, 1.25, "higher-is-better", 0.05), "faster");
  assert.equal(classifyClaim(0.75, 0.92, "higher-is-better", 0.05), "slower");
});

test("evaluateAaCheck passes tight A/A and rejects noisy host outside ±2%", () => {
  const tight = evaluateAaCheck(
    makeSamples([1.002, 0.998, 1.001, 0.999, 1.003, 0.997]),
    0.02,
    500,
    99,
  );
  assert.ok(tight !== null);
  assert.equal(tight.pass, true);

  const noisy = evaluateAaCheck(
    makeSamples([0.88, 1.14, 0.91, 1.11, 0.89, 1.12]),
    0.02,
    500,
    99,
  );
  assert.ok(noisy !== null);
  assert.equal(noisy.pass, false);
});

test("summarizeComparison catches injected regression and lists worst pages", () => {
  const samples = makeSamples([1.5, 1.52, 1.49, 1.51, 1.5], 50);
  // Make one page error so null/dropped counts stay exact.
  samples.push({
    page: "p-fail",
    launch: 0,
    run: 0,
    order: "AB",
    valueA: null,
    valueB: 50,
    errorA: "timeout",
    errorB: null,
  });
  const summary = summarizeComparison(samples, "wallMs", "lower-is-better", 0.05, 500, 11);
  assert.equal(summary.claim, "slower");
  assert.equal(summary.droppedPairs, 1);
  assert.equal(summary.validPairs, 20);
  assert.ok(summary.estimate !== null && summary.estimate.ciLow > 1);
  assert.equal(summary.worstPages.length, 4);
});

test("WebDriverClient drives a real loopback W3C WebDriver HTTP server", async () => {
  const fixture = await startFixtureServer();
  const wdServer: Server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", () => {
      const path = (req.url ?? "/").split("?")[0];
      res.setHeader("content-type", "application/json");
      if (req.method === "GET" && path === "/status") {
        res.end(JSON.stringify({ value: { ready: true } }));
        return;
      }
      if (req.method === "POST" && path === "/session") {
        res.end(JSON.stringify({ value: { sessionId: "sess-1" } }));
        return;
      }
      if (req.method === "POST" && path === "/session/sess-1/url") {
        res.end(JSON.stringify({ value: null }));
        return;
      }
      if (req.method === "POST" && path === "/session/sess-1/execute/sync") {
        res.end(JSON.stringify({ value: { loadMs: 42.5, firstPaintMs: 18.2 } }));
        return;
      }
      if (req.method === "DELETE" && path === "/session/sess-1") {
        res.end(JSON.stringify({ value: null }));
        return;
      }
      res.writeHead(404);
      res.end(JSON.stringify({ value: { message: "unknown command" } }));
    });
  });
  await new Promise<void>((resolveListen) => wdServer.listen(0, "127.0.0.1", () => resolveListen()));
  const addr = wdServer.address();
  assert.ok(addr !== null && "port" in addr);
  const client = new WebDriverClient(`http://127.0.0.1:${addr.port}`, 5000);
  try {
    await client.openSession("aux");
    const m = await client.measurePage(`${fixture.origin}${fixture.pages[0]}`, 20);
    assert.equal(m.ok, true);
    assert.equal(m.loadMs, 42.5);
    assert.equal(m.firstPaintMs, 18.2);
    assert.ok(m.wallMs >= 15);
  } finally {
    await client.close();
    await new Promise<void>((resolveClose) => wdServer.close(() => resolveClose()));
    await fixture.close();
  }
});
