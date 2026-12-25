//! SMIL timing events and rendering-work state on the document timeline.
//!
//! Spec: SMIL Animation §3.6.8 and SVG 2 `SVGSVGElement`.

use std::fmt::Write as _;

use ae_runtime::WindowProxy;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn window_with(body: &str, listener: &str) -> Result<WindowProxy, Box<dyn std::error::Error>> {
    let mut window = WindowProxy::new()?;
    window.install_dom()?;
    window.set_document_html(&format!(
        "<!doctype html><body style=\"margin:0\">{body}</body>"
    ))?;
    window.eval(listener)?;
    Ok(window)
}

fn int(window: &mut WindowProxy, expression: &str) -> Result<u64, Box<dyn std::error::Error>> {
    Ok(window.eval(expression)?.value.parse()?)
}

#[test]
fn indefinite_repeats_continue_past_64_events_and_frames() -> TestResult {
    let mut window = window_with(
        r#"<svg width="20" height="10"><rect width="5" height="5" fill="green">
        <animate id="a" attributeName="x" dur="10ms" repeatCount="indefinite"
          from="0" to="10"/></rect></svg>"#,
        "window.repeats = 0; document.getElementById('a').addEventListener('repeatEvent', function () { window.repeats += 1; });",
    )?;
    window.pump_animation_frames()?;
    assert!(
        window.has_pending_rendering_work(),
        "a running SMIL animation keeps rendering work pending"
    );
    for _ in 0..220 {
        window.pump_animation_frames()?;
    }
    let repeats = int(&mut window, "window.repeats")?;
    assert!(
        repeats > 64,
        "repeatEvent must continue past 64 repeats, got {repeats}"
    );
    assert!(
        window.has_pending_rendering_work(),
        "an indefinite SMIL animation keeps frames pending after 64 repeats"
    );
    Ok(())
}

#[test]
fn finite_repeats_emit_every_repeat_event_and_stop_pending() -> TestResult {
    let mut window = window_with(
        r#"<svg width="20" height="10"><rect width="5" height="5" fill="green">
        <animate id="a" attributeName="x" dur="10ms" repeatCount="70"
          from="0" to="10"/></rect></svg>"#,
        "window.repeats = 0; document.getElementById('a').addEventListener('repeatEvent', function () { window.repeats += 1; });",
    )?;
    for _ in 0..120 {
        window.pump_animation_frames()?;
    }
    assert_eq!(
        int(&mut window, "window.repeats")?,
        69,
        "70 iterations have 69 repeat events"
    );
    assert!(
        !window.has_pending_rendering_work(),
        "a finished finite animation no longer needs frames"
    );
    Ok(())
}

#[test]
fn adding_and_removing_a_smil_animation_updates_pending_work() -> TestResult {
    let mut window = window_with(
        r#"<svg width="20" height="10"><rect id="r" width="5" height="5" fill="green"/></svg>"#,
        "window.repeats = 0;",
    )?;
    window.pump_animation_frames()?;
    assert!(!window.has_pending_rendering_work());
    window.eval(
        "var a = document.createElementNS('http://www.w3.org/2000/svg', 'animate');
         a.setAttribute('attributeName', 'x');
         a.setAttribute('dur', '10ms');
         a.setAttribute('from', '0');
         a.setAttribute('to', '10');
         a.setAttribute('repeatCount', 'indefinite');
         document.getElementById('r').appendChild(a);",
    )?;
    window.pump_animation_frames()?;
    assert!(window.has_pending_rendering_work());
    window.eval("document.getElementById('r').removeChild(a)")?;
    window.pump_animation_frames()?;
    assert!(!window.has_pending_rendering_work());
    Ok(())
}

#[test]
fn repeat_event_carries_iteration_detail_and_elapsed_time() -> TestResult {
    let mut window = window_with(
        r#"<svg width="20" height="10"><rect width="5" height="5" fill="green">
        <animate id="a" attributeName="x" dur="10ms" repeatCount="3" from="0" to="10"/></rect></svg>"#,
        "window.events = [];
         document.getElementById('a').addEventListener('repeatEvent', function (event) {
           window.events.push(event.type + ':' + event.detail + ':' + event.elapsedTime);
         });",
    )?;
    for _ in 0..20 {
        window.pump_animation_frames()?;
    }
    let events = window.eval("window.events.join(',')")?.value;
    assert_eq!(
        events, "repeatEvent:1:0.01,repeatEvent:2:0.02",
        "repeatEvent must carry 1-based iteration detail and elapsed seconds"
    );
    Ok(())
}

#[test]
fn simultaneous_timing_events_are_bounded_per_tick_and_all_delivered() -> TestResult {
    let mut animations = String::new();
    // A zero duration makes beginEvent and endEvent share timestamp 0, so the
    // 260 crossed events exercise the cap inside a single timestamp.
    for index in 0..130 {
        let _ = write!(
            animations,
            r#"<animate id="a{index}" attributeName="x" dur="0ms"
              from="0" to="10"/>"#
        );
    }
    let mut window = window_with(
        &format!(
            r#"<svg width="20" height="10"><rect width="5" height="5" fill="green">{animations}</rect></svg>"#
        ),
        "window.events = 0;
         var nodes = document.querySelectorAll('animate');
         for (var i = 0; i < nodes.length; i += 1) {
           nodes[i].addEventListener('beginEvent', function () { window.events += 1; });
           nodes[i].addEventListener('endEvent', function () { window.events += 1; });
         }",
    )?;
    window.pump_animation_frames()?;
    let first = int(&mut window, "window.events")?;
    assert!(
        first <= 256,
        "one tick dispatches at most 256 SMIL timing events, got {first}"
    );
    for _ in 0..10 {
        window.pump_animation_frames()?;
    }
    assert_eq!(
        int(&mut window, "window.events")?,
        260,
        "130 begins + 130 ends are all delivered without dropping same-timestamp events"
    );
    Ok(())
}

#[test]
fn a_large_timeline_jump_dispatches_repeats_bounded_and_stays_pending() -> TestResult {
    let mut window = window_with(
        r#"<svg id="s" width="20" height="10"><rect width="5" height="5" fill="green">
        <animate id="a" attributeName="x" dur="1ms" repeatCount="indefinite"
          from="0" to="10"/></rect></svg>"#,
        "window.repeats = 0; document.getElementById('a').addEventListener('repeatEvent', function () { window.repeats += 1; });",
    )?;
    window.pump_animation_frames()?;
    let before = int(&mut window, "window.repeats")?;
    window.eval("document.getElementById('s').setCurrentTime(1000000)")?;
    window.pump_animation_frames()?;
    let after = int(&mut window, "window.repeats")?;
    let burst = after.saturating_sub(before);
    assert!(burst > 0, "the jump crosses repeat boundaries");
    assert!(
        burst <= 4096,
        "a huge jump emits a bounded event batch, got {burst}"
    );
    assert!(
        window.has_pending_rendering_work(),
        "an indefinite animation remains pending after a huge jump"
    );
    Ok(())
}
