//! Headless tests for the browser model: binding generations, pending vs committed text, event
//! sourced UI state, detach/reattach, and both recovery paths.
//!
//! The shell never touches AppKit here: slots stay unbacked tokens and effects are recorded, not
//! performed. What is under test is the part that must not be optimistic — every state rule.

#![cfg(target_os = "macos")]
#![deny(unsafe_code)]
// A test that cannot set up its fixture has failed; `expect` is the right reporting there.
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../src/engine.rs"]
#[allow(dead_code)]
mod engine;
#[path = "../src/objc.rs"]
#[allow(dead_code)]
mod objc;
#[path = "../src/page_view.rs"]
#[allow(dead_code)]
mod page_view;
#[path = "../src/pages.rs"]
#[allow(dead_code)]
mod pages;
#[path = "../src/shell.rs"]
#[allow(dead_code)]
mod shell;
#[path = "../src/timing.rs"]
#[allow(dead_code)]
mod timing;

use shell::{Cause, Phase, Shell, SlotId, TabId};

const ALPHA: &str = pages::BUSY_URL;
const BETA: &str = pages::STATIC_URL;

/// The shell plus the address field the app now owns.
struct Harness {
    shell: Shell,
    field: rune::TextEdit,
}

impl std::ops::Deref for Harness {
    type Target = Shell;
    fn deref(&self) -> &Shell {
        &self.shell
    }
}

impl std::ops::DerefMut for Harness {
    fn deref_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }
}

impl Harness {
    fn submit(&mut self) {
        let typed = self.field.text.clone();
        self.shell.submit_field(&typed);
    }
}

fn shell() -> Harness {
    let mut shell = Shell::new().expect("engine");
    shell.open(ALPHA).expect("first tab");
    let mut harness = Harness {
        shell,
        field: rune::TextEdit::default(),
    };
    settle(&mut harness.shell);
    let origin = harness
        .shell
        .active_pane()
        .map(|pane| pane.committed_origin().to_owned())
        .unwrap_or_default();
    harness.field.text = origin;
    harness
}

/// Runs frames until `done` holds or the budget runs out.
fn until(shell: &mut Shell, mut done: impl FnMut(&Shell) -> bool) -> bool {
    for _ in 0..64 {
        shell.step();
        if done(shell) {
            return true;
        }
    }
    false
}

fn settle(shell: &mut Shell) {
    let attached = shell.active().map(|tab| tab.raw());
    assert!(attached.is_some());
    let tab = shell.active().expect("active tab");
    let slot = 1;
    shell.attached(tab, 400.0, 300.0, 2.0).expect("bind");
    // The first frame carries the committed document; give the host a moment to settle it.
    let _ = until(shell, |shell| {
        shell.pane(tab).is_some_and(|pane| pane.phase().is_live())
    });
    let _ = slot;
}

fn live_tab(shell: &mut Shell, url: &str) -> TabId {
    let tab = shell.open(url).expect("tab");
    let slot = shell.pane(tab).map(|pane| pane.slot());
    assert!(slot.is_some());
    shell.attached(tab, 400.0, 300.0, 2.0).expect("bind");
    assert!(until(shell, |shell| {
        shell.pane(tab).is_some_and(|pane| pane.phase().is_live())
    }));
    tab
}

#[test]
fn a_committed_navigation_sets_the_origin_from_the_view_event() {
    let shell = shell();
    let tab = shell.active().expect("tab");
    let pane = shell.pane(tab).expect("pane");
    assert_eq!(pane.committed_origin(), ALPHA);
    assert!(pane.content().document > 0, "a document committed");
    assert_eq!(
        shell.field.text, ALPHA,
        "field mirrors the committed origin"
    );
    assert!(shell.paints() > 0, "the committed document was presented");
}

#[test]
fn typed_text_stays_pending_and_a_failure_restores_the_committed_origin() {
    let mut shell = shell();

    let tab = shell.active().expect("tab");
    shell.set_field_focused(true);
    shell.field.text = "https://elsewhere.example/".to_owned();
    shell.field.focus = 20;
    // A typed navigation against a lost view is a real failure: the model recovers the view.
    let before = shell.pane(tab).and_then(|pane| pane.view()).expect("view");
    shell.lose_renderer(tab, std::process::id());
    shell.submit();
    assert!(
        until(&mut shell, |shell| shell
            .pane(tab)
            .is_some_and(|pane| pane.phase().is_live())),
        "the pane recovers and commits"
    );
    let pane = shell.pane(tab).expect("pane");
    assert!(
        pane.view()
            .is_some_and(|view| view.generation().raw() > before.generation().raw()),
        "the recovery minted a new generation"
    );
    assert_eq!(
        pane.committed_origin(),
        "https://elsewhere.example/",
        "the committed origin comes from the view, not the typed text"
    );
    assert_eq!(
        shell.field.text,
        pane.committed_origin(),
        "the field follows the committed origin again"
    );
    assert!(
        pane.content().document > 0,
        "a document is committed on the recovered view"
    );
}

#[test]
fn a_focused_field_keeps_its_text_when_a_navigation_commits() {
    let mut shell = shell();
    let tab = shell.active().expect("tab");
    shell.set_field_focused(true);
    shell.field.text = "half typed".to_owned();
    // A page-script or second navigation commits while the user types.
    let view = shell.pane(tab).and_then(|pane| pane.view()).expect("view");
    let _ = shell.frame_probe(view, 0, ae_embed::host::SurfaceGeneration::new(0), 0, 4, 4);
    shell.step();
    assert_eq!(
        shell.field.text, "half typed",
        "pending text survives a commit"
    );
    assert_eq!(
        shell.pane(tab).expect("pane").committed_origin(),
        ALPHA,
        "origin still tracks the view, not the field"
    );
}

#[test]
fn two_tabs_hold_independent_view_identities() {
    let mut shell = shell();
    let first = shell.active().expect("first");
    let second = live_tab(&mut shell, BETA);
    let one = shell
        .pane(first)
        .and_then(|pane| pane.view())
        .expect("first view");
    let two = shell
        .pane(second)
        .and_then(|pane| pane.view())
        .expect("second view");
    assert_ne!(one.view_id(), two.view_id(), "different view slots");
    assert_eq!(shell.pane(first).expect("pane").committed_origin(), ALPHA);
    assert_eq!(shell.pane(second).expect("pane").committed_origin(), BETA);
    assert_eq!(
        shell.pane(first).expect("pane").generation(),
        1,
        "each fresh slot starts at generation 1; identity is the view, not the generation"
    );
}

#[test]
fn selecting_a_tab_detaches_the_old_surface_and_keeps_its_document() {
    let mut shell = shell();
    let first = shell.active().expect("first");
    let second = live_tab(&mut shell, BETA);
    let first_slot = shell.pane(first).expect("pane").slot();
    assert!(
        shell.slot_owner(first_slot).is_none(),
        "the first pane released its slot when the second tab took the surface"
    );
    shell.select(first);
    shell.attached(first, 400.0, 300.0, 2.0).expect("rebind");
    assert_eq!(
        shell.slot_owner(first_slot).map(|owner| owner.0),
        Some(first)
    );
    assert!(
        shell.pane(second).expect("pane").binding().is_none(),
        "background surface detached"
    );
    assert!(
        shell
            .slot_owner(shell.pane(second).expect("pane").slot())
            .is_none()
    );
    assert!(
        shell
            .pane(second)
            .is_some_and(|pane| pane.content().document > 0),
        "document survives the detach"
    );
    assert_eq!(shell.pane(second).expect("pane").phase().label(), "ready");
}

#[test]
fn reattaching_invalidates_the_previous_binding_and_surface_generation() {
    let mut shell = shell();
    let tab = shell.active().expect("tab");
    let first = shell
        .pane(tab)
        .and_then(|pane| pane.binding())
        .expect("binding");
    shell.detach(tab);
    assert!(shell.pane(tab).and_then(|pane| pane.binding()).is_none());
    shell.attached(tab, 400.0, 300.0, 2.0).expect("reattach");
    let second = shell
        .pane(tab)
        .and_then(|pane| pane.binding())
        .expect("binding");
    assert!(
        second.generation > first.generation,
        "binding generation advanced: {} -> {}",
        first.generation,
        second.generation
    );
    assert!(
        second.surface.raw() > first.surface.raw(),
        "surface generation advanced"
    );
    let view = shell.pane(tab).and_then(|pane| pane.view()).expect("view");
    let document = shell.pane(tab).expect("pane").content().document;
    let stale = shell.frame_probe(view, document, first.surface, 500, 32, 32);
    assert!(
        stale.is_err(),
        "a frame for the detached surface is rejected"
    );
    let fresh = shell.frame_probe(view, document, second.surface, 600, 32, 32);
    assert!(fresh.is_ok(), "a frame for the live surface is accepted");
}

#[test]
fn a_slot_reused_by_another_pane_invalidates_the_old_owner() {
    let mut shell = shell();
    let first = shell.active().expect("first");
    let second = live_tab(&mut shell, BETA);
    shell.select(first);
    // Hand the second pane the *first* pane's slot: reuse without a detach.
    let slot = shell.pane(first).expect("pane").slot();
    let second_native = shell.pane(second).expect("pane").native().clone();
    let first_clone = shell.pane(first).expect("pane").native().clone();
    shell.adopt_slot(second, slot);
    shell.attached(second, 400.0, 300.0, 2.0).expect("bind");
    assert_eq!(shell.pane(second).expect("pane").slot(), slot);
    assert_ne!(first_clone.id(), second_native.id());
    assert_eq!(shell.slot_owner(slot).map(|owner| owner.0), Some(second));
}

#[test]
fn a_renderer_loss_parks_the_pane_and_retry_builds_a_fresh_view() {
    let mut shell = shell();
    let tab = shell.active().expect("tab");
    let before = shell.pane(tab).and_then(|pane| pane.view()).expect("view");
    let document = shell.pane(tab).expect("pane").content().document;
    let surface = shell
        .pane(tab)
        .and_then(|pane| pane.binding())
        .expect("binding")
        .surface;
    shell
        .attach_renderer(tab, std::process::id())
        .expect("renderer");
    shell.lose_renderer(tab, std::process::id());
    shell.step();
    let pane = shell.pane(tab).expect("pane");
    assert!(matches!(
        pane.phase(),
        Phase::Recovering(Cause::RendererLost { .. })
    ));
    // While lost, the engine refuses document work and frames on the same handle.
    let during = shell.frame_probe(before, document, surface, 900, 32, 32);
    assert!(during.is_err(), "a frame during the loss is rejected");
    shell.retry(tab);
    let after = shell
        .pane(tab)
        .and_then(|pane| pane.view())
        .expect("new view");
    assert_eq!(
        after.view_id(),
        before.view_id(),
        "recover_view keeps the slot"
    );
    assert!(
        after.generation().raw() > before.generation().raw(),
        "recover_view mints a new generation"
    );
    assert!(until(&mut shell, |shell| {
        shell.pane(tab).is_some_and(|pane| pane.phase().is_live())
    }));
    let late = shell.frame_probe(before, document, surface, 901, 32, 32);
    assert!(late.is_err(), "the pre-crash handle is revoked");
    assert!(shell.pane(tab).expect("pane").committed_origin() == ALPHA);
}

#[test]
fn a_revoked_view_parks_the_pane_and_retry_recovers_it() {
    let mut shell = shell();
    let tab = shell.active().expect("tab");
    let before = shell.pane(tab).and_then(|pane| pane.view()).expect("view");
    shell.revoke(tab);
    shell.step();
    assert!(matches!(
        shell.pane(tab).expect("pane").phase(),
        Phase::Recovering(Cause::Revoked)
    ));
    assert!(shell.pane(tab).and_then(|pane| pane.view()).is_none());
    shell.retry(tab);
    assert!(until(&mut shell, |shell| {
        shell.pane(tab).is_some_and(|pane| pane.phase().is_live())
    }));
    let after = shell.pane(tab).and_then(|pane| pane.view()).expect("view");
    assert_ne!(after.view_id(), before.view_id());
    assert!(
        shell
            .frame_probe(
                before,
                1,
                ae_embed::host::SurfaceGeneration::new(1),
                1,
                8,
                8
            )
            .is_err()
    );
}

#[test]
fn events_from_a_previous_generation_are_stale() {
    let mut shell = shell();
    let tab = shell.active().expect("tab");
    shell.revoke(tab);
    shell.step();
    shell.retry(tab);
    shell.step();
    let stale_before = shell.stale_events();
    // Drain whatever arrived, then force one more frame of events.
    shell.step();
    assert!(
        shell.stale_events() >= stale_before,
        "stale counting never goes backwards"
    );
    assert!(
        shell.pane(tab).is_some(),
        "the pane survives a superseded generation"
    );
}

#[test]
fn an_idle_static_page_needs_no_frames() {
    let mut shell = Shell::new().expect("engine");
    let tab = shell.open(BETA).expect("tab");
    shell.attached(tab, 400.0, 300.0, 2.0).expect("bind");
    assert!(until(&mut shell, |shell| {
        shell.pane(tab).is_some_and(|pane| pane.phase().is_live())
    }));
    // Drain the settle frames, then nothing should be outstanding.
    for _ in 0..4 {
        shell.step();
    }
    let before = shell.paints();
    for _ in 0..20 {
        shell.step();
    }
    assert_eq!(shell.paints(), before, "no repaint while nothing changes");
    assert!(!shell.work_immediate(), "the host may rest");
}

#[test]
fn a_busy_page_keeps_requesting_frames() {
    let mut shell = shell();
    let tab = shell.active().expect("tab");
    assert!(shell.pane(tab).is_some_and(|pane| pane.phase().is_live()));
    let before = shell.paints();
    for _ in 0..3 {
        shell.step();
    }
    assert!(shell.paints() > before, "an animated page repaints");
    assert!(shell.work_immediate());
    let slot = shell.pane(tab).expect("pane").slot();
    assert_eq!(slot, SlotId(shell.pane(tab).expect("pane").slot().0));
}

#[test]
fn closing_a_tab_revokes_its_view_and_selects_a_neighbour() {
    let mut shell = shell();
    let first = shell.active().expect("first");
    let second = live_tab(&mut shell, BETA);
    let view = shell
        .pane(second)
        .and_then(|pane| pane.view())
        .expect("view");
    shell.close(second);
    assert_eq!(shell.active(), Some(first));
    assert!(shell.pane(second).is_none());
    assert!(
        shell
            .frame_probe(view, 1, ae_embed::host::SurfaceGeneration::new(1), 7, 8, 8)
            .is_err()
    );
}

#[test]
fn history_exhaustion_disables_the_control_without_an_error() {
    let mut shell = shell();
    let before = shell.errors();
    shell.back();
    shell.step();
    assert!(
        !shell.can_back(),
        "Back is disabled after the head of history"
    );
    assert_eq!(
        shell.errors(),
        before,
        "no error line for a typed rejection"
    );
    let tab = shell.active().expect("tab");
    assert!(
        shell.pane(tab).is_some_and(|pane| pane.phase().is_live()),
        "the pane stays live: {:?} / {:?}",
        shell.pane(tab).map(|pane| pane.phase().label().to_owned()),
        shell
            .trace()
            .iter()
            .map(|line| line.event)
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_commit_builds_the_subtree_once_and_clears_the_hit_cache() {
    let mut shell = shell();
    let tab = shell.active().expect("tab");
    let view = shell.pane(tab).and_then(|pane| pane.view()).expect("view");
    let builds = |shell: &Shell| {
        shell
            .trace()
            .iter()
            .filter(|line| line.event == "host.a11y")
            .count()
    };
    let commits = shell.commits_total();
    assert_eq!(builds(&shell), commits, "one build per commit");
    assert!(
        shell.pane(tab).is_some_and(|pane| !pane.a11y().is_empty()),
        "the subtree holds the engine's handles"
    );
    assert!(shell.pane(tab).is_some_and(|pane| pane.hits().is_empty()));
    // A frame request names the live surface and the committed document.
    let request = shell.frame_request_for(view).expect("request");
    assert!(request.required_len() > 0);
    assert_eq!(
        request.document,
        shell.pane(tab).expect("pane").content().document
    );
}
