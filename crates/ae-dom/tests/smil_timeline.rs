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
        3000.0,
        "unpauseAnimations must resume the shared document timeline"
    );
    Ok(())
}

#[test]
fn pause_is_idempotent_and_seek_stays_pinned_after_unpause() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_paused(true);
    doc.set_smil_paused(true);
    doc.set_transition_time_ms(2000.0);
    assert_eq!(doc.smil_time_ms(), 1000.0);
    doc.set_smil_paused(false);
    assert_eq!(doc.smil_time_ms(), 2000.0);
    assert!(!doc.smil_paused());

    doc.set_smil_time_ms(500.0);
    doc.set_transition_time_ms(3000.0);
    assert_eq!(doc.smil_time_ms(), 500.0);
    assert!(doc.smil_time_overridden());

    doc.set_smil_paused(true);
    doc.set_transition_time_ms(4000.0);
    assert_eq!(doc.smil_time_ms(), 500.0);
    doc.set_smil_paused(false);
    assert_eq!(doc.smil_time_ms(), 500.0, "a seek stays pinned");
    Ok(())
}

#[test]
fn seeking_while_paused_moves_the_frozen_time() -> TestResult {
    let doc = Document::new().map_err(|err| err.to_string())?;
    doc.set_transition_time_ms(1000.0);
    doc.set_smil_paused(true);
    doc.set_smil_time_ms(250.0);
    doc.set_transition_time_ms(2000.0);
    assert_eq!(doc.smil_time_ms(), 250.0);
    doc.set_smil_paused(false);
    assert_eq!(doc.smil_time_ms(), 250.0);
    Ok(())
}
