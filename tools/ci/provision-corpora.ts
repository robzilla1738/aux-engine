// Provisions pinned upstream conformance corpora and reference oracle binaries.
//
// Spec: Aux Engine SPEC §24 (Conformance Suites, Differential Oracles).
//
// Reads corpus-pins.toml, clones or verifies each corpus at its exact pinned
// revision, verifies oracle binary presence or downloads pinned archives with
// SHA-256 digest verification, and emits deterministic JSON evidence. A
// corpus checkout whose HEAD does not match the pin is a hard failure:
// floating checkouts are never silently accepted.

import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { join, resolve } from "node:path";

interface CorpusPin {
  name: string;
  url: string;
  revision: string;
  purpose: string;
}

interface OraclePin {
  name: string;
  engine: string;
  kind: string;
  provision: string;
  version: string;
  darwinPath: string;
  urls: Record<string, string>;
  digests: Record<string, string>;
  purpose: string;
}

interface Pins {
  corpora: CorpusPin[];
  oracles: OraclePin[];
}

interface CorpusEvidence {
  name: string;
  revision: string;
  path: string;
  status: "verified" | "cloned" | "failed";
  detail: string;
}

interface OracleEvidence {
  name: string;
  engine: string;
  status: "verified" | "provisioned" | "unavailable" | "failed";
  detail: string;
}

function parsePins(source: string): Pins {
  const corpora: CorpusPin[] = [];
  const oracles: OraclePin[] = [];
  let section = "";
  let block = new Map<string, string>();
  let inBlock = false;

  const flush = (): void => {
    if (!inBlock) return;
    if (section === "corpus") {
      const name = block.get("name") ?? "";
      const url = block.get("url") ?? "";
      const revision = block.get("revision") ?? "";
      const purpose = block.get("purpose") ?? "";
      if (name.length === 0 || url.length === 0 || !/^[0-9a-f]{40}$/.test(revision)) {
        throw new Error(`corpus pin '${name}' missing url or 40-hex revision`);
      }
      corpora.push({ name, url, revision, purpose });
    } else if (section === "oracle") {
      const name = block.get("name") ?? "";
      const engine = block.get("engine") ?? "";
      const kind = block.get("kind") ?? "";
      const provision = block.get("provision") ?? "";
      const version = block.get("version") ?? "";
      const darwinPath = block.get("darwin-path") ?? "";
      const purpose = block.get("purpose") ?? "";
      if (name.length === 0 || engine.length === 0 || provision.length === 0) {
        throw new Error(`oracle pin '${name}' missing engine or provision`);
      }
      const urls: Record<string, string> = {};
      const digests: Record<string, string> = {};
      for (const [key, value] of block.entries()) {
        if (key.startsWith("url-")) urls[key.slice(4)] = value;
        if (key.startsWith("sha256-")) digests[key.slice(7)] = value;
      }
      oracles.push({ name, engine, kind, provision, version, darwinPath, urls, digests, purpose });
    }
    block.clear();
    inBlock = false;
  };

  for (const rawLine of source.split("\n")) {
    const line = rawLine.trim();
    if (line.length === 0 || line.startsWith("#")) continue;
    const tableMatch = /^\[(corpus|oracle)\.([a-z0-9-]+)\]$/.exec(line);
    if (tableMatch) {
      flush();
      section = tableMatch[1];
      block = new Map([["name", tableMatch[2]]]);
      inBlock = true;
      continue;
    }
    if (!inBlock) continue;
    const eq = line.indexOf("=");
    if (eq < 0) continue;
    const key = line.slice(0, eq).trim();
    const value = line.slice(eq + 1).trim().replace(/^"|"$/g, "");
    block.set(key, value);
  }
  flush();
  if (corpora.length === 0) throw new Error("corpus-pins.toml declares no corpora");
  return { corpora, oracles };
}

interface CommandResult {
  status: number;
  stdout: string;
  stderr: string;
}

function run(cmd: string, args: string[], cwd?: string): CommandResult {
  const result = spawnSync(cmd, args, {
    cwd,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    timeout: 600_000,
  });
  return {
    status: result.status ?? 1,
    stdout: (result.stdout ?? "").toString(),
    stderr: (result.stderr ?? "").toString(),
  };
}

function provisionCorpus(pin: CorpusPin, root: string, verifyOnly: boolean): CorpusEvidence {
  const target = join(root, pin.name);
  if (existsSync(join(target, ".git"))) {
    const head = run("git", ["-C", target, "rev-parse", "HEAD"]);
    const revision = head.stdout.trim();
    if (head.status === 0 && revision === pin.revision) {
      return { name: pin.name, revision, path: target, status: "verified", detail: "HEAD matches pin" };
    }
    if (verifyOnly) {
      return {
        name: pin.name,
        revision,
        path: target,
        status: "failed",
        detail: `HEAD ${revision} does not match pin ${pin.revision}`,
      };
    }
    // Re-pin the existing clone exactly: fetch the pinned revision and check it out.
    const fetch = run("git", ["-C", target, "fetch", "--depth", "1", "origin", pin.revision]);
    if (fetch.status !== 0) {
      return { name: pin.name, revision, path: target, status: "failed", detail: `fetch failed: ${fetch.stderr.slice(0, 200)}` };
    }
    const checkout = run("git", ["-C", target, "checkout", "--detach", "FETCH_HEAD"]);
    if (checkout.status !== 0) {
      return { name: pin.name, revision, path: target, status: "failed", detail: `checkout failed: ${checkout.stderr.slice(0, 200)}` };
    }
    const confirm = run("git", ["-C", target, "rev-parse", "HEAD"]).stdout.trim();
    if (confirm !== pin.revision) {
      return { name: pin.name, revision: confirm, path: target, status: "failed", detail: "post-checkout HEAD mismatch" };
    }
    return { name: pin.name, revision: confirm, path: target, status: "cloned", detail: "re-pinned existing clone" };
  }
  if (verifyOnly) {
    return { name: pin.name, revision: "", path: target, status: "failed", detail: "checkout absent in verify-only mode" };
  }
  mkdirSync(target, { recursive: true });
  run("git", ["-C", target, "init", "-q"]);
  run("git", ["-C", target, "remote", "add", "origin", pin.url]);
  const fetch = run("git", ["-C", target, "fetch", "--depth", "1", "origin", pin.revision]);
  if (fetch.status !== 0) {
    return { name: pin.name, revision: "", path: target, status: "failed", detail: `fetch failed: ${fetch.stderr.slice(0, 200)}` };
  }
  const checkout = run("git", ["-C", target, "checkout", "--detach", "FETCH_HEAD"]);
  if (checkout.status !== 0) {
    return { name: pin.name, revision: "", path: target, status: "failed", detail: `checkout failed: ${checkout.stderr.slice(0, 200)}` };
  }
  const confirm = run("git", ["-C", target, "rev-parse", "HEAD"]).stdout.trim();
  if (confirm !== pin.revision) {
    return { name: pin.name, revision: confirm, path: target, status: "failed", detail: "post-clone HEAD mismatch" };
  }
  return { name: pin.name, revision: confirm, path: target, status: "cloned", detail: "fresh pinned clone" };
}

function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function provisionOracle(pin: OraclePin, root: string): OracleEvidence {
  if (pin.provision === "system") {
    if (pin.darwinPath.length > 0 && process.platform === "darwin" && existsSync(pin.darwinPath)) {
      const probe = spawnSync(pin.darwinPath, ["--help"], { encoding: "utf8", timeout: 10_000 });
      const output = `${probe.stdout ?? ""}${probe.stderr ?? ""}`;
      if (!output.includes("jsc")) {
        return { name: pin.name, engine: pin.engine, status: "failed", detail: "system jsc probe output unrecognized" };
      }
      return { name: pin.name, engine: pin.engine, status: "verified", detail: `system binary at ${pin.darwinPath}` };
    }
    return { name: pin.name, engine: pin.engine, status: "unavailable", detail: "system oracle absent on this platform" };
  }
  if (pin.provision === "ci-toolchain") {
    const probe = run("node", ["-e", "process.stdout.write(process.versions.v8 ?? '')"]);
    if (probe.status === 0 && probe.stdout.trim().length > 0) {
      return { name: pin.name, engine: pin.engine, status: "verified", detail: `node v8 ${probe.stdout.trim()}` };
    }
    return { name: pin.name, engine: pin.engine, status: "failed", detail: "node toolchain probe failed" };
  }
  if (pin.provision === "download") {
    const platformKey = process.platform === "darwin" && process.arch === "arm64"
      ? "darwin-arm64"
      : process.platform === "linux" && process.arch === "x64"
        ? "linux-x64"
        : process.platform === "linux" && process.arch === "arm64"
          ? "linux-arm64"
          : "";
    if (platformKey.length === 0) {
      return { name: pin.name, engine: pin.engine, status: "unavailable", detail: `no pin for ${process.platform}/${process.arch}` };
    }
    const url = pin.urls[platformKey] ?? "";
    const expectedDigest = pin.digests[platformKey] ?? "";
    if (url.length === 0 || !/^[0-9a-f]{64}$/.test(expectedDigest)) {
      return { name: pin.name, engine: pin.engine, status: "unavailable", detail: `pin incomplete for ${platformKey}` };
    }
    const oracleDir = join(root, "oracles", pin.name, pin.version);
    const archivePath = join(oracleDir, "download.zip");
    const markerPath = join(oracleDir, "digest.txt");
    if (existsSync(markerPath) && readFileSync(markerPath, "utf8").trim() === expectedDigest) {
      return { name: pin.name, engine: pin.engine, status: "verified", detail: `provisioned ${pin.version} at ${oracleDir}` };
    }
    mkdirSync(oracleDir, { recursive: true });
    const download = run("curl", ["-sL", "--fail", "-o", archivePath, url]);
    if (download.status !== 0) {
      return { name: pin.name, engine: pin.engine, status: "failed", detail: `download failed: ${download.stderr.slice(0, 160)}` };
    }
    const actualDigest = sha256File(archivePath);
    if (actualDigest !== expectedDigest) {
      return { name: pin.name, engine: pin.engine, status: "failed", detail: `sha256 mismatch: got ${actualDigest.slice(0, 24)}...` };
    }
    const unzip = process.platform === "darwin"
      ? run("ditto", ["-x", "-k", archivePath, oracleDir])
      : run("unzip", ["-q", "-o", archivePath, "-d", oracleDir]);
    if (unzip.status !== 0) {
      return { name: pin.name, engine: pin.engine, status: "failed", detail: "archive extraction failed" };
    }
    writeFileSync(markerPath, `${expectedDigest}\n`);
    return { name: pin.name, engine: pin.engine, status: "provisioned", detail: `downloaded ${pin.version} (${platformKey}), digest verified` };
  }
  return { name: pin.name, engine: pin.engine, status: "unavailable", detail: `provision mode '${pin.provision}' unknown` };
}

function main(): void {
  const args = process.argv.slice(2);
  const rootIndex = args.indexOf("--corpora-root");
  const outIndex = args.indexOf("--out");
  const verifyOnly = args.includes("--verify-only");
  if (rootIndex < 0 || outIndex < 0) {
    throw new Error("required: --corpora-root <dir> --out <report.json> [--verify-only]");
  }
  const corporaRoot = resolve(args[rootIndex + 1]);
  const outPath = resolve(args[outIndex + 1]);
  const manifestPath = resolve("corpus-pins.toml");
  const pins = parsePins(readFileSync(manifestPath, "utf8"));

  mkdirSync(corporaRoot, { recursive: true });
  const corpusEvidence = pins.corpora.map((pin) => provisionCorpus(pin, corporaRoot, verifyOnly));
  const oracleEvidence = pins.oracles.map((pin) => provisionOracle(pin, corporaRoot));
  const failed = corpusEvidence.filter((row) => row.status === "failed").length
    + oracleEvidence.filter((row) => row.status === "failed").length;

  const report = {
    schema: "aux-engine/corpus-provision@1",
    manifestSha256: sha256File(manifestPath),
    corpora: corpusEvidence,
    oracles: oracleEvidence,
    failures: failed,
  };
  writeFileSync(outPath, `${JSON.stringify(report, null, 2)}\n`);
  console.log(`provision-corpora: ${corpusEvidence.length} corpora, ${oracleEvidence.length} oracles, ${failed} failures`);
  if (failed > 0) process.exitCode = 1;
}

main();
