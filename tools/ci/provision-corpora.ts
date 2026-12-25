// Provisions pinned upstream conformance corpora and reference oracle binaries.
//
// Spec: Aux Engine SPEC §24 (Conformance Suites, Differential Oracles).
//
// Reads corpus-pins.toml, clones or verifies each corpus at its exact pinned
// revision, verifies oracle binary presence or downloads pinned archives with
// SHA-256 digest verification, and emits deterministic JSON evidence. A
// corpus checkout whose HEAD does not match the pin is a hard failure:
// floating checkouts are never silently accepted.
//
// A corpus may nonetheless carry intentional local patches (a reference a
// shipping engine cannot match, an expectation the pinned revision never
// rebaselined). `corpus-local-patches.toml` declares every such path with its
// sha256 and a written reason: a dirty path that is undeclared, or declared at
// a different digest, still fails, so a slip is never absorbed silently.

import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { dirname, join, resolve } from "node:path";

interface LocalPatch {
  corpus: string;
  path: string;
  sha256: string;
  reason: string;
}

/** Declared patches plus the scratch prefixes a lane may drop debug files under. */
interface LocalPatchSet {
  patches: Map<string, LocalPatch>;
  scratch: string[];
}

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

interface BenchPin {
  name: string;
  suite: string;
  url: string;
  revision: string;
  digest: string;
  entry: string;
  purpose: string;
}

interface Pins {
  corpora: CorpusPin[];
  oracles: OraclePin[];
  benches: BenchPin[];
}

interface AppliedPatches {
  verdict: string | null;
  failure: string | null;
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

interface BenchEvidence {
  name: string;
  suite: string;
  revision: string;
  digest: string;
  path: string;
  status: "verified" | "cloned" | "failed";
  detail: string;
}

function parsePins(source: string): Pins {
  const corpora: CorpusPin[] = [];
  const oracles: OraclePin[] = [];
  const benches: BenchPin[] = [];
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
    } else if (section === "bench") {
      const name = block.get("name") ?? "";
      const suite = block.get("suite") ?? name;
      const url = block.get("url") ?? "";
      const revision = block.get("revision") ?? "";
      const digest = block.get("digest") ?? "";
      const entry = block.get("entry") ?? "";
      const purpose = block.get("purpose") ?? "";
      if (
        name.length === 0 ||
        url.length === 0 ||
        entry.length === 0 ||
        !/^[0-9a-f]{40}$/.test(revision) ||
        !/^[0-9a-f]{64}$/.test(digest)
      ) {
        throw new Error(`bench pin '${name}' missing url, entry, 40-hex revision, or 64-hex digest`);
      }
      benches.push({ name, suite, url, revision, digest, entry, purpose });
    }
    block.clear();
    inBlock = false;
  };

  for (const rawLine of source.split("\n")) {
    const line = rawLine.trim();
    if (line.length === 0 || line.startsWith("#")) continue;
    const tableMatch = /^\[([a-z0-9-]+)\.([a-z0-9-]+)\]$/.exec(line);
    if (tableMatch) {
      flush();
      section = tableMatch[1];
      block = new Map([["name", tableMatch[2]]]);
      inBlock = section === "corpus" || section === "oracle" || section === "bench";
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
  if (corpora.length === 0 && benches.length === 0) {
    throw new Error("corpus-pins.toml declares no corpora or benches");
  }
  return { corpora, oracles, benches };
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

/// Reads the declared local patches, keyed by corpus and repository-relative path,
/// plus the scratch prefixes a lane may drop debug files under.
function parseLocalPatches(path: string): LocalPatchSet {
  const patches = new Map<string, LocalPatch>();
  const scratch: string[] = [];
  if (!existsSync(path)) return { patches, scratch };
  const text = readFileSync(path, "utf8");
  const prefixes = /^ignored-prefixes = \[([^\]]*)\]$/m.exec(text);
  if (prefixes) {
    for (const raw of prefixes[1].split(",")) {
      const value = raw.trim().replace(/^"|"$/g, "");
      if (value.length > 0) scratch.push(value);
    }
  }
  for (const block of text.split("[[patch]]").slice(1)) {
    const field = (name: string): string => {
      const match = new RegExp(`^${name} = "([^"]*)"$`, "m").exec(block);
      return match ? match[1] : "";
    };
    const corpus = field("corpus");
    const relPath = field("path");
    const sha256 = field("sha256");
    const reason = field("reason");
    if (corpus === "" || relPath === "" || sha256 === "" || reason === "") {
      throw new Error(`incomplete local patch block for ${corpus || "?"}:${relPath || "?"}`);
    }
    patches.set(`${corpus}:${relPath}`, { corpus, path: relPath, sha256, reason });
  }
  return { patches, scratch };
}

/// Accepts a dirty corpus only when every dirty path is declared at its digest.
function verifyLocalPatches(
  pin: CorpusPin,
  target: string,
  statusOutput: string,
  patches: Map<string, LocalPatch>,
  scratch: string[],
): string | null {
  const dirty = statusOutput
    .split("\n")
    .map((line) => line.slice(3).trim())
    .filter((line) => line.length > 0);
  const accepted: string[] = [];
  for (const relPath of dirty) {
    if (scratch.some((prefix) => relPath.startsWith(prefix))) continue;
    const declared = patches.get(`${pin.name}:${relPath}`);
    if (!declared) return `undeclared local change: ${relPath}`;
    const actual = sha256File(join(target, relPath));
    if (actual !== declared.sha256) {
      return `declared local change drifted: ${relPath} (sha256 ${actual})`;
    }
    accepted.push(relPath);
  }
  return accepted.length === 0 ? "clean checkout" : `declared local patches: ${accepted.join(", ")}`;
}

function applyDeclaredPatches(
  pin: CorpusPin,
  target: string,
  patches: Map<string, LocalPatch>,
  payloadRoot: string,
): string | null {
  const declared = [...patches.values()].filter((patch) => patch.corpus === pin.name);
  for (const patch of declared) {
    const payload = join(payloadRoot, patch.corpus, patch.path);
    if (!existsSync(payload)) {
      return `declared local patch payload missing: ${patch.path}`;
    }
    if (sha256File(payload) !== patch.sha256) {
      return `declared local patch payload digest mismatch: ${patch.path}`;
    }
    const destination = join(target, patch.path);
    if (existsSync(destination) && sha256File(destination) === patch.sha256) continue;
    mkdirSync(dirname(destination), { recursive: true });
    writeFileSync(destination, readFileSync(payload));
  }
  return null;
}

function verifyAppliedPatches(
  pin: CorpusPin,
  target: string,
  patches: Map<string, LocalPatch>,
  scratch: string[],
): AppliedPatches {
  const changes = run("git", ["--no-optional-locks", "-C", target, "status", "--porcelain=v1", "--untracked-files=normal"]);
  if (changes.status !== 0) {
    return { verdict: null, failure: `cannot inspect corpus: ${changes.stderr.slice(0, 200)}` };
  }
  const verdict = verifyLocalPatches(pin, target, changes.stdout, patches, scratch);
  if (verdict !== null && (verdict.startsWith("undeclared local change") || verdict.startsWith("declared local change drifted"))) {
    return { verdict: null, failure: `corpus has ${verdict}` };
  }
  return { verdict, failure: null };
}

function provisionCorpus(
  pin: CorpusPin,
  root: string,
  verifyOnly: boolean,
  patches: Map<string, LocalPatch>,
  scratch: string[],
  payloadRoot: string,
): CorpusEvidence {
  const target = join(root, pin.name);
  if (existsSync(join(target, ".git"))) {
    const head = run("git", ["-C", target, "rev-parse", "HEAD"]);
    const revision = head.stdout.trim();
    const changes = run("git", ["--no-optional-locks", "-C", target, "status", "--porcelain=v1", "--untracked-files=normal"]);
    if (changes.status !== 0) {
      return { name: pin.name, revision, path: target, status: "failed", detail: `cannot inspect corpus: ${changes.stderr.slice(0, 200)}` };
    }
    const patchVerdict = verifyLocalPatches(pin, target, changes.stdout, patches, scratch);
    if (patchVerdict !== null && patchVerdict.startsWith("undeclared")) {
      return { name: pin.name, revision, path: target, status: "failed", detail: `corpus has ${patchVerdict}` };
    }
    if (patchVerdict !== null && patchVerdict.startsWith("declared local change drifted")) {
      return { name: pin.name, revision, path: target, status: "failed", detail: patchVerdict };
    }
    if (head.status === 0 && revision === pin.revision) {
      if (!verifyOnly && patchVerdict === "clean checkout") {
        const applyError = applyDeclaredPatches(pin, target, patches, payloadRoot);
        if (applyError !== null) {
          return { name: pin.name, revision, path: target, status: "failed", detail: applyError };
        }
        const applied = verifyAppliedPatches(pin, target, patches, scratch);
        if (applied.failure !== null) {
          return { name: pin.name, revision, path: target, status: "failed", detail: applied.failure };
        }
        return {
          name: pin.name,
          revision,
          path: target,
          status: "verified",
          detail: `pinned revision; ${applied.verdict ?? "clean checkout"}`,
        };
      }
      return {
        name: pin.name,
        revision,
        path: target,
        status: "verified",
        detail: `pinned revision; ${patchVerdict ?? "clean checkout"}`,
      };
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
    const applyError = applyDeclaredPatches(pin, target, patches, payloadRoot);
    if (applyError !== null) {
      return { name: pin.name, revision: confirm, path: target, status: "failed", detail: applyError };
    }
    const applied = verifyAppliedPatches(pin, target, patches, scratch);
    if (applied.failure !== null) {
      return { name: pin.name, revision: confirm, path: target, status: "failed", detail: applied.failure };
    }
    return {
      name: pin.name,
      revision: confirm,
      path: target,
      status: "cloned",
      detail: `re-pinned existing clone; ${applied.verdict ?? "clean checkout"}`,
    };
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
  const applyError = applyDeclaredPatches(pin, target, patches, payloadRoot);
  if (applyError !== null) {
    return { name: pin.name, revision: confirm, path: target, status: "failed", detail: applyError };
  }
  const applied = verifyAppliedPatches(pin, target, patches, scratch);
  if (applied.failure !== null) {
    return { name: pin.name, revision: confirm, path: target, status: "failed", detail: applied.failure };
  }
  return {
    name: pin.name,
    revision: confirm,
    path: target,
    status: "cloned",
    detail: `fresh pinned clone; ${applied.verdict ?? "clean checkout"}`,
  };
}

function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function sha256GitTree(target: string): string {
  const listing = spawnSync("git", ["-C", target, "ls-files", "-z"], {
    encoding: "buffer",
    maxBuffer: 64 * 1024 * 1024,
    timeout: 60_000,
  });
  if ((listing.status ?? 1) !== 0) {
    throw new Error(`git ls-files failed in ${target}`);
  }
  const files = listing.stdout
    .toString("utf8")
    .split("\0")
    .filter((entry) => entry.length > 0)
    .toSorted();
  const hasher = createHash("sha256");
  for (const rel of files) {
    const fileDigest = sha256File(join(target, rel));
    hasher.update(`${rel}\0${fileDigest}\n`);
  }
  return hasher.digest("hex");
}

function provisionBench(pin: BenchPin, root: string, verifyOnly: boolean): BenchEvidence {
  const target = join(root, "benches", pin.name);
  const verifyTree = (status: "verified" | "cloned"): BenchEvidence => {
    const head = run("git", ["-C", target, "rev-parse", "HEAD"]);
    const revision = head.stdout.trim();
    if (head.status !== 0 || revision !== pin.revision) {
      return {
        name: pin.name,
        suite: pin.suite,
        revision,
        digest: "",
        path: target,
        status: "failed",
        detail: `HEAD ${revision} does not match pin ${pin.revision}`,
      };
    }
    const changes = run("git", ["--no-optional-locks", "-C", target, "status", "--porcelain=v1", "--untracked-files=normal"]);
    if (changes.status !== 0 || changes.stdout.trim().length > 0) {
      return {
        name: pin.name,
        suite: pin.suite,
        revision,
        digest: "",
        path: target,
        status: "failed",
        detail: "bench checkout is dirty",
      };
    }
    const actualDigest = sha256GitTree(target);
    if (actualDigest !== pin.digest) {
      return {
        name: pin.name,
        suite: pin.suite,
        revision,
        digest: actualDigest,
        path: target,
        status: "failed",
        detail: `tree digest mismatch: expected ${pin.digest}, got ${actualDigest}`,
      };
    }
    if (!existsSync(join(target, pin.entry))) {
      return {
        name: pin.name,
        suite: pin.suite,
        revision,
        digest: actualDigest,
        path: target,
        status: "failed",
        detail: `entry missing: ${pin.entry}`,
      };
    }
    return {
      name: pin.name,
      suite: pin.suite,
      revision,
      digest: actualDigest,
      path: target,
      status,
      detail: `pinned revision and tree digest verified (${pin.entry})`,
    };
  };

  if (existsSync(join(target, ".git"))) {
    const current = run("git", ["-C", target, "rev-parse", "HEAD"]).stdout.trim();
    if (current === pin.revision || verifyOnly) {
      return verifyTree("verified");
    }
    const fetch = run("git", ["-C", target, "fetch", "--depth", "1", "origin", pin.revision]);
    if (fetch.status !== 0) {
      return { name: pin.name, suite: pin.suite, revision: current, digest: "", path: target, status: "failed", detail: `fetch failed: ${fetch.stderr.slice(0, 200)}` };
    }
    const checkout = run("git", ["-C", target, "checkout", "--detach", "FETCH_HEAD"]);
    if (checkout.status !== 0) {
      return { name: pin.name, suite: pin.suite, revision: current, digest: "", path: target, status: "failed", detail: `checkout failed: ${checkout.stderr.slice(0, 200)}` };
    }
    return verifyTree("cloned");
  }
  if (verifyOnly) {
    return { name: pin.name, suite: pin.suite, revision: "", digest: "", path: target, status: "failed", detail: "bench checkout absent in verify-only mode" };
  }
  mkdirSync(target, { recursive: true });
  run("git", ["-C", target, "init", "-q"]);
  run("git", ["-C", target, "remote", "add", "origin", pin.url]);
  const fetch = run("git", ["-C", target, "fetch", "--depth", "1", "origin", pin.revision]);
  if (fetch.status !== 0) {
    return { name: pin.name, suite: pin.suite, revision: "", digest: "", path: target, status: "failed", detail: `fetch failed: ${fetch.stderr.slice(0, 200)}` };
  }
  const checkout = run("git", ["-C", target, "checkout", "--detach", "FETCH_HEAD"]);
  if (checkout.status !== 0) {
    return { name: pin.name, suite: pin.suite, revision: "", digest: "", path: target, status: "failed", detail: `checkout failed: ${checkout.stderr.slice(0, 200)}` };
  }
  return verifyTree("cloned");
}

function provisionOracle(pin: OraclePin, root: string, verifyOnly: boolean): OracleEvidence {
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
    const verify = () => run("python3", ["-B", join(import.meta.dirname, "verify-oracle.py"), archivePath, expectedDigest]);
    if (existsSync(archivePath)) {
      const result = verify();
      if (result.status === 0) {
        return { name: pin.name, engine: pin.engine, status: "verified", detail: `verified archive and installed files for ${pin.version} at ${oracleDir}` };
      }
      if (verifyOnly) {
        return { name: pin.name, engine: pin.engine, status: "failed", detail: result.stderr.trim().slice(0, 240) };
      }
    } else if (verifyOnly) {
      return { name: pin.name, engine: pin.engine, status: "failed", detail: "oracle archive absent in verify-only mode" };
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
    const installed = verify();
    if (installed.status !== 0) {
      return { name: pin.name, engine: pin.engine, status: "failed", detail: installed.stderr.trim().slice(0, 240) };
    }
    return { name: pin.name, engine: pin.engine, status: "provisioned", detail: `downloaded ${pin.version} (${platformKey}), digest verified` };
  }
  return { name: pin.name, engine: pin.engine, status: "unavailable", detail: `provision mode '${pin.provision}' unknown` };
}

function main(): void {
  const args = process.argv.slice(2);
  const rootIndex = args.indexOf("--corpora-root");
  const outIndex = args.indexOf("--out");
  const verifyOnly = args.includes("--verify-only");
  const workspaceTests = args.includes("--workspace-tests");
  const test262Only = args.includes("--test262-only");
  const benchesOnly = args.includes("--benches-only");
  if ([workspaceTests, test262Only, benchesOnly].filter(Boolean).length > 1) {
    throw new Error("select one corpus group at a time");
  }
  if (rootIndex < 0 || outIndex < 0) {
    throw new Error("required: --corpora-root <dir> --out <report.json> [--workspace-tests | --test262-only | --benches-only] [--verify-only]");
  }
  const corporaRoot = resolve(args[rootIndex + 1]);
  const outPath = resolve(args[outIndex + 1]);
  const manifestPath = resolve("corpus-pins.toml");
  const pins = parsePins(readFileSync(manifestPath, "utf8"));
  const { patches: localPatches, scratch: scratchPrefixes } = parseLocalPatches(
    join(dirname(manifestPath), "corpus-local-patches.toml"),
  );
  if (workspaceTests || test262Only) {
    const names = test262Only ? ["test262"] : ["wpt", "html5lib-tests", "webref"];
    pins.corpora = names.map((name) => {
      const matches = pins.corpora.filter((pin) => pin.name === name);
      if (matches.length !== 1) throw new Error(`expected exactly one corpus pin for '${name}'`);
      return matches[0];
    });
    pins.oracles = [];
    pins.benches = [];
  } else if (benchesOnly) {
    pins.corpora = [];
    pins.oracles = [];
  }

  if (!verifyOnly) mkdirSync(corporaRoot, { recursive: true });
  const payloadRoot = join(dirname(manifestPath), "tools", "ci", "corpus-patches");
  const corpusEvidence = pins.corpora.map((pin) =>
    provisionCorpus(pin, corporaRoot, verifyOnly, localPatches, scratchPrefixes, payloadRoot),
  );
  for (const row of corpusEvidence) {
    if (row.status === "failed") console.error(`${row.name}: ${row.detail}`);
  }
  if (verifyOnly && corpusEvidence.some((row) => row.status === "failed")) {
    console.error("Provision the pinned corpora before verification. See README.md, Verify changes.");
  }
  const oracleEvidence = pins.oracles.map((pin) => provisionOracle(pin, corporaRoot, verifyOnly));
  for (const row of oracleEvidence) {
    if (row.status === "failed") console.error(`${row.name}: ${row.detail}`);
  }
  const benchEvidence = pins.benches.map((pin) => provisionBench(pin, corporaRoot, verifyOnly));
  for (const row of benchEvidence) {
    if (row.status === "failed") console.error(`bench:${row.name}: ${row.detail}`);
  }
  const failed = corpusEvidence.filter((row) => row.status === "failed").length
    + oracleEvidence.filter((row) => row.status === "failed").length
    + benchEvidence.filter((row) => row.status === "failed").length;

  const report = {
    schema: "aux-engine/corpus-provision@1",
    manifestSha256: sha256File(manifestPath),
    corpora: corpusEvidence,
    oracles: oracleEvidence,
    benches: benchEvidence,
    failures: failed,
  };
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, `${JSON.stringify(report, null, 2)}\n`);
  console.log(`provision-corpora: ${corpusEvidence.length} corpora, ${oracleEvidence.length} oracles, ${benchEvidence.length} benches, ${failed} failures`);
  if (failed > 0) process.exitCode = 1;
}

main();
