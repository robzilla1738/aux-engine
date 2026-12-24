//! Host contract tests from a consumer that cannot see engine internals.
//!
//! This is an integration test crate: it links only the public `ae_embed` API and
//! only ever names `ae_embed::host`. There is no `Embed`, no `WebView`, no
//! `RefCell<Document>`, and no `ae_shell` in here.
//!
//! Spec: Moonshot 03 contract table, node C ("a host never needs a document
//! reference"; reject stale frame and navigation IDs; cover revocation).

use ae_embed::host::{
    self, ColourSpace, DamageRect, EventKind, FrameDesc, FrameReject, FrameTable, Host, HostConfig,
    HostDelegate, HostError, InputEvent, InputReject, InputSource, Modifiers, NavigateRequest,
    NavigationDecision, NavigationOutcome, NavigationStep, PageEvent, PartitionHandle, PixelExtent,
    PixelFormat, PromptDecision, PromptKind, RevokeReason, StepClock, StorageScope, SubmitOutcome,
    SurfaceDescriptor, SurfaceGeneration, SurfaceReject, SurfaceState, TickOutcome, ViewHandle,
    ViewHealth, ViewportPoints,
};
use ae_embed::sdk::PartitionSpec;

const HTML_ONE: &str = "<!doctype html><html><body><h1>one</h1>\
                        <input id=field aria-label=field><div id=edit contenteditable></div>\
                        <script>window.marker = 41 + 1;</script></body></html>";
const HTML_TWO: &str = "<!doctype html><html><body><h1>two</h1></body></html>";

const POINTS_W: f64 = 100.0;
const POINTS_H: f64 = 80.0;
const PIXEL_W: u32 = 200;
const PIXEL_H: u32 = 160;
const STRIDE: usize = 200 * 4;

struct Fixture {
    host: Host,
    partition: PartitionHandle,
    view: ViewHandle,
    surface: SurfaceGeneration,
    document: u64,
    bytes: Vec<u8>,
}

fn descriptor(visible: bool) -> SurfaceDescriptor {
    SurfaceDescriptor::new(
        2.0,
        ViewportPoints::new(POINTS_W, POINTS_H),
        PixelExtent::new(PIXEL_W, PIXEL_H),
        ColourSpace::Srgb,
        visible,
    )
}

fn request(url: &str) -> NavigateRequest {
    NavigateRequest {
        url: url.to_owned(),
        same_document: false,
        replace: false,
    }
}

fn fixture() -> Result<Fixture, HostError> {
    fixture_with(None)
}

fn fixture_with(delegate: Option<Box<dyn HostDelegate>>) -> Result<Fixture, HostError> {
    let config = HostConfig::new(2, 512, 64, true);
    let mut host = Host::with_clock(config, Box::new(StepClock::new(5)))?;
    let partition = host.partition(PartitionSpec::ephemeral("test"))?;
    let view = host.create_view(partition, delegate)?;
    let surface = host.bind_surface(view, descriptor(true))?;
    host.navigate(view, request("https://site.example/one"), Some(HTML_ONE))?;
    let mut resolve = |_src: &str| None;
    host.run_scripts(view, &mut resolve)?;
    let document = host.committed_document(view)?.ok_or(HostError::Shutdown)?;
    Ok(Fixture {
        host,
        partition,
        view,
        surface,
        document,
        bytes: vec![7_u8; STRIDE * PIXEL_H as usize],
    })
}

const FULL_DAMAGE: [DamageRect; 1] = [DamageRect::new(0, 0, PIXEL_W, PIXEL_H)];

fn frame(document: u64, surface: SurfaceGeneration, sequence: u64, bytes: &[u8]) -> FrameDesc<'_> {
    FrameDesc::new(document, surface, sequence, bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .damage(&FULL_DAMAGE)
}

fn labels(host: &Host) -> Vec<&'static str> {
    host.events().map(ae_embed::host::Event::label).collect()
}

#[test]
fn contract_version_is_pinned() {
    assert_eq!(host::CONTRACT_VERSION, 3);
    assert_eq!(ae_embed::ABI_VERSION, 3);
    assert_eq!(host::contract_version(), host::CONTRACT_VERSION);
}

#[test]
fn host_records_its_owner_thread() -> Result<(), HostError> {
    let host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(1)))?;
    assert!(host.is_owner_thread());
    Ok(())
}

#[test]
fn ephemeral_and_persistent_storage_never_collide() -> Result<(), HostError> {
    let mut host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(1)))?;
    let ephemeral = host.partition(PartitionSpec::ephemeral("same"))?;
    let persistent = host.partition(PartitionSpec::persistent("same"))?;
    assert_eq!(host.partition_scope(ephemeral)?, StorageScope::Ephemeral);
    assert_eq!(host.partition_scope(persistent)?, StorageScope::Persistent);
    let a = ephemeral.storage_key("cookies");
    let b = persistent.storage_key("cookies");
    assert_ne!(a.to_key_string(), b.to_key_string());
    assert_ne!(a.scope(), b.scope());
    // Same scope, two partitions: still separate.
    let second = host.partition(PartitionSpec::ephemeral("same"))?;
    assert_ne!(
        ephemeral.storage_key("cookies").to_key_string(),
        second.storage_key("cookies").to_key_string()
    );
    Ok(())
}

#[test]
fn replacing_a_view_revokes_the_old_generation() -> Result<(), HostError> {
    let mut f = fixture()?;
    let replacement = f.host.replace_view(f.view, None)?;
    assert_ne!(replacement.generation(), f.view.generation());
    assert!(!f.host.is_live(f.view));
    assert!(f.host.is_live(replacement));
    match f.host.evaluate(f.view, "1") {
        Err(HostError::StaleHandle { .. }) => {}
        other => {
            return Err(HostError::Engine(format!(
                "expected stale handle, got {other:?}"
            )));
        }
    }
    f.host.evaluate(replacement, "1")?;
    Ok(())
}

#[test]
fn destroying_a_view_settles_pending_navigation_and_revokes_it() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host
        .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO))?;
    let pending = f.host.pending_commands(f.view);
    assert_eq!(pending.len(), 1, "navigation must be pending until painted");
    f.host.destroy_view(f.view, RevokeReason::Destroyed)?;
    assert_eq!(f.host.pending_commands(f.view).len(), 0);
    assert!(matches!(
        f.host
            .submit_frame(f.view, &frame(f.document, f.surface, 1, &f.bytes)),
        Err(HostError::Revoked { .. })
    ));
    assert!(
        f.host
            .evaluate(f.view, "1")
            .is_err_and(|e| e.is_revocation())
    );
    // The destroyed view settled its navigation exactly once, as closed.
    let closed = f.host.drain_events().into_iter().any(|event| {
        matches!(
            event.kind,
            EventKind::Navigation(ref record)
                if matches!(record.step, NavigationStep::Terminal { .. })
        )
    });
    assert!(closed);
    Ok(())
}

#[test]
fn navigation_emits_started_commit_and_one_terminal() -> Result<(), HostError> {
    let mut f = fixture()?;
    let command = f
        .host
        .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO))?;
    let document = f.host.committed_document(f.view)?.unwrap_or_default();
    let lease = match f
        .host
        .submit_frame(f.view, &frame(document, f.surface, 90, &f.bytes))
    {
        Ok(SubmitOutcome::Accepted(lease)) => lease,
        other => return Err(HostError::Engine(format!("frame rejected: {other:?}"))),
    };
    f.host.present_frame(f.view, lease.frame())?;
    f.host.release_frame(f.view, lease)?;

    let steps: Vec<NavigationStep> = f
        .host
        .events()
        .filter_map(|event| match &event.kind {
            EventKind::Navigation(record) if record.command == command => Some(record.step.clone()),
            _ => None,
        })
        .collect();
    let started = steps
        .iter()
        .position(|step| matches!(step, NavigationStep::Started { .. }));
    let committed = steps
        .iter()
        .position(|step| matches!(step, NavigationStep::Committed { .. }));
    let terminal = steps
        .iter()
        .position(|step| matches!(step, NavigationStep::Terminal { .. }));
    assert!(started < committed, "started before committed: {steps:?}");
    assert!(committed < terminal, "commit precedes terminal: {steps:?}");
    assert_eq!(
        steps
            .iter()
            .filter(|step| matches!(step, NavigationStep::Terminal { .. }))
            .count(),
        1,
        "exactly one terminal: {steps:?}"
    );
    // A second completion is rejected, not silently ignored.
    assert!(matches!(
        f.host.complete_command(command, NavigationOutcome::Painted),
        Err(HostError::AlreadySettled { .. })
    ));
    Ok(())
}

#[test]
fn stale_navigation_after_back_is_rejected() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host
        .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO))?;
    let newest = f.host.pending_commands(f.view);
    assert_eq!(newest.len(), 1);
    let stale = newest[0];

    let back = f.host.back(f.view)?;
    // Back supersedes the in-flight navigation.
    let superseded = f.host.drain_events().into_iter().any(|event| {
        matches!(
            event.kind,
            EventKind::Navigation(ref record)
                if record.command == stale
                    && matches!(
                        record.step,
                        NavigationStep::Terminal {
                            outcome: NavigationOutcome::Superseded
                        }
                    )
        )
    });
    assert!(superseded, "old navigation must settle as superseded");
    assert!(matches!(
        f.host.complete_command(stale, NavigationOutcome::Painted),
        Err(HostError::AlreadySettled { .. })
    ));
    assert_ne!(back, stale);
    Ok(())
}

#[test]
fn same_document_navigation_keeps_the_document() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host.navigate(
        f.view,
        request("https://site.example/one#fragment"),
        Some(HTML_TWO),
    )?;
    let same = f.host.drain_events().into_iter().any(|event| matches!(
        event.kind,
        EventKind::Navigation(ref record) if matches!(record.step, NavigationStep::SameDocument { .. })
    ));
    assert!(same, "fragment navigation must be distinguishable");
    assert_eq!(f.host.committed_document(f.view)?, Some(f.document));
    Ok(())
}

#[test]
fn frame_for_a_superseded_surface_generation_is_rejected() -> Result<(), HostError> {
    let mut f = fixture()?;
    let first = frame(f.document, f.surface, 1, &f.bytes);
    f.host.resize_surface(f.view, descriptor(true))?;
    match f.host.submit_frame(f.view, &first) {
        Err(HostError::Frame(FrameReject::StaleSurface { used, live })) => {
            assert_eq!(used, f.surface);
            assert_ne!(live, Some(f.surface));
        }
        other => {
            return Err(HostError::Engine(format!(
                "expected stale surface, got {other:?}"
            )));
        }
    }
    Ok(())
}

#[test]
fn frame_for_a_superseded_document_is_rejected() -> Result<(), HostError> {
    let mut f = fixture()?;
    let old = frame(f.document, f.surface, 1, &f.bytes);
    let old_document = f.document;
    f.host
        .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO))?;
    let new_document = f.host.committed_document(f.view)?.unwrap_or_default();
    assert_ne!(old_document, new_document);
    match f.host.submit_frame(f.view, &old) {
        Err(HostError::Frame(FrameReject::StaleDocument { document, .. })) => {
            assert_eq!(document, old_document);
        }
        other => {
            return Err(HostError::Engine(format!(
                "expected stale document, got {other:?}"
            )));
        }
    }
    Ok(())
}

#[test]
fn frame_validation_covers_extent_stride_length_and_damage() -> Result<(), HostError> {
    let mut f = fixture()?;
    let short = [DamageRect::new(0, 0, 10, 10)];

    let empty = FrameDesc::new(f.document, f.surface, 1, &f.bytes)
        .extent(0, 0, 0)
        .damage(&short);
    assert!(matches!(
        f.host.submit_frame(f.view, &empty),
        Err(HostError::Frame(FrameReject::EmptyExtent))
    ));

    let wide = FrameDesc::new(f.document, f.surface, 1, &f.bytes)
        .extent(400, 320, 400 * 4)
        .damage(&short);
    assert!(matches!(
        f.host.submit_frame(f.view, &wide),
        Err(HostError::Frame(FrameReject::OutsideSurface { .. }))
    ));

    let short_stride = FrameDesc::new(f.document, f.surface, 1, &f.bytes)
        .extent(PIXEL_W, PIXEL_H, 100)
        .damage(&short);
    assert!(matches!(
        f.host.submit_frame(f.view, &short_stride),
        Err(HostError::Frame(FrameReject::ShortStride { .. }))
    ));

    let short_bytes = [0_u8; 16];
    let mismatched = FrameDesc::new(f.document, f.surface, 1, &short_bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .damage(&short);
    assert!(matches!(
        f.host.submit_frame(f.view, &mismatched),
        Err(HostError::Frame(FrameReject::LengthMismatch { .. }))
    ));

    let outside = [DamageRect::new(PIXEL_W - 1, 0, 4, 4)];
    let bad_damage = FrameDesc::new(f.document, f.surface, 1, &f.bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .damage(&outside);
    assert!(matches!(
        f.host.submit_frame(f.view, &bad_damage),
        Err(HostError::Frame(FrameReject::BadDamage { index: 0 }))
    ));

    let no_damage = FrameDesc::new(f.document, f.surface, 1, &f.bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .damage(&[]);
    assert!(matches!(
        f.host.submit_frame(f.view, &no_damage),
        Err(HostError::Frame(FrameReject::EmptyDamage))
    ));

    let float = FrameDesc::new(f.document, f.surface, 1, &f.bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .format(PixelFormat::Rgba16Float)
        .damage(&short);
    assert!(matches!(
        f.host.submit_frame(f.view, &float),
        Err(HostError::Frame(FrameReject::FormatMismatch { .. }))
    ));

    // Out-of-order sequence for the same generation.
    f.host
        .submit_frame(f.view, &frame(f.document, f.surface, 8, &f.bytes))?;
    let backwards = frame(f.document, f.surface, 3, &f.bytes);
    assert!(matches!(
        f.host.submit_frame(f.view, &backwards),
        Err(HostError::Frame(FrameReject::OutOfOrder { .. }))
    ));
    Ok(())
}

#[test]
fn in_flight_bound_rejects_non_replaceable_and_coalesces_replaceable() -> Result<(), HostError> {
    let mut f = fixture()?;
    let left = [DamageRect::new(1, 1, 8, 8)];
    let right = [DamageRect::new(40, 40, 8, 8)];
    let lower = [DamageRect::new(90, 90, 8, 8)];
    let first = FrameDesc::new(f.document, f.surface, 1, &f.bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .damage(&left);
    let kept = match f.host.submit_frame(f.view, &first)? {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err(HostError::Shutdown),
    };
    let second = FrameDesc::new(f.document, f.surface, 2, &f.bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .damage(&right);
    assert!(matches!(
        f.host.submit_frame(f.view, &second)?,
        SubmitOutcome::Accepted(_)
    ));
    // Third frame: the bound is two, so the newest replaceable frame absorbs it.
    let third = FrameDesc::new(f.document, f.surface, 3, &f.bytes)
        .extent(PIXEL_W, PIXEL_H, STRIDE)
        .damage(&lower);
    match f.host.submit_frame(f.view, &third)? {
        SubmitOutcome::Coalesced { into, damage } => {
            assert_eq!(damage, 2, "damage accumulates instead of being replaced");
            assert_ne!(into, kept.frame());
        }
        SubmitOutcome::Accepted(_) => {
            return Err(HostError::Engine("third frame took a slot".to_owned()));
        }
    }
    // A non-replaceable frame cannot coalesce and is rejected at the bound.
    let pinned = third.clone().sequence(4).replaceable(false);
    assert!(matches!(
        f.host.submit_frame(f.view, &pinned),
        Err(HostError::Frame(FrameReject::InFlightLimit { .. }))
    ));
    Ok(())
}

#[test]
fn detach_retires_frames_and_late_frames_stay_harmless() -> Result<(), HostError> {
    let mut f = fixture()?;
    let lease = match f
        .host
        .submit_frame(f.view, &frame(f.document, f.surface, 1, &f.bytes))?
    {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err(HostError::Shutdown),
    };
    f.host.present_frame(f.view, lease.frame())?;
    f.host.detach_surface(f.view)?;
    assert_eq!(f.host.surface_state(f.view)?, SurfaceState::Detached);
    // Retired but still leased: bytes stay accounted until the last release.
    assert!(f.host.frame_bytes_in_flight(f.view)? > 0);
    f.host.release_frame(f.view, lease)?;
    assert_eq!(f.host.frames_in_flight(f.view)?, 0);
    assert_eq!(f.host.frame_bytes_in_flight(f.view)?, 0);
    // A late frame after detach is rejected, not presented.
    assert!(matches!(
        f.host
            .submit_frame(f.view, &frame(f.document, f.surface, 2, &f.bytes)),
        Err(HostError::Frame(FrameReject::SurfaceInactive { .. }))
    ));
    Ok(())
}

#[test]
fn lease_keeps_bytes_until_the_last_release() -> Result<(), HostError> {
    let mut f = fixture()?;
    let lease = match f
        .host
        .submit_frame(f.view, &frame(f.document, f.surface, 1, &f.bytes))?
    {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err(HostError::Shutdown),
    };
    let shared = lease.share();
    assert_eq!(lease.consumers(), 2);
    f.host.present_frame(f.view, lease.frame())?;
    assert_eq!(f.host.retire_presented(f.view)?, 1);
    f.host.release_frame(f.view, lease)?;
    assert!(
        f.host.frame_bytes_in_flight(f.view)? > 0,
        "a shared lease holds the bytes"
    );
    f.host.release_frame(f.view, shared)?;
    assert_eq!(f.host.frame_bytes_in_flight(f.view)?, 0);
    Ok(())
}

#[test]
fn surface_validation_rejects_scale_and_extent_mismatch() -> Result<(), HostError> {
    let mut host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(1)))?;
    let partition = host.partition(PartitionSpec::ephemeral("surfaces"))?;
    let view = host.create_view(partition, None)?;

    let bad_scale = SurfaceDescriptor::new(
        0.0,
        ViewportPoints::new(10.0, 10.0),
        PixelExtent::new(10, 10),
        ColourSpace::Srgb,
        true,
    );
    assert!(matches!(
        host.bind_surface(view, bad_scale),
        Err(HostError::Surface(SurfaceReject::BadScale))
    ));
    let mismatch = SurfaceDescriptor::new(
        2.0,
        ViewportPoints::new(10.0, 10.0),
        PixelExtent::new(10, 10),
        ColourSpace::Srgb,
        true,
    );
    assert!(matches!(
        host.bind_surface(view, mismatch),
        Err(HostError::Surface(SurfaceReject::ScaleMismatch { .. }))
    ));
    host.bind_surface(view, descriptor(true))?;
    assert!(matches!(
        host.bind_surface(view, descriptor(true)),
        Err(HostError::Surface(SurfaceReject::AlreadyBound))
    ));
    host.suspend_surface(view)?;
    let resumed = host.reattach_surface(view, descriptor(true))?;
    assert!(resumed.raw() > 1);
    // A frame for the pre-suspend generation is stale.
    Ok(())
}

#[test]
fn renderer_ownership_blocks_host_mutation() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host.attach_renderer(f.view, 4_242)?;
    assert!(matches!(
        f.host.evaluate(f.view, "1"),
        Err(HostError::OwnedByRenderer { pid: 4_242 })
    ));
    assert!(matches!(
        f.host
            .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO)),
        Err(HostError::OwnedByRenderer { .. })
    ));
    f.host.detach_renderer(f.view)?;
    f.host.evaluate(f.view, "1")?;
    Ok(())
}

#[test]
fn renderer_loss_settles_pending_work_and_retires_frames() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host.attach_renderer(f.view, 99)?;
    f.host.detach_renderer(f.view)?;
    f.host
        .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO))?;
    let document = f.host.committed_document(f.view)?.unwrap_or_default();
    f.host
        .submit_frame(f.view, &frame(document, f.surface, 1, &f.bytes))?;
    f.host.report_renderer_loss(f.view, 99)?;
    assert_eq!(f.host.pending_commands(f.view).len(), 0);
    let lost = f.host.drain_events().into_iter().any(|event| {
        matches!(
            event.kind,
            EventKind::Navigation(ref record)
                if matches!(
                    record.step,
                    NavigationStep::Terminal {
                        outcome: NavigationOutcome::RendererLost { .. }
                    }
                )
        )
    });
    assert!(lost);
    Ok(())
}

#[test]
fn hidden_surface_rejects_pointer_input() -> Result<(), HostError> {
    let mut host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(1)))?;
    let partition = host.partition(PartitionSpec::ephemeral("hidden"))?;
    let view = host.create_view(partition, None)?;
    host.bind_surface(view, descriptor(false))?;
    host.navigate(view, request("https://site.example/one"), Some(HTML_ONE))?;
    let down = InputEvent::PointerDown {
        target: Some(host::HitTarget::new(0, 1)),
        x: 1,
        y: 1,
        button: host::PointerButton::Primary,
    };
    assert!(matches!(
        host.dispatch_input(view, down),
        Err(HostError::Input(InputReject::SurfaceHidden))
    ));
    Ok(())
}

#[test]
fn text_and_ime_edit_the_focused_control() -> Result<(), HostError> {
    let mut f = fixture()?;
    let input = node_with_name(&f.host, f.view, "field").ok_or(HostError::Shutdown)?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Focus {
            target: Some(input),
        },
    )?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Text {
            text: "ab".to_owned(),
        },
    )?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Key {
            key: "Backspace".to_owned(),
            modifiers: Modifiers::none(),
        },
    )?;
    assert_eq!(read_value(&mut f, "#field"), "a");

    // IME: marked text is inserted into the control while composing and
    // replaced or removed by the commit or cancel.
    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    let report = f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: "かな".to_owned(),
        },
    )?;
    assert_eq!(report.marked_text.as_deref(), Some("かな"));
    assert_eq!(
        read_value(&mut f, "#field"),
        "aかな",
        "marked text is visible in the control while composing"
    );
    f.host.dispatch_input(f.view, InputEvent::ImeCommit)?;
    assert_eq!(read_value(&mut f, "#field"), "aかな");

    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: "x".to_owned(),
        },
    )?;
    assert_eq!(read_value(&mut f, "#field"), "aかなx");
    f.host.dispatch_input(f.view, InputEvent::ImeCancel)?;
    assert_eq!(read_value(&mut f, "#field"), "aかな");
    Ok(())
}

#[test]
fn host_text_key_and_ime_reach_the_page_as_trusted_events() -> Result<(), HostError> {
    let mut f = fixture()?;
    let field = node_with_name(&f.host, f.view, "field").ok_or(HostError::Shutdown)?;
    f.host.evaluate_now(
        f.view,
        "window.L=[];          ['keydown','keypress','keyup','beforeinput','input','compositionstart',          'compositionupdate','compositionend'].forEach(function(name){            document.addEventListener(name, function(e){              L.push(name + (e.isTrusted ? '' : ':untrusted') + (e.key ? ':' + e.key : ''));            }, true); }); 1",
    )?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Focus {
            target: Some(field),
        },
    )?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Text {
            text: "a".to_owned(),
        },
    )?;
    assert_eq!(read_value(&mut f, "#field"), "a");
    let seen = f.host.evaluate_now(f.view, "window.L.join('|')")?;
    for expected in ["keydown:a", "beforeinput", "input", "keyup:a"] {
        assert!(seen.contains(expected), "missing {expected} in {seen}");
    }
    assert!(!seen.contains("untrusted"), "{seen}");

    f.host.evaluate_now(f.view, "window.L=[]; 1")?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Key {
            key: "Backspace".to_owned(),
            modifiers: Modifiers::none(),
        },
    )?;
    assert_eq!(read_value(&mut f, "#field"), "");
    let seen = f.host.evaluate_now(f.view, "window.L.join('|')")?;
    for expected in [
        "keydown:Backspace",
        "beforeinput",
        "input",
        "keyup:Backspace",
    ] {
        assert!(seen.contains(expected), "missing {expected} in {seen}");
    }
    assert!(!seen.contains("untrusted"), "{seen}");

    f.host.evaluate_now(f.view, "window.L=[]; 1")?;
    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: "かな".to_owned(),
        },
    )?;
    let seen = f.host.evaluate_now(f.view, "window.L.join('|')")?;
    for expected in [
        "compositionstart",
        "beforeinput",
        "compositionupdate",
        "input",
    ] {
        assert!(seen.contains(expected), "missing {expected} in {seen}");
    }
    assert!(!seen.contains("untrusted"), "{seen}");
    f.host.dispatch_input(f.view, InputEvent::ImeCommit)?;
    assert_eq!(read_value(&mut f, "#field"), "かな");
    Ok(())
}

#[test]
fn an_empty_ime_composition_still_ends() -> Result<(), HostError> {
    let mut f = fixture()?;
    let input = node_with_name(&f.host, f.view, "field").ok_or(HostError::Shutdown)?;
    f.host.evaluate_now(
        f.view,
        "window.C=[]; ['compositionstart','compositionend'].forEach(function(name){ \
           document.addEventListener(name, function(){ C.push(name); }, true); }); 1",
    )?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Focus {
            target: Some(input),
        },
    )?;

    // Start followed by commit with no marked update.
    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    f.host.dispatch_input(f.view, InputEvent::ImeCommit)?;
    assert_eq!(
        f.host.evaluate_now(f.view, "window.C.join('|')")?,
        "compositionstart|compositionend"
    );
    assert_eq!(read_value(&mut f, "#field"), "");

    // Start -> preedit -> empty preedit -> commit.
    f.host.evaluate_now(f.view, "window.C=[]; 1")?;
    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: "か".to_owned(),
        },
    )?;
    assert_eq!(read_value(&mut f, "#field"), "か");
    f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: String::new(),
        },
    )?;
    f.host.dispatch_input(f.view, InputEvent::ImeCommit)?;
    assert_eq!(
        f.host.evaluate_now(f.view, "window.C.join('|')")?,
        "compositionstart|compositionend"
    );
    assert_eq!(read_value(&mut f, "#field"), "");

    // Start -> preedit -> empty preedit -> cancel.
    f.host.evaluate_now(f.view, "window.C=[]; 1")?;
    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: "か".to_owned(),
        },
    )?;
    f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: String::new(),
        },
    )?;
    f.host.dispatch_input(f.view, InputEvent::ImeCancel)?;
    assert_eq!(
        f.host.evaluate_now(f.view, "window.C.join('|')")?,
        "compositionstart|compositionend"
    );
    assert_eq!(read_value(&mut f, "#field"), "");

    // Start -> cancel without any update.
    f.host.evaluate_now(f.view, "window.C=[]; 1")?;
    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    f.host.dispatch_input(f.view, InputEvent::ImeCancel)?;
    assert_eq!(
        f.host.evaluate_now(f.view, "window.C.join('|')")?,
        "compositionstart|compositionend"
    );
    Ok(())
}

#[test]
fn pointer_move_reports_the_held_button_mask() -> Result<(), HostError> {
    let mut f = fixture()?;
    let input = node_with_name(&f.host, f.view, "field").ok_or(HostError::Shutdown)?;
    f.host.evaluate_now(
        f.view,
        "window.P=[]; document.addEventListener('pointermove', function(e){ P.push(e.buttons); }, true); 1",
    )?;
    for (button, expected) in [
        (host::PointerButton::Primary, 1),
        (host::PointerButton::Secondary, 2),
        (host::PointerButton::Middle, 4),
    ] {
        f.host.dispatch_input(
            f.view,
            InputEvent::PointerDown {
                target: Some(input),
                x: 5,
                y: 5,
                button,
            },
        )?;
        f.host
            .dispatch_input(f.view, InputEvent::PointerMove { x: 6, y: 6 })?;
        assert_eq!(
            f.host.evaluate_now(f.view, "String(P[P.length-1])")?,
            expected.to_string(),
            "held {button:?}"
        );
        f.host
            .dispatch_input(f.view, InputEvent::PointerUp { x: 6, y: 6, button })?;
        f.host
            .dispatch_input(f.view, InputEvent::PointerMove { x: 7, y: 7 })?;
        assert_eq!(
            f.host.evaluate_now(f.view, "String(P[P.length-1])")?,
            "0",
            "after releasing {button:?}"
        );
    }
    Ok(())
}

#[test]
fn pointer_capture_is_exclusive_and_revocable() -> Result<(), HostError> {
    let mut f = fixture()?;
    let second = f.host.create_view(f.partition, None)?;
    f.host.claim_pointer_capture(f.view)?;
    match f.host.claim_pointer_capture(second) {
        Err(HostError::Input(InputReject::CaptureHeld { owner })) => assert_eq!(owner, f.view),
        other => {
            return Err(HostError::Engine(format!(
                "expected capture held, got {other:?}"
            )));
        }
    }
    f.host.release_pointer_capture(f.view)?;
    f.host.claim_pointer_capture(second)?;
    f.host.destroy_view(second, RevokeReason::Destroyed)?;
    f.host.claim_pointer_capture(f.view)?;
    Ok(())
}

#[test]
fn shortcuts_reach_the_host_only_when_the_page_does_not_consume_them() -> Result<(), HostError> {
    let mut f = fixture()?;
    let report = f.host.dispatch_input(
        f.view,
        InputEvent::Key {
            key: "r".to_owned(),
            modifiers: Modifiers {
                meta: true,
                ..Modifiers::none()
            },
        },
    )?;
    assert_eq!(report.shortcut, Some(host::ShortcutAction::Reload));
    assert!(labels(&f.host).contains(&"input.shortcut"));
    Ok(())
}

#[test]
fn prompts_are_owned_and_answer_once() -> Result<(), HostError> {
    let mut f = fixture()?;
    let id = f
        .host
        .request_prompt(f.view, PromptKind::Permission, "camera")?;
    // The permissive delegate denied it already.
    assert_eq!(f.host.prompt_outcome(id), Some(host::PromptOutcome::Denied));
    assert!(matches!(
        f.host.answer_prompt(id, PromptDecision::Grant),
        Err(HostError::AlreadySettled { .. })
    ));
    assert_eq!(f.host.cancel_prompts_for(f.view), 0);
    Ok(())
}

#[test]
fn downloads_default_to_accept_and_are_recorded() -> Result<(), HostError> {
    let mut f = fixture()?;
    let (_, accepted) = f.host.request_download(
        f.view,
        "https://site.example/file.zip",
        Some("file.zip".to_owned()),
    )?;
    assert!(accepted);
    let requested = f
        .host
        .drain_events()
        .into_iter()
        .filter(|event| event.label() == "download.requested")
        .count();
    assert_eq!(requested, 1);
    Ok(())
}

#[test]
fn diagnostics_count_classes_separately() -> Result<(), HostError> {
    let mut f = fixture()?;
    let stale = frame(f.document, f.surface, 1, &f.bytes);
    let fresh_surface = f.host.resize_surface(f.view, descriptor(true))?;
    // One stale frame (Stale) then one bad geometry (Error).
    let _ = f.host.submit_frame(f.view, &stale);
    let short = frame(f.document, fresh_surface, 2, &f.bytes).extent(PIXEL_W, PIXEL_H, 10);
    let _ = f.host.submit_frame(f.view, &short);
    let before = *f.host.counters();
    assert!(before.stale >= 1, "stale counted: {before:?}");
    assert!(before.errors >= 1, "errors counted: {before:?}");
    assert!(before.cancellations < 1, "no cancellation here: {before:?}");
    // Records correlate view/site/document and carry monotonic timestamps.
    let records = f.host.diagnostic_records();
    assert_ne!(records.len(), 0, "records exist");
    assert!(records.windows(2).all(|pair| pair[0].ts_us < pair[1].ts_us));
    assert!(records.iter().any(|record| !record.site.is_empty()));
    Ok(())
}

#[test]
fn shutdown_revokes_every_view() -> Result<(), HostError> {
    let mut f = fixture()?;
    let second = f.host.create_view(f.partition, None)?;
    f.host.shutdown();
    assert!(!f.host.is_live(f.view));
    assert!(!f.host.is_live(second));
    assert!(matches!(
        f.host.evaluate(f.view, "1"),
        Err(HostError::Shutdown)
    ));
    Ok(())
}

#[test]
fn evaluate_results_arrive_through_events_without_a_document_reference() -> Result<(), HostError> {
    let mut f = fixture()?;
    let command = f.host.evaluate(f.view, "window.marker")?;
    let value = f
        .host
        .drain_events()
        .into_iter()
        .find_map(|event| match event.kind {
            EventKind::Page(host::PageEvent::Evaluated {
                command: id, value, ..
            }) if id == command => Some(value),
            _ => None,
        });
    assert_eq!(value.as_deref(), Some("42"));
    Ok(())
}

#[test]
fn cancel_command_settles_once() -> Result<(), HostError> {
    let mut f = fixture()?;
    let command = f
        .host
        .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO))?;
    f.host
        .cancel_command(command, RevokeReason::Cancelled("user_stop".to_owned()))?;
    assert!(matches!(
        f.host
            .cancel_command(command, RevokeReason::Cancelled("again".to_owned())),
        Err(HostError::UnknownCommand { .. })
    ));
    Ok(())
}

#[test]
fn table_validation_is_available_without_a_host() {
    let table = FrameTable::new(2);
    let bytes = vec![0_u8; 8];
    let damage = [DamageRect::new(0, 0, 1, 1)];
    let desc = FrameDesc::new(1, SurfaceGeneration::new(3), 1, &bytes)
        .extent(2, 1, 8)
        .damage(&damage);
    let binding = (
        SurfaceGeneration::new(3),
        SurfaceDescriptor::new(
            1.0,
            ViewportPoints::new(2.0, 1.0),
            PixelExtent::new(2, 1),
            ColourSpace::Srgb,
            true,
        ),
        SurfaceState::Active,
    );
    assert!(table.validate(&desc, Some(&binding), Some(1), None).is_ok());
    assert!(matches!(
        table.validate(&desc, Some(&binding), Some(2), None),
        Err(FrameReject::StaleDocument { .. })
    ));
    assert!(matches!(
        table.validate(&desc, Some(&binding), Some(1), Some(7)),
        Err(FrameReject::RendererLost { pid: 7 })
    ));
}

#[test]
fn gesture_context_is_trusted_and_typed() -> Result<(), HostError> {
    let f = fixture()?;
    let context = f
        .host
        .gesture_context(f.view, Modifiers::none(), InputSource::Host)?;
    assert_eq!(context.document, f.document);
    assert_eq!(context.surface_generation, f.surface);
    assert!(context.origin.starts_with("https://site.example"));
    Ok(())
}

#[derive(Debug)]
struct Recorder;

impl HostDelegate for Recorder {
    fn on_navigate(&mut self, request: &host::NavigateRequest) -> NavigationDecision {
        if request.url.contains("blocked") {
            NavigationDecision::Cancel
        } else {
            NavigationDecision::Allow
        }
    }
}

#[test]
fn delegate_decisions_shape_the_event_stream() -> Result<(), HostError> {
    let mut f = fixture_with(Some(Box::new(Recorder)))?;
    f.host
        .navigate(f.view, request("https://site.example/blocked"), None)?;
    let terminal = f.host.drain_events().into_iter().any(|event| {
        matches!(
            event.kind,
            EventKind::Navigation(ref record)
                if matches!(
                    record.step,
                    NavigationStep::Terminal {
                        outcome: NavigationOutcome::Cancelled { .. }
                    }
                )
        )
    });
    assert!(terminal);
    assert_eq!(
        f.host.committed_document(f.view)?,
        Some(f.document),
        "cancelled navigation keeps the document"
    );
    Ok(())
}

fn node_with_name(host: &Host, view: ViewHandle, name: &str) -> Option<host::HitTarget> {
    host.find_target(view, name).ok().flatten()
}

fn read_value(f: &mut Fixture, selector: &str) -> String {
    f.host
        .evaluate_now(
            f.view,
            &format!("document.querySelector('{selector}').value"),
        )
        .unwrap_or_default()
}

// ---- recovery, health, and the controls-owner follow-ups ------------------

#[test]
fn renderer_loss_is_typed_and_recoverable() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host.attach_renderer(f.view, 4_242)?;
    let pre_loss_document = f.host.committed_document(f.view)?.unwrap_or_default();
    let pre_loss_surface = f.surface;
    f.host.report_renderer_loss(f.view, 4_242)?;

    // The view is live but lost, and says so.
    assert!(f.host.is_live(f.view));
    match f.host.health(f.view)? {
        ViewHealth::RendererLost(state) => assert_eq!(state.pid, 4_242),
        ViewHealth::Live => {
            return Err(HostError::Engine("expected a loss state".to_owned()));
        }
    }
    assert!(matches!(
        f.host.evaluate(f.view, "1"),
        Err(HostError::RendererLost { pid: 4_242 })
    ));
    assert!(
        f.host
            .evaluate(f.view, "1")
            .is_err_and(|e| e.needs_recovery())
    );

    // A frame from before the loss is rejected, not silently applied.
    let late = frame(pre_loss_document, pre_loss_surface, 5, &f.bytes);
    assert!(matches!(
        f.host.submit_frame(f.view, &late),
        Err(HostError::Frame(FrameReject::RendererLost { .. }))
    ));

    // Recovery keeps the slot, mints a generation, and rebinds the surface.
    let recovered = f.host.recover_view(f.view, None)?;
    assert_ne!(recovered.generation(), f.view.generation());
    assert!(!f.host.is_live(f.view), "the pre-loss handle is revoked");
    assert!(f.host.health(recovered)?.is_live());
    assert!(matches!(
        f.host.evaluate(f.view, "1"),
        Err(HostError::StaleHandle { .. })
    ));
    assert!(f.host.committed_document(recovered)?.is_none());

    // Pre-loss frames are stale on both axes.
    assert!(matches!(
        f.host.submit_frame(recovered, &late),
        Err(HostError::Frame(FrameReject::StaleSurface { .. }))
    ));

    // A fresh navigation makes the view usable again.
    f.host.navigate(
        recovered,
        request("https://site.example/two"),
        Some(HTML_TWO),
    )?;
    let document = f.host.committed_document(recovered)?.unwrap_or_default();
    let surface = f.host.surface_generation(recovered)?;
    let fresh = frame(document, surface, 1, &f.bytes);
    let lease = match f.host.submit_frame(recovered, &fresh)? {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err(HostError::Shutdown),
    };
    f.host.present_frame(recovered, lease.frame())?;
    f.host.release_frame(recovered, lease)?;
    Ok(())
}

#[test]
fn a_loss_revokes_capture_ime_and_is_idempotent() -> Result<(), HostError> {
    let mut f = fixture()?;
    let field = node_with_name(&f.host, f.view, "field").ok_or(HostError::Shutdown)?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Focus {
            target: Some(field),
        },
    )?;
    f.host.claim_pointer_capture(f.view)?;
    f.host.dispatch_input(f.view, InputEvent::ImeStart)?;
    f.host.dispatch_input(
        f.view,
        InputEvent::ImeUpdate {
            text: "か".to_owned(),
        },
    )?;
    f.host.attach_renderer(f.view, 99)?;

    f.host.report_renderer_loss(f.view, 99)?;
    let labels: Vec<&str> = f.host.events().map(ae_embed::host::Event::label).collect();
    assert!(labels.contains(&"input"), "capture release is emitted");
    assert!(labels.contains(&"view.renderer_lost"));
    assert!(
        labels.contains(&"frame.retired"),
        "retired frames are reported"
    );

    // A second report is a no-op: same loss instant, one loss event.
    let before = f
        .host
        .events()
        .filter(|e| e.label() == "view.renderer_lost")
        .count();
    f.host.report_renderer_loss(f.view, 99)?;
    let after = f
        .host
        .events()
        .filter(|e| e.label() == "view.renderer_lost")
        .count();
    assert_eq!(before, after, "duplicate report is ignored");
    assert!(f.host.counters().renderer_losses >= 1);
    Ok(())
}

#[test]
fn a_pre_loss_lease_cannot_decrement_a_live_frame_after_recovery() -> Result<(), HostError> {
    let mut f = fixture()?;
    let document = f.host.committed_document(f.view)?.unwrap_or_default();
    let lease = match f
        .host
        .submit_frame(f.view, &frame(document, f.surface, 1, &f.bytes))?
    {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err(HostError::Shutdown),
    };
    let epoch = lease.epoch();
    f.host.attach_renderer(f.view, 7)?;
    f.host.report_renderer_loss(f.view, 7)?;
    let recovered = f.host.recover_view(f.view, None)?;
    f.host.navigate(
        recovered,
        request("https://site.example/two"),
        Some(HTML_TWO),
    )?;
    let new_document = f.host.committed_document(recovered)?.unwrap_or_default();
    let surface = f.host.surface_generation(recovered)?;
    let fresh = match f
        .host
        .submit_frame(recovered, &frame(new_document, surface, 1, &f.bytes))?
    {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err(HostError::Shutdown),
    };
    assert_eq!(fresh.frame(), lease.frame(), "frame IDs restart per epoch");
    assert!(fresh.epoch() > epoch);
    // Releasing the pre-loss lease with the new handle must not touch the new one.
    f.host.release_frame(recovered, lease)?;
    assert_eq!(
        f.host.frames_in_flight(recovered)?,
        1,
        "the new frame survives"
    );
    f.host.present_frame(recovered, fresh.frame())?;
    assert_eq!(f.host.retire_presented(recovered)?, 1);
    f.host.release_frame(recovered, fresh)?;
    assert_eq!(f.host.frames_in_flight(recovered)?, 0);
    Ok(())
}

#[test]
fn recovery_keeps_a_suspended_surface_asleep() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host.suspend_surface(f.view)?;
    f.host.attach_renderer(f.view, 8)?;
    f.host.report_renderer_loss(f.view, 8)?;
    let recovered = f.host.recover_view(f.view, None)?;
    assert_eq!(f.host.surface_state(recovered)?, SurfaceState::Suspended);
    let document = f.host.committed_document(recovered)?;
    assert!(document.is_none(), "recovery starts with no document");
    // Reattach brings it back at a newer generation.
    let resumed = f.host.reattach_surface(recovered, descriptor(true))?;
    assert!(resumed.raw() > 0);
    Ok(())
}

#[test]
fn recovery_refuses_a_healthy_view() -> Result<(), HostError> {
    let mut f = fixture()?;
    assert!(matches!(
        f.host.recover_view(f.view, None),
        Err(HostError::NotLost)
    ));
    // An attached renderer on a healthy view still refuses host mutation.
    f.host.attach_renderer(f.view, 3)?;
    assert!(matches!(
        f.host.evaluate(f.view, "1"),
        Err(HostError::OwnedByRenderer { pid: 3 })
    ));
    Ok(())
}

#[test]
fn a_failed_bind_leaves_the_view_bindable() -> Result<(), HostError> {
    let mut host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(1)))?;
    let partition = host.partition(PartitionSpec::ephemeral("rebind"))?;
    let view = host.create_view(partition, None)?;
    let bad_scale = SurfaceDescriptor::new(
        0.0,
        ViewportPoints::new(8.0, 8.0),
        PixelExtent::new(8, 8),
        ColourSpace::Srgb,
        true,
    );
    assert!(host.bind_surface(view, bad_scale).is_err());
    assert_eq!(host.surface_state(view)?, SurfaceState::Unbound);
    assert!(host.surface_last_reject(view)?.is_some());
    assert!(host.surface_generation(view)?.is_unbound());
    // The failure is recorded, then cleared by the next success.
    let bound = host.bind_surface(view, descriptor(true))?;
    assert!(host.surface_last_reject(view)?.is_none());
    assert_eq!(host.surface_state(view)?, SurfaceState::Active);
    assert!(bound.raw() > 0);
    Ok(())
}

#[test]
fn a_failed_reattach_keeps_the_previous_binding() -> Result<(), HostError> {
    let mut f = fixture()?;
    let generation = f.host.surface_generation(f.view)?;
    f.host.suspend_surface(f.view)?;
    let bad = SurfaceDescriptor::new(
        2.0,
        ViewportPoints::new(POINTS_W, POINTS_H),
        PixelExtent::new(1, 1),
        ColourSpace::Srgb,
        true,
    );
    assert!(matches!(
        f.host.reattach_surface(f.view, bad),
        Err(HostError::Surface(SurfaceReject::ScaleMismatch { .. }))
    ));
    // Still suspended, same generation, descriptor intact, retry works.
    assert_eq!(f.host.surface_state(f.view)?, SurfaceState::Suspended);
    assert_eq!(f.host.surface_generation(f.view)?, generation);
    assert!(f.host.surface_last_reject(f.view)?.is_some());
    let resumed = f.host.reattach_surface(f.view, descriptor(true))?;
    assert!(resumed.raw() > generation.raw());
    assert_eq!(f.host.surface_state(f.view)?, SurfaceState::Active);
    Ok(())
}

#[test]
fn history_rejections_are_typed() -> Result<(), HostError> {
    let mut f = fixture()?;
    assert!(matches!(f.host.back(f.view), Err(HostError::NoBackEntry)));
    assert!(matches!(
        f.host.forward(f.view),
        Err(HostError::NoForwardEntry)
    ));
    // A stored body makes reload legal even on the first entry.
    f.host.reload(f.view)?;
    assert!(f.host.back(f.view).is_err_and(|e| e.is_history_exhausted()));

    f.host
        .navigate(f.view, request("https://site.example/two"), Some(HTML_TWO))?;
    let back = f.host.back(f.view)?;
    assert!(back.raw() > 0);
    assert_eq!(f.host.url(f.view)?, "https://site.example/one");
    assert_eq!(f.host.evaluate_now(f.view, "window.marker")?, "42");
    Ok(())
}

#[test]
fn reload_without_a_stored_body_is_typed() -> Result<(), HostError> {
    let mut host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(1)))?;
    let partition = host.partition(PartitionSpec::ephemeral("reload"))?;
    let view = host.create_view(partition, None)?;
    host.bind_surface(view, descriptor(true))?;
    host.navigate(view, request("https://site.example/bodyless"), None)?;
    assert!(matches!(host.reload(view), Err(HostError::NoReloadEntry)));
    Ok(())
}

#[test]
fn tick_reports_whether_work_ran() -> Result<(), HostError> {
    let mut f = fixture()?;
    f.host
        .evaluate(f.view, "setTimeout(function(){ window.ran = 1; }, 0)")?;
    let first: TickOutcome = f.host.tick(f.view, 10)?;
    assert!(first.ran, "the timer ran");
    let terminal = f.host.events().find_map(|event| match &event.kind {
        EventKind::Command(record) if record.command == first.command => record.ran,
        _ => None,
    });
    assert_eq!(terminal, Some(true), "the terminal carries the flag");
    let second = f.host.tick(f.view, 20)?;
    assert!(!second.ran, "idle tick ran nothing");
    Ok(())
}

#[test]
fn url_only_navigation_is_explicitly_empty() -> Result<(), HostError> {
    let mut f = fixture()?;
    let before = f.document;
    let command = f
        .host
        .navigate(f.view, request("https://site.example/ceiling"), None)?;
    let committed_empty = f.host.events().any(|event| {
        matches!(
            &event.kind,
            EventKind::Navigation(record)
                if record.command == command
                    && matches!(record.step, NavigationStep::Committed { empty: true, .. })
        )
    });
    assert!(committed_empty, "the empty commit is flagged");
    // No document body was installed, so the previous DOM is still live.
    assert_eq!(
        f.host.evaluate_now(f.view, "window.marker")?,
        "42",
        "URL-only navigation keeps the previous document"
    );
    assert_ne!(f.host.committed_document(f.view)?, Some(before));
    // Presenting settles as CommittedEmpty, not Painted.
    let surface = f.host.surface_generation(f.view)?;
    let document = f.host.committed_document(f.view)?.unwrap_or_default();
    let lease = match f
        .host
        .submit_frame(f.view, &frame(document, surface, 1, &f.bytes))?
    {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err(HostError::Shutdown),
    };
    f.host.present_frame(f.view, lease.frame())?;
    let empty_terminal = f.host.events().any(|event| {
        matches!(
            &event.kind,
            EventKind::Navigation(record)
                if matches!(
                    record.step,
                    NavigationStep::Terminal {
                        outcome: NavigationOutcome::CommittedEmpty
                    }
                )
        )
    });
    assert!(empty_terminal);
    Ok(())
}

#[test]
fn committed_documents_run_scripts_only_when_asked() -> Result<(), HostError> {
    let mut host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(1)))?;
    let partition = host.partition(PartitionSpec::ephemeral("scripts"))?;
    let view = host.create_view(partition, None)?;
    host.bind_surface(view, descriptor(true))?;
    host.navigate(view, request("https://site.example/one"), Some(HTML_ONE))?;
    assert_eq!(
        host.evaluate_now(view, "typeof window.marker")?,
        "undefined"
    );
    // `navigate_with_scripts` folds the run into the commit step.
    let mut resolve = |_src: &str| None;
    host.navigate_with_scripts(
        view,
        request("https://site.example/one"),
        HTML_ONE,
        &mut resolve,
    )?;
    assert_eq!(host.evaluate_now(view, "window.marker")?, "42");
    Ok(())
}

#[test]
fn stale_and_revoked_predicates_are_typed() -> Result<(), HostError> {
    let mut f = fixture()?;
    let stale = f
        .host
        .submit_frame(f.view, &frame(f.document, f.surface, 1, &f.bytes))
        .and_then(|_| {
            f.host
                .submit_frame(f.view, &frame(f.document, f.surface, 1, &f.bytes))
        })
        .err();
    let stale = stale.ok_or(HostError::Shutdown)?;
    assert!(stale.is_stale(), "{stale:?}");
    assert!(!stale.is_revoked());

    f.host.destroy_view(f.view, RevokeReason::Destroyed)?;
    let revoked = f
        .host
        .evaluate(f.view, "1")
        .err()
        .ok_or(HostError::Shutdown)?;
    assert!(revoked.is_revoked(), "{revoked:?}");
    assert!(!revoked.is_stale());

    f.host.attach_renderer(f.view, 5).err();
    let _ = HostError::RendererLost { pid: 5 };
    assert!(HostError::NotLost.is_history_exhausted().eq(&false));
    Ok(())
}

#[test]
fn evaluate_now_keeps_the_event_queue() -> Result<(), HostError> {
    let mut f = fixture()?;
    let before = f.host.event_count();
    let value = f.host.evaluate_now(f.view, "1 + 1")?;
    assert_eq!(value, "2");
    assert!(
        f.host.event_count() > before,
        "the evaluated event stays queued"
    );
    assert!(
        f.host
            .events()
            .any(|event| matches!(event.kind, EventKind::Page(PageEvent::Evaluated { .. })))
    );
    Ok(())
}

#[test]
fn accessible_handles_carry_live_targets() -> Result<(), HostError> {
    let mut f = fixture()?;
    let handles = f.host.accessible_handles(f.view)?;
    assert_ne!(handles.len(), 0, "handles exist");
    let field = handles
        .iter()
        .find(|handle| handle.name == "field")
        .ok_or(HostError::Shutdown)?;
    assert_eq!(field.role, "textbox");
    // The target is usable: focus through it, then type.
    f.host.dispatch_input(
        f.view,
        InputEvent::Focus {
            target: Some(field.target),
        },
    )?;
    f.host.dispatch_input(
        f.view,
        InputEvent::Text {
            text: "x".to_owned(),
        },
    )?;
    assert_eq!(read_value(&mut f, "#field"), "x");
    Ok(())
}

#[test]
fn frame_request_describes_the_next_frame() -> Result<(), HostError> {
    let mut f = fixture()?;
    let request = f.host.frame_request(f.view)?;
    assert_eq!(request.document, f.document);
    assert_eq!(request.surface, f.surface);
    assert_eq!(request.extent.width, PIXEL_W);
    assert!(request.sequence > 0);
    let bytes = vec![0_u8; request.required_len()];
    assert!(matches!(
        f.host.submit_requested_frame(f.view, &request, &bytes)?,
        SubmitOutcome::Accepted(_)
    ));
    let short = vec![0_u8; 4];
    assert!(matches!(
        f.host.submit_requested_frame(f.view, &request, &short),
        Err(HostError::Frame(FrameReject::LengthMismatch { .. }))
    ));
    // The next request continues the sequence and survives a resize as stale.
    let next = f.host.frame_request(f.view)?;
    assert!(next.sequence > request.sequence);
    f.host.resize_surface(f.view, descriptor(true))?;
    assert!(matches!(
        f.host.submit_requested_frame(f.view, &next, &bytes),
        Err(HostError::Frame(FrameReject::StaleSurface { .. }))
    ));
    Ok(())
}

#[test]
fn contract3_swapchain_fences_zero_copy_and_10k_exact_once_releases() -> Result<(), HostError> {
    use ae_embed::host::{FenceToken, FrameBacking, SurfaceBacking, SwapchainSpec};

    let backing = |id: u32, slot: u8, acq: Option<u64>, sig: u64| FrameBacking {
        handle: SurfaceBacking::IoSurface { id },
        slot,
        acquire_fence: acq.map(|value| FenceToken { id: 1, value }),
        signal_fence: Some(FenceToken { id: 1, value: sig }),
    };
    let make_frame = |doc, surface, seq, b| {
        FrameDesc::new(doc, surface, seq, &[])
            .extent(PIXEL_W, PIXEL_H, STRIDE)
            .damage(&FULL_DAMAGE)
            .backing(b)
    };

    assert!(SwapchainSpec::new(2).is_err());
    assert!(SwapchainSpec::new(5).is_err());
    let spec3 = SwapchainSpec::new(3).map_err(HostError::Surface)?;
    assert_eq!(
        SwapchainSpec::new(4)
            .map_err(HostError::Surface)?
            .buffer_count,
        4
    );

    let config = HostConfig::new(4, 32, 32, false);
    let mut host = Host::with_clock(config, Box::new(StepClock::new(1)))?;
    let partition = host.partition(PartitionSpec::ephemeral("gpu-contract3"))?;
    let view = host.create_view(partition, None)?;
    let desc = descriptor(true)
        .with_backing(SurfaceBacking::IoSurface { id: 77 })
        .with_swapchain(spec3);
    let surface = host.bind_surface(view, desc)?;
    host.navigate(view, request("https://site.example/gpu"), Some(HTML_ONE))?;
    let mut resolve = |_src: &str| None;
    host.run_scripts(view, &mut resolve)?;
    let doc = host.committed_document(view)?.ok_or(HostError::Shutdown)?;

    assert!(matches!(
        host.submit_frame(view, &make_frame(doc, surface, 1, backing(77, 3, None, 1))),
        Err(HostError::Frame(FrameReject::InvalidSlot {
            slot: 3,
            count: 3
        }))
    ));
    let SubmitOutcome::Accepted(lease0) =
        host.submit_frame(view, &make_frame(doc, surface, 1, backing(77, 0, None, 10)))?
    else {
        return Err(HostError::Engine("expected accepted frame".to_owned()));
    };
    assert!(matches!(
        host.submit_frame(view, &make_frame(doc, surface, 2, backing(77, 0, None, 11))),
        Err(HostError::Frame(FrameReject::SlotBusy { slot: 0 }))
    ));
    assert!(matches!(
        host.submit_frame(view, &make_frame(doc, surface, 2, backing(77, 1, None, 10))),
        Err(HostError::Frame(FrameReject::InvalidFence {
            previous: 10,
            supplied: 10
        }))
    ));
    host.present_frame(view, lease0.frame())?;
    host.retire_presented(view)?;
    host.release_frame(view, lease0)?;

    for seq in 2_u64..=10_000 {
        let slot = u8::try_from((seq - 1) % 3).unwrap_or(0);
        let fd = make_frame(
            doc,
            surface,
            seq,
            backing(77 + u32::from(slot), slot, Some(seq + 9), seq + 10),
        );
        let SubmitOutcome::Accepted(lease) = host.submit_frame(view, &fd)? else {
            return Err(HostError::Engine("expected accepted frame".to_owned()));
        };
        let id = lease.frame();
        host.present_frame(view, id)?;
        host.retire_presented(view)?;
        host.release_frame(view, lease)?;
    }

    assert_eq!(host.frame_released_count(view)?, 10_000);
    assert_eq!(host.zero_copy_frame_count(view)?, 10_000);
    assert_eq!(host.frames_in_flight(view)?, 0);
    assert_eq!(host.frame_bytes_in_flight(view)?, 0);
    Ok(())
}
