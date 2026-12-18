//! Headless Rune chrome-state tests: what Rune *asks* the platform host to do.
//!
//! These cover the parts of the hazard list that are Rune's own decisions — overlay cutouts,
//! modal hiding, inert hit gating, Tab order, and the 100-cycle draw contract at fractional
//! backing scales. The live AppKit run (`src/main.rs`) covers what the platform then does with
//! them; neither substitutes for the other.

#![deny(unsafe_code)]

use rune::{Cx, El, Env, Key, KeyEvent, Mods, NativeView, Runtime, col, el};
use rune_el::runtime_pods::native_view::{FocusDir, PlatformFocusEvent};

struct State {
    slot: NativeView,
    shown: bool,
    overlay: bool,
    modal: bool,
    inert: bool,
    size: f32,
}

fn env(scale: f32) -> Env {
    Env::new(true, scale)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut host = el()
        .key("host")
        .size(s.size, s.size / 2.0)
        .radius(8.0)
        .native_view(&s.slot);
    if s.inert {
        host = host.inert();
    }
    let mut stage = col().size(600.0, 400.0).child(
        el().key("before")
            .role("button")
            .label("B")
            .size(40.0, 20.0)
            .focusable(true),
    );
    if s.shown {
        stage = stage.child(host);
    }
    if s.overlay {
        // Covers the host's centre: an opaque panel above the hosted page.
        stage = stage.child(
            el().key("overlay")
                .size(120.0, 60.0)
                .fill(rune::Color::WHITE)
                .label("panel")
                .absolute(90.0, 45.0),
        );
    }
    stage = stage.child(
        el().key("after")
            .role("button")
            .label("A")
            .size(40.0, 20.0)
            .focusable(true),
    );
    let mut root = col().size(600.0, 400.0).child(stage);
    if s.modal {
        root = root.child(
            el().key("dialog")
                .size(200.0, 100.0)
                .modal(true, |s: &mut State| s.modal = false)
                .child(
                    el().key("ok")
                        .role("button")
                        .label("OK")
                        .size(40.0, 20.0)
                        .focusable(true),
                ),
        );
    }
    root
}

fn state() -> State {
    State {
        slot: NativeView::new(),
        shown: true,
        overlay: false,
        modal: false,
        inert: false,
        size: 200.0,
    }
}

fn focused_key(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

fn tab(rt: &mut Runtime<State>) {
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt.frame(0.0);
}

/// Occupies the slot so it takes Tab focus and reports as hit-testable content.
fn occupy(slot: &NativeView) {
    slot.set_occupied(true);
}

#[test]
fn overlay_above_the_host_punches_an_occluder_and_takes_the_click() {
    let mut s = state();
    occupy(&s.slot);
    s.overlay = true;
    let mut rt = Runtime::new(s, view, (600.0, 400.0), env(2.0));
    rt.frame(0.0);
    let draws = rt.native_views();
    assert_eq!(draws.len(), 1, "the host still draws under an overlay");
    assert!(
        !draws[0].occluders.is_empty(),
        "the overlay records a cutout on the hosted draw"
    );
    let occ = draws[0].occluders[0];
    // Occluder rects are physical pixels; view-point queries divide by the backing scale.
    let (x, y) = (
        (occ.rect[0] + occ.rect[2] / 2.0) / 2.0,
        (occ.rect[1] + occ.rect[3] / 2.0) / 2.0,
    );
    let picked = rt
        .element_at(x, y)
        .and_then(|p| p.key.as_deref().map(str::to_owned));
    assert_eq!(
        picked.as_deref(),
        Some("overlay"),
        "Rune routes a click at the cutout to the overlay, not the page"
    );
}

#[test]
fn modal_hides_the_host_and_moves_focus_out_of_it() {
    let s = state();
    occupy(&s.slot);
    let mut rt = Runtime::new(s, view, (600.0, 400.0), env(2.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("host", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));

    rt.state.modal = true;
    rt.invalidate();
    rt.frame(0.032);
    assert!(
        rt.native_views().is_empty(),
        "a host behind a modal is omitted from the draw list (hidden)"
    );
    assert_ne!(
        focused_key(&rt).as_deref(),
        Some("host"),
        "focus leaves the covered host"
    );

    rt.state.modal = false;
    rt.invalidate();
    rt.frame(0.048);
    assert_eq!(
        rt.native_views().len(),
        1,
        "closing the modal re-shows the host"
    );
}

#[test]
fn inert_host_stays_visible_but_stops_hit_testing() {
    let mut s = state();
    occupy(&s.slot);
    s.inert = true;
    let mut rt = Runtime::new(s, view, (600.0, 400.0), env(2.0));
    rt.frame(0.0);
    let draws = rt.native_views();
    assert_eq!(draws.len(), 1, "inert keeps the host drawn");
    assert!(draws[0].inert, "inert marks the draw as non-hit-testable");
}

#[test]
fn unmounting_the_element_empties_the_draw_list_and_keeps_the_slot_in_window() {
    let s = state();
    occupy(&s.slot);
    let mut rt = Runtime::new(s, view, (600.0, 400.0), env(2.0));
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);

    rt.state.shown = false;
    rt.invalidate();
    rt.frame(0.016);
    assert!(
        rt.native_views().is_empty(),
        "an unmounted element hides its host"
    );
}

#[test]
fn tab_order_visits_the_host_between_its_siblings() {
    let s = state();
    occupy(&s.slot);
    let mut rt = Runtime::new(s, view, (600.0, 400.0), env(2.0));
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    // The platform confirms and then tabs out of the hosted view.
    let slot = rt.state.slot.id();
    {
        let (core, mut app) = rt.split_mut();
        assert!(core.apply_native_view_focus_events(
            &mut app,
            vec![PlatformFocusEvent::Entered { view: slot, seq: 1 }]
        ));
        core.apply_native_view_focus_events(
            &mut app,
            vec![PlatformFocusEvent::TabbedOut {
                view: slot,
                dir: FocusDir::Forward,
            }],
        );
    }
    rt.frame(0.016);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("after"),
        "tabbing out of the host continues in chrome order"
    );
    // A hidden host is skipped entirely.
    rt.state.shown = false;
    rt.state.slot.set_occupied(true);
    rt.update(|_, tx| tx.focus("before", true));
    rt.invalidate();
    rt.frame(0.032);
    tab(&mut rt);
    assert_ne!(
        focused_key(&rt).as_deref(),
        Some("host"),
        "an unmounted host is skipped in Tab order"
    );
}

#[test]
fn hundred_attach_resize_hide_restore_cycles_hold_the_draw_contract_at_fractional_scales() {
    let scales = [1.0_f32, 1.5, 2.0];
    let mut s = state();
    occupy(&s.slot);
    s.size = 200.0;
    let mut rt = Runtime::new(s, view, (600.0, 400.0), env(scales[0]));
    let slot = rt.state.slot.id();
    let mut rects = Vec::new();
    for cycle in 0..100 {
        let scale = scales[cycle % scales.len()];
        rt.set_viewport((600.0, 400.0), scale);
        rt.state.size = if cycle % 2 == 0 { 200.0 } else { 260.0 };
        rt.state.shown = cycle % 5 != 4;
        rt.state.overlay = cycle % 4 == 3;
        rt.state.inert = cycle % 7 == 6;
        rt.invalidate();
        // Rune springs geometry changes; run until the width stops moving.
        let mut last = -1.0_f64;
        for step in 0..40 {
            rt.frame(cycle as f64 * 0.016 + f64::from(step) * 0.004);
            let width = rt
                .native_views()
                .first()
                .map_or(0.0, |d| d.points(scale).0[2]);
            if (width - last).abs() < 0.01 {
                break;
            }
            last = width;
        }

        let draws = rt.native_views();
        if !rt.state.shown {
            assert!(
                draws.is_empty(),
                "cycle {cycle}: unmounted host must not draw"
            );
            continue;
        }
        assert_eq!(draws.len(), 1, "cycle {cycle}: exactly one host draw");
        let draw = &draws[0];
        assert_eq!(
            draw.view_id, slot,
            "cycle {cycle}: the slot identity is stable"
        );
        let (rect, clip, radius) = draw.points(scale);
        assert!(
            rect[2] > 0.0 && rect[3] > 0.0,
            "cycle {cycle}: positive rect"
        );
        assert!(
            (rect[2] - f64::from(rt.state.size)).abs() < f64::from(1.0 / scale) + 0.01,
            "cycle {cycle}: viewport width follows the element at scale {scale}: {rect:?}"
        );
        assert_eq!(radius, 8.0, "cycle {cycle}: corner radius survives");
        assert_eq!(clip, None, "cycle {cycle}: no ancestor clip is invented");
        assert_eq!(
            draw.inert, rt.state.inert,
            "cycle {cycle}: inert passthrough"
        );
        rects.push((rect[0], rect[1]));
        if rt.state.overlay {
            assert!(
                !draw.occluders.is_empty(),
                "cycle {cycle}: a covering overlay must cut the host"
            );
        }
    }
    // The host keeps its layout origin across 100 cycles: no drift.
    let first = rects[0];
    for (x, y) in rects {
        assert!(
            (x - first.0).abs() < 0.01 && (y - first.1).abs() < 0.01,
            "no rect drift"
        );
    }
}

#[test]
fn slot_identity_is_opaque_and_stable_across_clones() {
    let slot = NativeView::new();
    let clone = slot.clone();
    assert_eq!(slot.id(), clone.id());
    assert_ne!(slot.id().get(), 0, "ids are non-zero opaque keys");
    let other = NativeView::new();
    assert_ne!(slot.id(), other.id());
}

#[test]
fn under_placement_exists_on_macos_and_still_cuts_out_overlays() {
    // The plain fallback topology: page under Rune's canvas, chrome composited over it.
    struct Under {
        slot: NativeView,
    }
    fn under_view(s: &Under, _: &mut Cx<Under>) -> El {
        col()
            .size(400.0, 300.0)
            .child(
                el().key("host")
                    .size(400.0, 300.0)
                    .native_view_under(&s.slot),
            )
            .child(
                el().key("bar")
                    .size(400.0, 40.0)
                    .fill(rune::Color::WHITE)
                    .absolute(0.0, 0.0),
            )
    }
    let slot = NativeView::new();
    slot.set_occupied(true);
    assert!(
        NativeView::under_supported(),
        "macOS supports under-placement"
    );
    let mut rt = Runtime::new(
        Under { slot },
        under_view,
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let draw = &rt.native_views()[0];
    assert_eq!(
        draw.placement,
        rune::NativeViewPlacement::Under,
        "the slot records under-placement"
    );
    assert!(
        !draw.occluders.is_empty(),
        "chrome over an under-host still records a cutout"
    );
}
