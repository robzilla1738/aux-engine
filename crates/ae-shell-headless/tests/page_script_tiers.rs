//! Guarding tests for forced page-script execution tiers and measured native
//! script time on the real render path.
//!
//! The fixture is a deterministic local HTML page with a hot numeric loop
//! (loop OSR), a helper function called from a call-containing loop (guarded
//! function regions), and a string operand that must deopt the helper's guard
//! and resume in Tier 0. All four tiers must render byte-identical pages while
//! reporting the actual tier and measured native/interpreted script time.

use std::process::Command;

use ae_base::phase_trace::Phase;
use ae_runtime::{ScriptTier, host_can_publish_native};
use ae_shell_headless::render::{RenderOptions, render_html};

type TestError = Box<dyn std::error::Error>;

const TIER_FIXTURE: &str = r#"<!doctype html>
<html><body style="margin:0">
<div id="out">pending</div>
<script>
function sum(n) {
  var i = 0;
  var s = 0;
  while (i < n) {
    s = s + i;
    i = i + 1;
  }
  return s;
}
function addOne(x) { return x + 1; }
var total = sum(1200);
var acc = 0;
for (var k = 0; k < 120; k = k + 1) {
  acc = acc + addOne(k);
}
var fallback = addOne('a') + addOne(40);
document.getElementById('out').textContent =
  'result=' + total + ':' + acc + ':' + fallback;
</script>
</body></html>"#;

const REFUSED_LOOP_FIXTURE: &str = r#"<!doctype html>
<html><body style="margin:0">
<div id="out">pending</div>
<script>
var acc = 0;
for (var i = 0; i < 50; i = i + 1) {
  acc = acc + Math.max(i, 1);
}
document.getElementById('out').textContent = 'acc=' + acc;
</script>
</body></html>"#;

fn options(tier: ScriptTier) -> RenderOptions {
    let mut options = RenderOptions::new(360.0);
    options.script_tier = tier;
    options
}

fn assert_script_fields(json: &str) -> Result<(), String> {
    for field in [
        "\"script_native_pct\":",
        "\"script_native_ns\":",
        "\"script_interp_ns\":",
        "\"script_native_calls\":",
        "\"script_native_loop_calls\":",
        "\"script_native_region_calls\":",
        "\"script_interpreted_steps\":",
        "\"script_tier\":",
    ] {
        if !json.contains(field) {
            return Err(format!("missing {field} in phase trace: {json}"));
        }
    }
    Ok(())
}

#[test]
fn forced_tiers_reach_native_page_scripts_and_render_identically() -> Result<(), TestError> {
    assert_eq!(ScriptTier::default(), ScriptTier::Tier0Interpreter);
    assert_eq!(
        RenderOptions::default().script_tier,
        ScriptTier::Tier0Interpreter
    );

    let mut baseline_png: Option<Vec<u8>> = None;
    for tier in ScriptTier::ALL {
        let page = render_html(TIER_FIXTURE, &options(tier))?;
        let trace = &page.phase_trace;
        assert!(
            trace.phase_count(Phase::ScriptRun) > 0,
            "{tier}: script_run phase missing"
        );
        assert!(
            trace.phase_total_ns(Phase::ScriptRun) > 0,
            "{tier}: script_run phase has zero duration"
        );
        assert_eq!(trace.script_tier.as_deref(), Some(tier.label()));
        let json = trace.to_json();
        assert_script_fields(&json)?;
        assert!(
            json.contains(&format!("\"script_tier\":\"{}\"", tier.label())),
            "{tier}: trace tier label missing: {json}"
        );
        assert!(
            trace.script_interpreted_steps > 0,
            "{tier}: interpreter never dispatched an instruction"
        );
        assert!(
            trace.script_interp_ns > 0,
            "{tier}: interpreted/non-native script time was not measured"
        );
        assert!(trace.script_native_pct() <= 100.0, "{tier}");
        assert_eq!(
            trace.script_native_calls,
            trace
                .script_native_loop_calls
                .saturating_add(trace.script_native_region_calls),
            "{tier}: native calls must be the loop/region breakdown"
        );
        if tier == ScriptTier::Tier0Interpreter {
            assert_eq!(trace.script_native_ns, 0, "{tier}");
            assert_eq!(trace.script_native_calls, 0, "{tier}");
            assert_eq!(trace.script_native_loop_calls, 0, "{tier}");
            assert_eq!(trace.script_native_region_calls, 0, "{tier}");
            assert_eq!(trace.script_native_pct_hundredths(), 0, "{tier}");
            assert!(
                json.contains("\"script_native_pct\":0.00"),
                "{tier}: zero native percentage not emitted: {json}"
            );
        } else if !host_can_publish_native() {
            // Honest boundary: no W^X JIT publication on this host, so a
            // forced higher tier executes the interpreter and reports zero.
            assert_eq!(trace.script_native_calls, 0, "{tier}");
            assert_eq!(trace.script_native_ns, 0, "{tier}");
        } else {
            assert!(
                trace.script_native_ns > 0,
                "{tier}: eligible hot page loop/function did not execute native code: {trace:?}"
            );
            assert!(
                trace.script_native_loop_calls > 0,
                "{tier}: hot numeric loop did not reach loop OSR"
            );
            assert!(
                trace.script_native_region_calls > 0,
                "{tier}: eligible helper did not reach a guarded region"
            );
            assert!(
                trace.script_native_pct_hundredths() > 0,
                "{tier}: native percentage was not positive"
            );
            let expected_pct = format!(
                "\"script_native_pct\":{}.{:02}",
                trace.script_native_pct_hundredths() / 100,
                trace.script_native_pct_hundredths() % 100
            );
            assert!(
                json.contains(&expected_pct),
                "{tier}: {expected_pct} missing"
            );
        }

        match &baseline_png {
            None => baseline_png = Some(page.png.clone()),
            Some(expected) => assert_eq!(
                &page.png, expected,
                "{tier}: rendered pixels differ from Tier 0 reference"
            ),
        }
    }
    Ok(())
}

#[test]
fn refused_loop_shape_stays_interpreted_in_every_tier() -> Result<(), TestError> {
    let mut baseline_png: Option<Vec<u8>> = None;
    for tier in ScriptTier::ALL {
        let page = render_html(REFUSED_LOOP_FIXTURE, &options(tier))?;
        let trace = &page.phase_trace;
        assert_eq!(trace.script_tier.as_deref(), Some(tier.label()));
        assert_eq!(
            trace.script_native_loop_calls, 0,
            "{tier}: a call-containing loop was claimed as native OSR"
        );
        if tier == ScriptTier::Tier0Interpreter || !host_can_publish_native() {
            assert_eq!(trace.script_native_calls, 0, "{tier}");
        }
        match &baseline_png {
            None => baseline_png = Some(page.png.clone()),
            Some(expected) => assert_eq!(
                &page.png, expected,
                "{tier}: refused-loop fixture differs from Tier 0 reference"
            ),
        }
    }
    Ok(())
}

#[test]
fn cli_forces_tier_and_emits_native_script_receipt_fields() -> Result<(), TestError> {
    let temp = std::env::temp_dir();
    let id = std::process::id();
    let input = temp.join(format!("ae-tier-{id}.html"));
    let output = temp.join(format!("ae-tier-{id}.png"));
    let trace_path = temp.join(format!("ae-tier-{id}.trace.json"));
    let report_path = temp.join(format!("ae-tier-{id}.report.json"));
    std::fs::write(&input, TIER_FIXTURE)?;
    let status = Command::new(env!("CARGO_BIN_EXE_ae-shell-headless"))
        .arg("render")
        .arg(&input)
        .arg(&output)
        .arg("--width")
        .arg("200")
        .arg("--height")
        .arg("120")
        .arg("--js-tier")
        .arg("2")
        .arg("--trace")
        .arg(&trace_path)
        .arg("--report")
        .arg(&report_path)
        .output()?;
    let trace_json = std::fs::read_to_string(&trace_path).unwrap_or_default();
    let report_json = std::fs::read_to_string(&report_path).unwrap_or_default();
    let _ = std::fs::remove_file(&input);
    let _ = std::fs::remove_file(&output);
    let _ = std::fs::remove_file(&trace_path);
    let _ = std::fs::remove_file(&report_path);
    assert!(
        status.status.success(),
        "render failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert_script_fields(&trace_json)?;
    assert!(
        trace_json.contains("\"script_tier\":\"tier2-fast-optimizing-jit\""),
        "{trace_json}"
    );
    assert!(
        trace_json.contains("\"script_native_loop_calls\":"),
        "{trace_json}"
    );
    assert!(
        report_json.contains("\"script_tier\":\"tier2-fast-optimizing-jit\""),
        "{report_json}"
    );
    assert!(
        report_json.contains("\"script_native_pct\":"),
        "{report_json}"
    );
    assert!(
        report_json.contains("\"script_native_ns\":"),
        "{report_json}"
    );
    Ok(())
}
