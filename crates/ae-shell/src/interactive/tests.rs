use super::{
    ChildFramePixels, PendingKind, dom_hit_from, printable_key_text, resolve_click_navigation,
};
use ae_base::{FrameId, ProcessId};
use ae_kernel::HitTargetInfo;

fn slot(document: u64, generation: u64, scroll: (i32, i32)) -> ChildFramePixels {
    ChildFramePixels {
        frame_id: ae_base::FrameId::new(1),
        document,
        generation,
        width: 1,
        height: 1,
        pixels: vec![0, 0, 0, 255],
        non_background_pixels: 1,
        os_process_id: None,
        sequence: 1,
        scroll,
    }
}

#[test]
fn a_child_frame_only_answers_its_own_document_generation_and_scroll() {
    let frame = slot(7, 3, (0, 0));
    assert!(frame.answers(7, 3, (0, 0)));
    // A new document, a new binding, or a scroll all retire it.
    assert!(!frame.answers(8, 3, (0, 0)));
    assert!(!frame.answers(7, 4, (0, 0)));
    assert!(!frame.answers(7, 3, (0, 16)));
}

#[test]
fn a_found_hit_carries_id_tag_link_and_root_relative_bounds() {
    let info = HitTargetInfo {
        found: true,
        tag: "A".to_owned(),
        dom_id: "go".to_owned(),
        handle: 1,
        href: "next.html".to_owned(),
        bounds: (10.0, 20.0, 30.0, 40.0),
    };
    let hit = dom_hit_from(
        FrameId::new(2),
        ProcessId::new(3),
        (15.0, 25.0),
        (12.0, 20.0),
        (100.0, 200.0),
        None,
        &info,
    );
    assert_eq!(hit.dom_id.as_deref(), Some("go"));
    assert_eq!(hit.element_id.as_deref(), Some("go"));
    assert_eq!(hit.tag_name.as_deref(), Some("A"));
    assert_eq!(hit.href.as_deref(), Some("next.html"));
    assert!(hit.bounds_in_root.is_some(), "bounds for a found hit");
    let Some(bounds) = hit.bounds_in_root else {
        return;
    };
    assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (110.0, 220.0, 30.0, 40.0)
    );
    assert_eq!((hit.frame_content_x, hit.frame_content_y), (15.0, 25.0));
    assert_eq!((hit.frame_viewport_x, hit.frame_viewport_y), (12.0, 20.0));
}

#[test]
fn a_missing_hit_reports_nothing_and_resolves_no_link() {
    let info = HitTargetInfo {
        found: false,
        tag: String::new(),
        dom_id: String::new(),
        handle: 0,
        href: String::new(),
        bounds: (0.0, 0.0, 0.0, 0.0),
    };
    let hit = dom_hit_from(
        FrameId::new(1),
        ProcessId::new(1),
        (0.0, 0.0),
        (0.0, 0.0),
        (0.0, 0.0),
        None,
        &info,
    );
    assert!(hit.dom_id.is_none());
    assert!(hit.tag_name.is_none());
    assert!(hit.href.is_none());
    assert!(hit.bounds_in_root.is_none());
    assert_eq!(resolve_click_navigation("https://a.test/", "", None), None);
}

#[test]
fn only_queries_are_retried_after_a_stale_refusal() {
    // Input is not replayable without its payload, so a refusal stands.
    assert!(PendingKind::HitTest.retries_when_stale());
    assert!(PendingKind::Focusables.retries_when_stale());
    assert!(PendingKind::VisibleText.retries_when_stale());
    assert!(PendingKind::Eval.retries_when_stale());
    assert!(!PendingKind::Pointer.retries_when_stale());
    assert!(!PendingKind::Key.retries_when_stale());
    assert!(!PendingKind::Load.retries_when_stale());
}

#[test]
fn preloaded_fallback_budget_matches_pre_raise_value() {
    assert_eq!(
        super::PRELOADED_FALLBACK_BUDGET,
        std::time::Duration::from_secs(12)
    );
}

#[test]
fn module_specifier_resolution_accepts_relative_and_absolute_http_only() {
    assert_eq!(
        super::resolve_module_specifier("https://app.example/a/entry.js", "./dep.js").as_deref(),
        Some("https://app.example/a/dep.js")
    );
    assert_eq!(
        super::resolve_module_specifier("https://app.example/a/entry.js", "/chunk.js").as_deref(),
        Some("https://app.example/chunk.js")
    );
    assert_eq!(
        super::resolve_module_specifier("https://app.example/a/entry.js", "bare-spec"),
        None
    );
    assert_eq!(
        super::resolve_module_specifier("https://app.example/a/entry.js", "file:///etc/passwd"),
        None
    );
}

#[test]
fn non_background_count_skips_white_pixels() {
    let pixels = [
        255, 255, 255, 255, 10, 20, 30, 255, 255, 255, 255, 255, 1, 2, 3, 255,
    ];
    assert_eq!(ChildFramePixels::count_non_background(&pixels), 2);
    assert_eq!(ChildFramePixels::count_non_background(&[]), 0);
}

#[test]
fn printable_key_text_passes_printable_text_through() {
    assert_eq!(printable_key_text("hello"), "hello");
    assert_eq!(printable_key_text("Code_x42!"), "Code_x42!");
    assert_eq!(printable_key_text("café →"), "café →");
    assert_eq!(printable_key_text(""), "");
}

#[test]
fn printable_key_text_refuses_control_characters() {
    // Backspace and DEL are typed refusals, never inserted text.
    assert_eq!(printable_key_text("a\u{8}b"), "ab");
    assert_eq!(printable_key_text("a\u{7f}b"), "ab");
    assert_eq!(printable_key_text("\u{0}\u{1f}"), "");
    assert_eq!(printable_key_text("x\ty\nz\r"), "xyz");
    assert_eq!(printable_key_text("\u{85}"), "");
}

#[test]
fn same_site_url_uses_public_suffix_list() -> Result<(), ae_url::UrlError> {
    use ae_url::Url;
    let a_uk = Url::parse("https://a.co.uk/")?;
    let b_uk = Url::parse("https://b.co.uk/")?;
    let a_gh = Url::parse("https://a.github.io/")?;
    let b_gh = Url::parse("https://b.github.io/")?;
    let app = Url::parse("https://linear.app/")?;
    let cdn = Url::parse("https://static.linear.app/")?;
    let p1 = Url::parse("http://127.0.0.1:8001/")?;
    let p2 = Url::parse("http://127.0.0.1:8002/")?;
    assert!(!super::is_same_site_url(&a_uk, &b_uk));
    assert!(!super::is_same_site_url(&a_gh, &b_gh));
    assert!(super::is_same_site_url(&app, &cdn));
    assert!(!super::is_same_site_url(&p1, &p2));
    Ok(())
}

#[test]
fn diagnostics_summary_exposes_source_and_fallback_counters() {
    let shadow = super::DiagnosticsSource::ShadowRaster;
    assert_eq!(shadow.label(), "shadow");
    let child = super::DiagnosticsSource::ChildFrame;
    assert_eq!(child.label(), "child");
}
