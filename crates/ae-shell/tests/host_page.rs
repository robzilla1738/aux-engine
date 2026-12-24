#![allow(clippy::expect_used)]
//! The reference host's page lifecycle through `ae_embed::host` only.
//!
//! These run without a window: they prove the contract wiring the `AppKit` host
//! uses — surface generations, frame submit/present/retire/release, input, and
//! the three rejection paths a delegate-free host must survive (stale
//! generation, revocation after close, wrong thread).

use ae_embed::host::{
    ColourSpace, DamageRect, FrameReject, HostError, Modifiers, PixelExtent, SurfaceDescriptor,
    ViewportPoints,
};
use ae_shell::HostPage;

const HTML: &str = "<!doctype html><html><body><button aria-label=\"go\">go</button>\
                    <input aria-label=\"field\">\
                    <script>window.marker = 7;</script></body></html>";

fn descriptor(width: f64, height: f64, scale: f64) -> SurfaceDescriptor {
    let viewport = ViewportPoints::new(width, height);
    let (pixel_width, pixel_height) = viewport.to_pixels(scale);
    SurfaceDescriptor::new(
        scale,
        viewport,
        PixelExtent::new(pixel_width, pixel_height),
        ColourSpace::Srgb,
        true,
    )
}

fn frame_bytes(width: u32, height: u32) -> Vec<u8> {
    vec![0x20_u8; width as usize * height as usize * 4]
}

#[test]
fn frame_cycle_retires_bytes_and_returns_in_flight_to_zero() {
    let mut page = HostPage::open(false).expect("host page");
    page.bind_surface(descriptor(320.0, 240.0, 2.0))
        .expect("bind surface");
    page.navigate_html("https://preview.test/one", HTML)
        .expect("navigate");
    let document = page.committed_document().expect("committed document");
    assert!(document > 0);

    let bytes = frame_bytes(640, 480);
    let damage = [DamageRect::new(0, 0, 640, 480)];
    let frame = page
        .submit_frame(640, 480, 640 * 4, &bytes, &damage, false)
        .expect("submit")
        .expect("accepted frame");
    assert_eq!(page.frames_in_flight(), 1);
    assert!(page.frame_bytes_in_flight() >= bytes.len());

    // The layer copies before the release, and a present retires the frame it
    // replaced: an idle window holds no frame record and no bytes at all.
    page.release_lease();
    page.present_frame(frame).expect("present");
    assert_eq!(
        page.frames_in_flight(),
        0,
        "a presented frame is retired once the layer owns the copy"
    );
    assert_eq!(page.frame_bytes_in_flight(), 0);

    let next = page
        .submit_frame(640, 480, 640 * 4, &bytes, &damage, true)
        .expect("submit")
        .expect("accepted frame");
    page.release_lease();
    page.present_frame(next).expect("present");
    assert_eq!(page.frames_in_flight(), 0);

    page.retire_presented();
    assert_eq!(page.frames_in_flight(), 0);
    assert_eq!(page.frame_bytes_in_flight(), 0);
    assert!(page.counters().presented >= 2);
    assert_eq!(page.counters().errors, 0);
}

#[test]
fn stale_surface_generation_is_a_value_not_a_panic() {
    let mut page = HostPage::open(false).expect("host page");
    page.bind_surface(descriptor(320.0, 240.0, 2.0))
        .expect("bind surface");
    page.navigate_html("https://preview.test/one", HTML)
        .expect("navigate");
    let document = page.committed_document().expect("committed document");

    // Resize mints a new generation; the old one is stale from here on.
    page.resize_surface(descriptor(400.0, 300.0, 2.0))
        .expect("resize surface");

    let bytes = frame_bytes(640, 480);
    let damage = [DamageRect::new(0, 0, 640, 480)];
    // A frame built for the superseded generation, submitted through the host
    // directly so the page cannot substitute its live generation.
    let stale = ae_embed::host::FrameDesc::new(
        document,
        ae_embed::host::SurfaceGeneration::new(1),
        99,
        &bytes,
    )
    .extent(640, 480, 640 * 4)
    .damage(&damage);
    let error = page
        .view_submit(&stale)
        .expect_err("stale generation must be refused");
    assert!(matches!(
        error,
        HostError::Frame(FrameReject::StaleSurface { .. })
    ));
    assert!(page.counters().stale >= 1);

    // A fresh frame for the live generation still goes through.
    let frame = page
        .submit_frame(800, 600, 800 * 4, &frame_bytes(800, 600), &damage, true)
        .expect("submit")
        .expect("accepted");
    page.release_lease();
    page.present_frame(frame).expect("present");
}

#[test]
fn close_revokes_and_replace_mints_a_new_generation() {
    let mut page = HostPage::open(false).expect("host page");
    page.bind_surface(descriptor(320.0, 240.0, 2.0))
        .expect("bind surface");
    page.navigate_html("https://preview.test/one", HTML)
        .expect("navigate");
    let before = page.view();

    // Replacement revokes the old handle: a command on it is a value error.
    let after = page.replace().expect("replace");
    assert_ne!(before.generation(), after.generation());
    let stale = page.view_navigate(before, "https://preview.test/revoked");
    assert!(matches!(stale, Err(HostError::StaleHandle { .. })));

    // The live generation still works, so the tab stays responsive. The
    // surface binding survives replacement, so only the document is new.
    page.navigate_html("https://preview.test/two", HTML)
        .expect("navigate after replace");

    // Close revokes for good.
    page.close().expect("close");
    assert!(!page.is_live());
    let revoked = page.navigate("https://preview.test/three");
    assert!(matches!(revoked, Err(HostError::Revoked { .. })));
}

#[test]
fn numeric_document_ids_are_live_window_named_properties() {
    const NAMED_HTML: &str = r#"<!doctype html><html><body>
        <div id="0">zero</div>
        <div id="123">one-two-three</div>
        <div id="4294967294">edge</div>
        <div id="4294967295">non-index</div>
        <script>
          window.__named = String(
            window[0] === document.getElementById('0') && (0 in window)
            && window[123] === document.getElementById('123') && (123 in window)
            && window[4294967294] === document.getElementById('4294967294')
            && (4294967294 in window)
            && window[4294967295] === document.getElementById('4294967295')
            && (4294967295 in window)
            && window[7] === undefined && !(7 in window)
          );
        </script>
    </body></html>"#;
    let mut page = HostPage::open(false).expect("host page");
    page.bind_surface(descriptor(320.0, 240.0, 2.0))
        .expect("bind surface");
    page.navigate_html("https://preview.test/named", NAMED_HTML)
        .expect("navigate");
    let report = page.run_scripts(&mut |_| None).expect("run scripts");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        page.evaluate("String(window.__named)").expect("eval"),
        "true"
    );
    assert_eq!(
        page.evaluate("String(window[123] === document.getElementById('123') && 123 in window)")
            .expect("eval"),
        "true"
    );
    page.evaluate("document.getElementById('0').id = 'renamed'")
        .expect("rename");
    assert_eq!(
        page.evaluate(
            "String(window[0] === undefined && !(0 in window) && window.renamed === document.getElementById('renamed'))"
        )
        .expect("eval"),
        "true"
    );
}

#[test]
fn keyboard_and_ime_travel_through_the_contract() {
    let mut page = HostPage::open(false).expect("host page");
    page.bind_surface(descriptor(320.0, 240.0, 2.0))
        .expect("bind surface");
    page.navigate_html("https://preview.test/one", HTML)
        .expect("navigate");

    let target = page.find_target("field").expect("input by accessible name");
    page.pointer_down(target, 8, 8).expect("pointer down");
    page.text("ab").expect("text");

    // Marked text is owned by the composition: start, update, commit.
    page.ime_start().expect("ime start");
    let report = page.ime_update("y").expect("ime update");
    assert_eq!(report.marked_text.as_deref(), Some("y"));
    page.ime_commit().expect("ime commit");
    page.key("Escape", Modifiers::none()).expect("key");

    let names = page.accessible_names();
    assert!(names.iter().any(|name| name == "field"));
    page.find_target("field").expect("field still reachable");
}

#[test]
fn a_page_created_on_another_thread_owns_that_thread() {
    // `Host` is `!Send`, so the page is created and driven inside the thread
    // that will own it. `is_owner_thread` is the probe for the affinity rule
    // every entry point enforces.
    let worked = std::thread::spawn(|| {
        let mut page = HostPage::open(false).expect("host page on a worker thread");
        let owner = page.host_is_owner_thread();
        let navigated = page
            .navigate_html("https://preview.test/thread", HTML)
            .is_ok();
        owner && navigated
    })
    .join()
    .expect("join");
    assert!(worked);
}
