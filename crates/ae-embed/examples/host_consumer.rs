//! A host with no document reference: the whole flow through `ae_embed::host`.
//!
//! Run with `cargo run -p ae-embed --example host_consumer`. It mints a
//! partition, binds a surface, navigates, presents one frame, then exercises the
//! three rejection paths a host must survive: a stale surface generation, a
//! coalesced submission under the in-flight bound, and a revoked view.
//!
//! This file only uses `ae_embed::host`, so it also demonstrates that no
//! `ae-shell`, `Embed`, `WebView`, or `RefCell<Document>` type is required.

#![allow(clippy::print_stdout)]

use ae_embed::host::{
    ColourSpace, DamageRect, FrameDesc, Host, HostConfig, NavigateRequest, PermissiveDelegate,
    PixelExtent, RevokeReason, StepClock, StorageScope, SubmitOutcome, SurfaceDescriptor,
    ViewportPoints,
};
use ae_embed::sdk::PartitionSpec;

const HTML: &str = "<!doctype html><html><body><h1>host consumer</h1>\
                    <script>window.marker = 41 + 1;</script></body></html>";

fn request_of(url: &str) -> NavigateRequest {
    NavigateRequest {
        url: url.to_owned(),
        same_document: false,
        replace: false,
    }
}

fn descriptor(width: f64, height: f64) -> SurfaceDescriptor {
    let viewport = ViewportPoints::new(width, height);
    let (pixel_width, pixel_height) = viewport.to_pixels(2.0);
    SurfaceDescriptor::new(
        2.0,
        viewport,
        PixelExtent::new(pixel_width, pixel_height),
        ColourSpace::Srgb,
        true,
    )
}

#[allow(clippy::too_many_lines)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut host = Host::with_clock(HostConfig::default(), Box::new(StepClock::new(100)))?;
    println!("contract version {}", ae_embed::host::CONTRACT_VERSION);

    let ephemeral = host.partition(PartitionSpec::ephemeral("private"))?;
    let persistent = host.partition(PartitionSpec::persistent("private"))?;
    println!(
        "same name, different storage: {} vs {} (scopes {:?}/{:?})",
        ephemeral.storage_key("cookies"),
        persistent.storage_key("cookies"),
        ephemeral.scope(),
        persistent.scope()
    );
    assert_eq!(host.partition_scope(ephemeral)?, StorageScope::Ephemeral);

    let view = host.create_view(ephemeral, Some(Box::new(PermissiveDelegate)))?;
    let surface = host.bind_surface(view, descriptor(320.0, 240.0))?;

    let navigation = host.navigate(view, request_of("https://consumer.example/one"), Some(HTML))?;
    for event in host.drain_events() {
        println!("event {:<16} {}", event.label(), event.correlation);
    }
    let mut resolve = |_src: &str| None;
    host.run_scripts(view, &mut resolve)?;
    let document = host.committed_document(view)?.unwrap_or_default();
    println!(
        "navigation {} committed document {document}",
        navigation.raw()
    );

    let bytes = vec![0_u8; 320 * 2 * 4 * 240 * 2];
    let damage = [DamageRect::new(0, 0, 640, 480)];
    let frame = FrameDesc::new(document, surface, 1, &bytes)
        .extent(640, 480, 640 * 4)
        .damage(&damage);
    let SubmitOutcome::Accepted(lease) = host.submit_frame(view, &frame)? else {
        return Err("first frame was not accepted".into());
    };
    host.present_frame(view, lease.frame())?;
    host.release_frame(view, lease)?;
    println!(
        "frame presented and released, in flight now {}",
        host.frames_in_flight(view)?
    );

    // A late frame for the superseded surface generation must not be applied.
    let resized = host.resize_surface(view, descriptor(400.0, 300.0))?;
    let stale = FrameDesc::new(document, surface, 2, &bytes)
        .extent(640, 480, 640 * 4)
        .damage(&damage);
    match host.submit_frame(view, &stale) {
        Ok(_) => println!("unexpected: stale surface generation accepted"),
        Err(error) => println!("stale surface generation rejected: {error}"),
    }
    println!("surface generation {} is live now", resized.raw());

    // Two replaceable frames under an in-flight bound of two: the second coalesces.
    let wide = vec![0_u8; 800 * 4 * 600];
    let full = [DamageRect::new(0, 0, 800, 600)];
    let first = FrameDesc::new(document, resized, 3, &wide)
        .extent(800, 600, 800 * 4)
        .damage(&full);
    let lease = match host.submit_frame(view, &first)? {
        SubmitOutcome::Accepted(lease) => lease,
        SubmitOutcome::Coalesced { .. } => return Err("first frame coalesced".into()),
    };
    let patch = [DamageRect::new(10, 10, 20, 20)];
    let second = FrameDesc::new(document, resized, 4, &wide)
        .extent(800, 600, 800 * 4)
        .damage(&patch);
    let _ = host.submit_frame(view, &second)?;
    let third = second.clone().sequence(5);
    match host.submit_frame(view, &third)? {
        SubmitOutcome::Coalesced { into, damage } => {
            println!(
                "third frame coalesced into {} ({} regions)",
                into.raw(),
                damage
            );
        }
        SubmitOutcome::Accepted(_) => println!("unexpected: third frame took a slot"),
    }
    let _ = host.present_frame(view, lease.frame());
    let _ = host.release_frame(view, lease);

    let evaluated = host.evaluate(view, "window.marker")?;
    for event in host.drain_events() {
        if let ae_embed::host::EventKind::Page(ae_embed::host::PageEvent::Evaluated {
            value, ..
        }) = &event.kind
        {
            println!("page value from command {}: {value}", evaluated.raw());
        }
    }

    // Renderer loss is typed, and recovery gives the same slot a fresh realm.
    host.attach_renderer(view, 4_242)?;
    host.report_renderer_loss(view, 4_242)?;
    println!(
        "health while lost: lost_by={:?}",
        host.health(view)?.lost_pid()
    );
    let recovered = host.recover_view(view, None)?;
    println!(
        "recovered as generation {}, old handle live: {}",
        recovered.generation().raw(),
        host.is_live(view)
    );
    host.navigate(
        recovered,
        request_of("https://consumer.example/two"),
        Some(HTML),
    )?;
    println!("recovered view navigated, url {}", host.url(recovered)?);

    host.close_view(recovered)?;
    println!("after close: {:?}", host.submit_frame(recovered, &stale));
    if let Err(error) = host.destroy_view(recovered, RevokeReason::Destroyed) {
        println!("second destroy: {error}");
    }

    let counters = host.counters();
    println!(
        "counters errors={} stale={} coalesced={} emitted={} commits={} losses={}",
        counters.errors,
        counters.stale,
        counters.coalesced,
        counters.emitted,
        counters.commits,
        counters.renderer_losses
    );
    Ok(())
}
