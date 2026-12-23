//! A renderer that answers as it pleases, against the kernel's accounting.

use std::collections::HashMap;
use std::thread;
use std::time::Duration;

use ae_base::ProcessId;
use ae_ipc::{RendererChannel, channel_pair};
use ae_ipc_schema::{
    DomResult, KernelToRenderer, NavId, PendingNavigation, RendererToKernel, TaskId, ViewId,
};

use crate::browser::SharedRenderer;
use crate::{KernelError, PROTOCOL_MAX_VERSION, RendererEndpoint, RendererHandle, bulk};

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A kernel handle whose peer is the test itself.
pub(crate) fn scripted(
    endpoint: RendererEndpoint,
) -> Result<(RendererHandle, RendererChannel), KernelError> {
    let (kernel, renderer) = channel_pair()?;
    let handle = RendererHandle {
        process_id: ProcessId::new(1),
        assigned_site: None,
        endpoint,
        channel: kernel,
        accepted_version: PROTOCOL_MAX_VERSION,
        pending_reply: false,
        rings: HashMap::new(),
        bulk: bulk::BulkLedger::default(),
    };
    Ok((handle, renderer))
}

pub(crate) fn view(raw: u64) -> Result<ViewId, KernelError> {
    ViewId::new(raw).ok_or(KernelError::MissingView)
}

pub(crate) fn eval(view_id: u64, request: u64) -> Result<KernelToRenderer, KernelError> {
    Ok(KernelToRenderer::Eval {
        view: view(view_id)?,
        nav: NavId::new(1),
        task: TaskId::new(request).ok_or(KernelError::MissingView)?,
        request,
        expr: String::new(),
    })
}

/// An answer whose length is all in a field of a `DomDone`.
fn navigation(view_id: u64, length: usize) -> Result<RendererToKernel, KernelError> {
    Ok(RendererToKernel::DomDone {
        view: view(view_id)?,
        nav: NavId::new(1),
        request: 900,
        result: DomResult::Navigation {
            pending: Some(PendingNavigation {
                url: "x".repeat(length),
                replace: false,
                reload: false,
            }),
        },
    })
}

const URL_BYTES: usize = 100_000;

/// Sends `count` of `message`, then a `Pong`, and reads as view 1 until it.
fn flood(
    shared: &mut SharedRenderer,
    renderer: RendererChannel,
    message: RendererToKernel,
    count: usize,
) -> Result<RendererChannel, Box<dyn std::error::Error>> {
    let mut renderer = renderer;
    let sender = thread::spawn(move || {
        for _ in 0..count {
            if renderer.send(&message).is_err() {
                return renderer;
            }
        }
        let _ = renderer.send(&RendererToKernel::Pong { nonce: 1 });
        renderer
    });
    let got = shared.take_within_for_view(view(1)?, Duration::from_secs(10));
    let renderer = sender.join().map_err(|_| "sender")?;
    let got = got?;
    assert!(
        matches!(got, Some(RendererToKernel::Pong { .. })),
        "{:.60}",
        format!("{got:?}")
    );
    Ok(renderer)
}

#[test]
fn a_queued_answer_is_charged_with_its_length_whatever_its_kind() -> TestResult {
    let (handle, renderer) = scripted(RendererEndpoint::SocketWorker(None))?;
    let mut shared = SharedRenderer::new(handle);
    shared.send(&eval(1, 1)?)?;
    shared.send(&eval(2, 2)?)?;
    let _renderer = flood(&mut shared, renderer, navigation(2, URL_BYTES)?, 20)?;
    assert!(
        shared.queued_bytes() >= 20 * URL_BYTES,
        "{} bytes charged",
        shared.queued_bytes()
    );
    while shared.try_take_for_view(view(2)?)?.is_some() {}
    assert_eq!(shared.queued_bytes(), 0);
    Ok(())
}

#[test]
fn a_message_for_a_view_that_does_not_exist_is_not_queued() -> TestResult {
    let (handle, renderer) = scripted(RendererEndpoint::SocketWorker(None))?;
    let mut shared = SharedRenderer::new(handle);
    shared.send(&eval(1, 1)?)?;
    shared.send(&eval(2, 2)?)?;
    shared.destroy_view(view(2)?)?;
    let renderer = flood(&mut shared, renderer, navigation(2, URL_BYTES)?, 5)?;
    flood(&mut shared, renderer, navigation(999, URL_BYTES)?, 5)?;
    assert_eq!((shared.queued_bytes(), shared.queued_messages()), (0, 0));
    Ok(())
}
