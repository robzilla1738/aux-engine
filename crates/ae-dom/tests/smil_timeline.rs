//! SMIL document timeline pause, resume, and seek behavior.
//!
//! Spec: SVG 2 `SVGSVGElement` timeline methods and SMIL Animation 1.0.

use ae_dom::Document;

type TestResult = Result<(), String>;

#[test]
fn unpause_resumes_the_shared_document_timeline() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_paused(true);
    doc.set_transition_time_ms(2000.0);
    assert_eq!(doc.smil_time_ms(), 1000.0, "paused time stays frozen");
    doc.set_smil_paused(false);
    doc.set_transition_time_ms(3000.0);
    assert_eq!(
        doc.smil_time_ms(),
        2000.0,
        "unpause continues from the paused instant while the shared clock runs"
    );
    Ok(())
}

#[test]
fn pause_continuation_does_not_jump_forward() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_paused(true);
    doc.set_transition_time_ms(2000.0);
    assert_eq!(doc.smil_time_ms(), 1000.0);
    doc.set_smil_paused(false);
    doc.set_transition_time_ms(2100.0);
    assert_eq!(
        doc.smil_time_ms(),
        1100.0,
        "unpausing continues from the paused instant, not the live clock"
    );
    Ok(())
}

#[test]
fn multiple_pause_cycles_accumulate_the_paused_duration() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_paused(true);
    doc.set_smil_paused(true);
    doc.set_transition_time_ms(2000.0);
    assert_eq!(doc.smil_time_ms(), 1000.0);
    doc.set_smil_paused(false);
    assert_eq!(doc.smil_time_ms(), 1000.0);
    doc.set_transition_time_ms(2500.0);
    assert_eq!(doc.smil_time_ms(), 1500.0);
    doc.set_smil_paused(true);
    doc.set_transition_time_ms(4000.0);
    assert_eq!(doc.smil_time_ms(), 1500.0);
    doc.set_smil_paused(false);
    doc.set_transition_time_ms(4100.0);
    assert_eq!(doc.smil_time_ms(), 1600.0);
    assert!(!doc.smil_paused());
    Ok(())
}

#[test]
fn seek_continues_advancing_on_the_document_clock() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_time_ms(500.0);
    assert_eq!(doc.smil_time_ms(), 500.0);
    assert!(doc.smil_time_overridden());
    doc.set_transition_time_ms(1500.0);
    assert_eq!(doc.smil_time_ms(), 1000.0, "seek advances by 500 ms");
    doc.set_transition_time_ms(2000.0);
    assert_eq!(doc.smil_time_ms(), 1500.0);
    Ok(())
}

#[test]
fn seeking_while_paused_moves_the_frozen_time_and_resumes_from_it() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_paused(true);
    doc.set_smil_time_ms(250.0);
    doc.set_transition_time_ms(2000.0);
    assert_eq!(doc.smil_time_ms(), 250.0);
    doc.set_smil_paused(false);
    assert_eq!(doc.smil_time_ms(), 250.0);
    doc.set_transition_time_ms(2100.0);
    assert_eq!(doc.smil_time_ms(), 350.0);
    Ok(())
}

#[test]
fn seek_then_pause_keeps_the_seeked_instant() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_time_ms(500.0);
    doc.set_transition_time_ms(1200.0);
    assert_eq!(doc.smil_time_ms(), 700.0);
    doc.set_smil_paused(true);
    doc.set_transition_time_ms(4000.0);
    assert_eq!(doc.smil_time_ms(), 700.0);
    doc.set_smil_paused(false);
    doc.set_transition_time_ms(4100.0);
    assert_eq!(doc.smil_time_ms(), 800.0);
    Ok(())
}
