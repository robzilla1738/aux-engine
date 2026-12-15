// Controlled local interaction fixture benchmark (forms, links, focus, scroll, SPA state).
// Verifies real interactive journeys in Chrome for Testing via CDP and evaluates
// Aux Engine initial render + JS execution fidelity on the exact same fixtures.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import { resolveAuxHeadlessBinary, runAuxRender } from "./aux-runner.ts";
import { ChromeOracle, resolveChromeForTestingBinary } from "./cdp-oracle.ts";
import { compareImages, decodePng } from "./png-codec.ts";

interface FixtureSpec {
  id: string;
  file: string;
  journeyScript: string;
  expectedMarker: string;
}

interface FixtureResult {
  id: string;
  file: string;
  chromeRenderOk: boolean;
  chromeJourneyPassed: boolean;
  chromeJourneyDetail: string;
  auxRenderOk: boolean;
  auxElapsedMs: number;
  auxScriptsExecuted: number;
  auxScriptErrors: number;
  auxDisplayItems: number;
  auxGlyphRuns: number;
  auxFidelityScore: number;
  auxSsim: number;
  auxProbePassed: boolean;
  auxInteractionReplayStatus: string;
}

const FIXTURES: FixtureSpec[] = [
  {
    id: "forms",
    file: "forms.html",
    expectedMarker: "submitted:alice:admin:yes:pro",
    journeyScript: `(() => {
      const u = document.getElementById("username");
      const r = document.getElementById("role");
      const a = document.getElementById("agree");
      const p = document.getElementById("tier-pro");
      const b = document.getElementById("submit-btn");
      u.value = "alice";
      r.value = "admin";
      a.click();
      p.click();
      b.click();
      const s = document.getElementById("form-status");
      return s ? s.textContent || "" : "";
    })()`,
  },
  {
    id: "links",
    file: "links.html",
    expectedMarker: "prevented:nav-action|ok",
    journeyScript: `(() => {
      document.getElementById("nav-target").click();
      document.getElementById("nav-action").click();
      const log = document.getElementById("link-log");
      return (log ? log.textContent : "") + "|" + (log ? log.getAttribute("data-action") : "");
    })()`,
  },
  {
    id: "focus",
    file: "focus.html",
    expectedMarker: "third-box",
    journeyScript: `(() => {
      document.getElementById("first-input").focus();
      document.getElementById("second-btn").focus();
      document.getElementById("third-box").focus();
      const log = document.getElementById("focus-log");
      return log ? log.getAttribute("data-active") || "" : "";
    })()`,
  },
  {
    id: "scroll",
    file: "scroll.html",
    expectedMarker: "scroll-ok",
    journeyScript: `(async () => {
      window.scrollTo(0, 900);
      await new Promise((r) => setTimeout(r, 120));
      const y = Math.round(window.scrollY);
      return y >= 800 ? "scroll-ok" : "scroll-y=" + y;
    })()`,
  },
  {
    id: "spa-state",
    file: "spa-state.html",
    expectedMarker: "total:3,active:2,filter:active|2",
    journeyScript: `(() => {
      const inp = document.getElementById("new-item");
      inp.value = "Ship preview";
      document.getElementById("add-btn").click();
      document.getElementById("filter-active").click();
      const count = document.getElementById("count-label").textContent || "";
      const visibleItems = document.querySelectorAll("#task-list li").length;
      return count + "|" + visibleItems;
    })()`,
  },
];

async function main(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const auxBin = resolveAuxHeadlessBinary(repoRoot);
  const chromeInfo = resolveChromeForTestingBinary(repoRoot);
  const fixturesDir = join(repoRoot, "tools/compat/interaction-fixtures");
  const baseTarget = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target-compat-lab");
  const outDir = join(baseTarget, "runs/interaction-fixtures");
  mkdirSync(outDir, { recursive: true });

  const oracle = new ChromeOracle(chromeInfo.binaryPath, join(outDir, ".chrome-profile"));
  await oracle.start();

  const results: FixtureResult[] = [];
  const runOne = async (idx: number): Promise<void> => {
    if (idx >= FIXTURES.length) return;
    const spec = FIXTURES[idx];
    const htmlPath = join(fixturesDir, spec.file);
    const fileUrl = pathToFileURL(htmlPath).href;
    const chromePng = join(outDir, `${spec.id}.chrome.png`);
    const auxPng = join(outDir, `${spec.id}.aux.png`);
    const auxReport = join(outDir, `${spec.id}.aux.json`);

    const [chromeShot, auxRun, journey] = await Promise.all([
      oracle.capturePage(fileUrl, 1280, 800, chromePng, 15_000),
      runAuxRender(auxBin, htmlPath, 1280, 800, auxPng, auxReport, 15_000),
      oracle.runPageJourney(fileUrl, 1280, 800, 15_000, spec.journeyScript),
    ]);

    let ssim = 0;
    let fidelity = 0;
    if (chromeShot.ok && auxRun.ok && existsSync(chromePng) && existsSync(auxPng)) {
      const cmp = compareImages(
        decodePng(readFileSync(auxPng)),
        decodePng(readFileSync(chromePng)),
        false,
      );
      ssim = Number(cmp.ssim.toFixed(4));
      fidelity =
        Math.round(
          (0.35 * cmp.ssim +
            0.25 * cmp.edgeSimilarity +
            0.20 * cmp.quadrantCoverageRatio +
            0.10 * cmp.colorHistogramSimilarity +
            0.10 * (1 - cmp.meanAbsError)) *
            1000,
        ) / 10;
    }

    let auxProbePassed = false;
    let auxProbeDetail = "awaiting --probe-interactions";
    const probe = auxRun.telemetry?.interactionProbe ?? null;
    if (probe !== null) {
      if (spec.id === "forms") {
        auxProbePassed = probe.formControlsUpdated > 0 && probe.clickedCount > 0 && probe.postInteractionErrors === 0;
      } else if (spec.id === "links") {
        auxProbePassed = probe.validLinkHrefs > 0 && probe.focusedCount > 0 && probe.postInteractionErrors === 0;
      } else if (spec.id === "focus") {
        auxProbePassed = probe.focusedCount > 0 && probe.postInteractionErrors === 0;
      } else if (spec.id === "scroll") {
        auxProbePassed = probe.scrollAfterY > probe.scrollStartY && probe.postInteractionErrors === 0;
      } else {
        auxProbePassed = probe.clickedCount > 0 && probe.postInteractionErrors === 0;
      }
      auxProbeDetail = `scroll=${probe.scrollAfterY}, focus=${probe.focusedCount}/${probe.focusableCount}, click=${probe.clickedCount}/${probe.clickableCount}, links=${probe.validLinkHrefs}/${probe.linkCount}, forms=${probe.formControlsUpdated}/${probe.formControlsProbed}, postErr=${probe.postInteractionErrors}`;
    }

    const passed = journey.ok && journey.value === spec.expectedMarker;
    results.push({
      id: spec.id,
      file: spec.file,
      chromeRenderOk: chromeShot.ok,
      chromeJourneyPassed: passed,
      chromeJourneyDetail: journey.value,
      auxRenderOk: auxRun.ok,
      auxElapsedMs: auxRun.elapsedMs,
      auxScriptsExecuted: auxRun.telemetry?.scriptsExecuted ?? 0,
      auxScriptErrors: auxRun.telemetry?.scriptErrors ?? 0,
      auxDisplayItems: auxRun.telemetry?.displayItems ?? 0,
      auxGlyphRuns: auxRun.telemetry?.glyphRuns ?? 0,
      auxFidelityScore: fidelity,
      auxSsim: ssim,
      auxProbePassed: auxProbePassed,
      auxInteractionReplayStatus:
        probe !== null
          ? `${auxProbePassed ? "probe-passed" : "probe-failed"} (${auxProbeDetail})`
          : auxRun.ok && (auxRun.telemetry?.scriptErrors ?? 1) === 0
            ? "initial-dom-ready-awaiting-probe-flag"
            : "blocked",
    });
    console.log(
      `[fixture ${idx + 1}/${FIXTURES.length}] ${spec.id}: chromeJourney=${passed} (${journey.value}) | auxOk=${auxRun.ok}, fidelity=${fidelity}, ssim=${ssim}`,
    );
    await runOne(idx + 1);
  };

  try {
    await runOne(0);
  } finally {
    await oracle.stop();
  }

  let evidencePath = join(
    repoRoot,
    "evidence/compat-lab/interaction-fixtures-baseline-2026-12-15.json",
  );
  const args = process.argv.slice(2);
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--out" && i + 1 < args.length) {
      evidencePath = resolve(args[++i]);
    }
  }
  const engineSha = (() => {
    try {
      return execFileSync("git", ["rev-parse", "HEAD"], {
        cwd: repoRoot,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      }).trim();
    } catch {
      return "unknown";
    }
  })();
  const report = {
    schema: "aux-engine/interaction-fixtures-report@1",
    generatedAt: new Date().toISOString(),
    engineSha,
    chromeVersion: chromeInfo.version,
    summary: {
      totalFixtures: results.length,
      chromeJourneysPassed: results.filter((r) => r.chromeJourneyPassed).length,
      auxInitialRenderOk: results.filter((r) => r.auxRenderOk).length,
      auxZeroScriptErrors: results.filter((r) => r.auxRenderOk && r.auxScriptErrors === 0).length,
      auxProbesPassed: results.filter((r) => r.auxProbePassed).length,
    },
    fixtures: results,
  };
  writeFileSync(evidencePath, `${JSON.stringify(report, null, 2)}\n`);
  console.log(`Saved ${evidencePath}`);
}

await main();
