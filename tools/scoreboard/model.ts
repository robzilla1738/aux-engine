// Domain types for the Moonshot 05 scoreboard generator.
//
// The scoreboard is a deterministic projection of real evidence receipts. It
// never invents a pass for a gate without a receipt, keeps any missing or
// mismatched engine SHA explicit, and ranks failures by blocked tests and sites.

export const SCOREBOARD_SCHEMA = "aux-engine/moonshot05-scoreboard/1";
export const RECEIPT_SCHEMA = "aux-engine/moonshot05-receipt/1";
export const RECEIPT_V2_SCHEMA = "aux-engine/receipt/2";
export const VERIFY_RECEIPT_SCHEMA = "aux-engine/verify-receipt/1";

export type GateStatus =
  | "pass"
  | "fail"
  | "unrun"
  | "stale"
  | "inconclusive"
  | "unmeasured"
  | "pending";
export type TipMatch = "match" | "ancestor-clean" | "mismatch" | "missing" | "unmeasured";
export type VerificationState = "verified" | "stale" | "missing" | "mismatched" | "rejected";

export type GateCategory =
  | "ci"
  | "conformance"
  | "benchmark"
  | "performance"
  | "corpus"
  | "security";

export type MetricSection =
  | "conformance"
  | "benchmarks"
  | "pageLoad"
  | "performance"
  | "ci";

export type MetricDirection = "higher-is-better" | "lower-is-better" | "informational";

export type ObservationKind =
  | "reftest"
  | "test262"
  | "wpt-idlharness"
  | "wpt-dom"
  | "wpt-rows"
  | "compat-lab"
  | "native-journey"
  | "interaction-fixtures"
  | "perf-lab"
  | "perf-rss"
  | "verify-log"
  | "verify-receipt"
  | "moonshot-receipt"
  | "receipt-v2";

export interface ConformanceCounts {
  passed: number;
  failed: number;
  errors: number;
  skipped: number;
  unrun: number;
  manual: number;
  total: number;
}

export interface DataPoint {
  id: string;
  label: string;
  value: number;
  unit: string;
  direction: MetricDirection;
  section: MetricSection;
}

export interface FailureCandidate {
  id: string;
  detail: string;
  testsBlocked: number;
  sitesBlocked: number;
  priority: boolean;
  owner: string;
}

export interface ReceiptCheck {
  id: string;
  status: GateStatus;
  detail: string;
}

export interface ReftestCase {
  name: string;
  status: string;
  threshold: number;
  pixelBudget: number;
  differingPixels: number;
  maxChannelDelta: number;
  actualNonBackgroundPixels: number;
  expectedNonBackgroundPixels: number;
  actualHash: string;
  expectedHash: string;
  actualScriptsExecuted: number;
  expectedScriptsExecuted: number;
  actualScriptErrors: number;
  expectedScriptErrors: number;
  actualUnsupportedSvgElements: number;
  expectedUnsupportedSvgElements: number;
  actualSize: string;
  expectedSize: string;
}

export interface ReftestReceiptData {
  suite: string;
  policy: string;
  viewport: string;
  cases: ReftestCase[];
}

export interface Test262ReceiptData {
  tier: string;
  caseStates: Map<string, string>;
}

export interface SubtestCaseState {
  status: string;
  message: string;
}

export interface SubtestReceiptData {
  cases: Map<string, SubtestCaseState>;
}

export interface ReceiptObservation {
  path: string;
  sha256: string;
  kind: ObservationKind;
  schema: string;
  gateId: string;
  title: string;
  category: GateCategory;
  status: GateStatus;
  engineSha: string;
  recordedAt: string;
  summary: string;
  counts: ConformanceCounts | null;
  numbers: DataPoint[];
  failures: FailureCandidate[];
  checks: ReceiptCheck[];
  reftest: ReftestReceiptData | null;
  test262: Test262ReceiptData | null;
  subtests: SubtestReceiptData | null;
  baselinePath: string;
  isMoonshotReceipt: boolean;
  isReceiptV2: boolean;
  stale: boolean;
  reconciliationErrors: string[];
  executed: number | null;
  selectionKind: "full" | "subset" | null;
  aaInconclusive: boolean;
  estimateInconclusive: boolean;
  explicitUnrun: boolean;
}

export interface LoadOptions {
  repoRoot: string;
  tipSha: string;
  baseRef: string;
}

export interface LoadedInputs {
  repoRoot?: string;
  observations: ReceiptObservation[];
  baselineObservations: ReceiptObservation[];
  baselinePaths: string[];
  parseErrors: string[];
}

export interface GateResult {
  id: string;
  title: string;
  category: GateCategory;
  status: GateStatus;
  specRow: string | null;
  required: boolean;
  tipMatch: TipMatch;
  verification: VerificationState;
  stale: boolean;
  hasNegativeControl: boolean;
  reconciliationErrors: string[];
  engineTipSha: string;
  receiptEngineSha: string | null;
  receiptPath: string | null;
  receiptSha256: string | null;
  recordedAt: string | null;
  counts: ConformanceCounts | null;
  numbers: DataPoint[];
  summary: string;
  checks: ReceiptCheck[];
  subgateIds: string[];
}

export interface RegressionEntry {
  id: string;
  gateId: string;
  kind: string;
  subject: string;
  detail: string;
  previous: string;
  current: string;
  baselinePath: string;
  currentPath: string;
}

export interface RankedFailure extends FailureCandidate {
  rank: number;
  gateId: string;
}

export interface MetricRow extends DataPoint {
  gateId: string;
  receiptPath: string;
  engineSha: string;
  status: GateStatus;
}

export interface ReceiptSummary {
  path: string;
  sha256: string;
  kind: ObservationKind;
  schema: string;
  gateId: string;
  engineSha: string;
  recordedAt: string;
  status: GateStatus;
  stale: boolean;
  reconciliationErrorCount: number;
  baselinePath: string;
}

export interface GateCounts {
  pass: number;
  fail: number;
  unrun: number;
  stale: number;
  inconclusive: number;
  unmeasured: number;
  pending: number;
}

export interface TipSummary {
  match: number;
  ancestorClean: number;
  mismatch: number;
  missing: number;
  unmeasured: number;
}

export interface ScoreboardMetrics {
  conformance: MetricRow[];
  benchmarks: MetricRow[];
  pageLoad: MetricRow[];
  performance: MetricRow[];
  ci: MetricRow[];
}

export interface ScoreboardSummary {
  gateCounts: GateCounts;
  tipSummary: TipSummary;
  regressionCount: number;
  failureCount: number;
  receiptCount: number;
  parseErrorCount: number;
}

export interface ScoreboardDashboard {
  schema: typeof SCOREBOARD_SCHEMA;
  generator: string;
  generatorVersion: number;
  engineTipSha: string;
  engineTipSource: string;
  baselineRef: string;
  summary: ScoreboardSummary;
  gates: GateResult[];
  regressions: RegressionEntry[];
  failureQueue: RankedFailure[];
  metrics: ScoreboardMetrics;
  receipts: ReceiptSummary[];
  parseErrors: string[];
}

export const STATUS_TIP_NOTE =
  "Verdicts are computed from receipts, never copied from runner labels. Pass requires aux-engine/receipt/2, a clean SHA matching the tip or an ancestor with unchanged gate inputs, selection.kind=full, skip=unrun=manual=0, and reconciled sums/diagnostics. Legacy, unstamped, or outdated passing receipts are marked stale; unrun, inconclusive, fail, and unmeasured remain separate states.";

export function emptyCounts(): ConformanceCounts {
  return { passed: 0, failed: 0, errors: 0, skipped: 0, unrun: 0, manual: 0, total: 0 };
}

export function isGateStatus(value: string): value is GateStatus {
  return (
    value === "pass" ||
    value === "fail" ||
    value === "unrun" ||
    value === "stale" ||
    value === "inconclusive" ||
    value === "unmeasured" ||
    value === "pending"
  );
}

export function isMetricSection(value: string): value is MetricSection {
  return (
    value === "conformance" ||
    value === "benchmarks" ||
    value === "pageLoad" ||
    value === "performance" ||
    value === "ci"
  );
}

export function isMetricDirection(value: string): value is MetricDirection {
  return (
    value === "higher-is-better" ||
    value === "lower-is-better" ||
    value === "informational"
  );
}

export function isGateCategory(value: string): value is GateCategory {
  return (
    value === "ci" ||
    value === "conformance" ||
    value === "benchmark" ||
    value === "performance" ||
    value === "corpus" ||
    value === "security"
  );
}
