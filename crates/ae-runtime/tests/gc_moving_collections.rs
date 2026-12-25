#![forbid(unsafe_code)]

//! A page script keeps its values while the collector runs between and inside its
//! tasks: every collection step that moves cells rewrites the stack's roots.
//!
//! Spec: SPEC.md §9 (precise rooting at safepoints, opportunistic evacuation).

use std::error::Error;

use ae_gc::GcConfig;
use ae_runtime::WindowProxy;

type TestResult = Result<(), Box<dyn Error>>;

/// Old objects thinned out to leave sparse blocks, then tasks that hold some of them
/// in the locals of a deep recursion while allocating, and look others up by
/// identity in a `Map`.
const PAGE_SCRIPT: &str = r"
var COUNT = 12000, STRIDE = 16, DEPTH = 60, TURNS = 12;
var keep = [], byObject = new Map(), ring = [], turn = 0, failures = [];
for (var i = 0; i < COUNT; i++) keep.push({ id: i });
for (var i = 0; i < COUNT; i += STRIDE) byObject.set(keep[i], i);

function churn(count) {
  for (var k = 0; k < count; k++) ring[k % 8000] = { x: k };
}

function descend(i, end) {
  var held = keep[i * STRIDE];
  if (i < end) descend(i + 1, end); else churn(12000);
  if (held.id !== i * STRIDE) failures.push('local ' + i * STRIDE + ' reads ' + held.id);
}

function tick() {
  var start = (turn % 4) * 150;
  churn(12000);
  descend(start, start + DEPTH);
  for (var i = start; i < start + DEPTH; i++) {
    var found = byObject.get(keep[i * STRIDE]);
    if (found !== i * STRIDE) failures.push('map key ' + i * STRIDE + ' finds ' + found);
  }
  if (++turn < TURNS && failures.length === 0) setTimeout(tick, 0);
}

setTimeout(function () {
  for (var i = 0; i < COUNT; i++) if (i % STRIDE) keep[i] = null;
  setTimeout(tick, 0);
}, 0);
";

#[test]
fn page_script_values_survive_collections_between_and_inside_tasks() -> TestResult {
    // A small nursery, so every task scavenges several times.
    let mut window = WindowProxy::with_config(GcConfig {
        reserved_bytes: 1 << 30,
        nursery_semi_space_bytes: 1 << 20,
        ..GcConfig::default()
    })?;
    window.eval(PAGE_SCRIPT)?;
    let mut now = 0;
    while let Some(deadline) = window.next_timer_deadline()? {
        now = deadline.max(now);
        let pumped = window.run_due_timers(now)?;
        assert!(pumped.errors.is_empty(), "{:?}", pumped.errors);
    }
    let outcome =
        window.eval("failures.length ? failures.slice(0, 4).join('; ') : 'turns ' + turn")?;
    assert_eq!(outcome.value, "turns 12");
    let stats = window.gc_stats();
    assert!(
        stats.immix_evacuated_blocks_total > 0 && stats.minor_collections > 12,
        "the run must compact old space and scavenge inside tasks: {stats:?}"
    );
    Ok(())
}
