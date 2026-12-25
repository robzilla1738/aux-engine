//! A renderer that answers as it pleases, against the kernel's accounting.

use std::collections::{HashMap, VecDeque};
use std::thread;
use std::time::{Duration, Instant};

use ae_base::ProcessId;
use ae_ipc::{RendererChannel, channel_pair};
use ae_ipc_schema::{
    DomResult, KernelToRenderer, MAX_CHUNK_BYTES, NavId, PendingNavigation, RendererToKernel,
    TaskId, ViewId, encode_renderer_message,
};

use crate::browser::SharedRenderer;
use crate::idb_broker::DatabaseBroker;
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
        early: VecDeque::new(),
        documents: None,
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
                history_delta: 0,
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
fn a_queued_answer_past_the_renderer_budget_ends_it() -> TestResult {
    let message = navigation(2, URL_BYTES)?;
    let wire = encode_renderer_message(&message)?.len();
    let charge = bulk::queued_charge(&message, wire);
    let (handle, renderer) = scripted(RendererEndpoint::SocketWorker(None))?;
    let mut shared = SharedRenderer::new(handle);
    shared.set_queued_budget(charge + 1);
    shared.send(&eval(1, 1)?)?;
    shared.send(&eval(2, 2)?)?;
    let renderer = flood(&mut shared, renderer, message, 1)?;
    assert_eq!(shared.queued_bytes(), charge);
    assert!(
        shared.queued_bytes() >= wire,
        "charged less than its encoding"
    );
    assert_eq!(shared.queued_messages(), 1);
    let second = navigation(2, URL_BYTES)?;
    let sender = thread::spawn(move || {
        let mut renderer = renderer;
        let _ = renderer.send(&second);
        renderer
    });
    let refused = shared.take_within_for_view(view(1)?, Duration::from_secs(10));
    assert!(
        matches!(refused, Err(KernelError::ProtocolViolation(_))),
        "{refused:?}"
    );
    assert_eq!((shared.queued_bytes(), shared.queued_messages()), (0, 0));
    drop(shared);
    let _renderer = sender.join().map_err(|_| "sender")?;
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

const ANSWER_BYTES: usize = 3 << 20;

/// Opens the answer to `request` and sends all of it but the last chunk.
fn stall(
    handle: &mut RendererHandle,
    mut renderer: RendererChannel,
    request: u64,
) -> Result<(RendererChannel, Vec<u8>), Box<dyn std::error::Error>> {
    let answer = encode_renderer_message(&RendererToKernel::EvalDone {
        view: view(1)?,
        nav: NavId::new(1),
        task: TaskId::new(request).ok_or("task")?,
        request,
        dom_mutations: 0,
        painted: false,
        value: "v".repeat(ANSWER_BYTES),
    })?;
    let body = answer.clone();
    let sender = thread::spawn(move || -> Result<RendererChannel, ae_ipc::IpcError> {
        let bytes = u32::try_from(body.len()).unwrap_or(u32::MAX);
        renderer.send(&RendererToKernel::BulkBegin { request, bytes })?;
        let last = (body.len() - 1) / MAX_CHUNK_BYTES;
        for chunk in body.chunks(MAX_CHUNK_BYTES).take(last) {
            let bytes = chunk.to_vec();
            renderer.send(&RendererToKernel::BulkChunk { request, bytes })?;
        }
        Ok(renderer)
    });
    let arrived = answer.len().div_ceil(MAX_CHUNK_BYTES).saturating_sub(1) * MAX_CHUNK_BYTES;
    let arriving = Instant::now();
    while handle.bulk.received_bytes() < arrived && arriving.elapsed().as_secs() < 10 {
        assert!(handle.try_take()?.is_none(), "the answer is not whole yet");
    }
    assert!(
        handle.bulk.received_bytes() >= arrived,
        "only {} of {arrived} bytes arrived",
        handle.bulk.received_bytes()
    );
    let renderer = sender.join().map_err(|_| "sender")??;
    assert!(handle.bulk.held_bytes() >= ANSWER_BYTES);
    Ok((renderer, answer))
}

/// Sends the chunk that [`stall`] held back and reads what comes of it.
fn finish(
    handle: &mut RendererHandle,
    renderer: &mut RendererChannel,
    request: u64,
    answer: &[u8],
) -> Result<Option<RendererToKernel>, Box<dyn std::error::Error>> {
    let last = answer.chunks(MAX_CHUNK_BYTES).next_back().ok_or("chunk")?;
    let bytes = last.to_vec();
    renderer.send(&RendererToKernel::BulkChunk { request, bytes })?;
    renderer.send(&RendererToKernel::Pong { nonce: 1 })?;
    Ok(handle.try_take()?)
}

fn stalled() -> Result<(RendererHandle, RendererChannel, Vec<u8>), Box<dyn std::error::Error>> {
    let (mut handle, renderer) = scripted(RendererEndpoint::SocketWorker(None))?;
    handle.send(&eval(1, 7)?)?;
    let (renderer, answer) = stall(&mut handle, renderer, 7)?;
    Ok((handle, renderer, answer))
}

#[test]
fn a_stalled_stream_is_freed_on_its_deadline() -> TestResult {
    let (mut handle, mut renderer, answer) = stalled()?;
    handle.bulk.set_stall_deadline(Duration::from_millis(100));
    thread::sleep(Duration::from_millis(150));
    assert!(handle.try_take()?.is_none());
    assert_eq!(handle.bulk.held_bytes(), 0);
    // The rest is drained, and whoever waits is told there is no answer.
    let told = finish(&mut handle, &mut renderer, 7, &answer)?;
    assert!(
        matches!(told, Some(RendererToKernel::Cancelled { request: 7, .. })),
        "{told:?}"
    );
    Ok(())
}

#[test]
fn a_cancelled_stream_is_freed_at_once() -> TestResult {
    let (mut handle, mut renderer, answer) = stalled()?;
    handle.cancel(TaskId::new(7).ok_or("task")?)?;
    assert_eq!(handle.bulk.held_bytes(), 0);
    let told = finish(&mut handle, &mut renderer, 7, &answer)?;
    assert!(
        matches!(told, Some(RendererToKernel::Cancelled { request: 7, .. })),
        "{told:?}"
    );
    Ok(())
}

#[test]
fn the_stream_of_a_destroyed_view_is_freed_at_once() -> TestResult {
    let (mut handle, mut renderer, answer) = stalled()?;
    handle.destroy_view(view(1)?)?;
    assert_eq!(handle.bulk.held_bytes(), 0);
    let told = finish(&mut handle, &mut renderer, 7, &answer)?;
    assert!(
        matches!(told, Some(RendererToKernel::Pong { .. })),
        "{told:?}"
    );
    Ok(())
}

#[test]
fn the_stream_of_a_renderer_that_left_is_freed() -> TestResult {
    let (mut handle, renderer, _) = stalled()?;
    drop(renderer);
    assert!(handle.try_take().is_err());
    assert_eq!(handle.bulk.held_bytes(), 0);
    Ok(())
}

#[test]
fn a_renderer_that_breaks_the_stream_rules_is_terminated() -> TestResult {
    let child = std::process::Command::new("sleep").arg("60").spawn()?;
    let (mut handle, mut renderer) = scripted(RendererEndpoint::Child(child))?;
    handle.send(&eval(1, 7)?)?;
    renderer.send(&RendererToKernel::BulkChunk {
        request: 7,
        bytes: vec![0],
    })?;
    assert!(handle.try_take().is_err());
    assert!(
        handle.try_exit_status()?.is_some(),
        "the renderer still runs"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn memory_a_renderer_was_lent_is_released_when_it_answers() -> TestResult {
    let (mut handle, mut renderer) = scripted(RendererEndpoint::SocketWorker(None))?;
    let html = "h".repeat(4 << 20);
    let task = TaskId::new(8).ok_or("task")?;
    handle.send(&KernelToRenderer::Eval {
        view: view(1)?,
        nav: NavId::new(1),
        task: TaskId::new(7).ok_or("task")?,
        request: 7,
        expr: html.clone(),
    })?;
    let sender = thread::spawn(move || -> Result<Vec<std::fs::File>, ae_ipc::IpcError> {
        let mut kept = Vec::new();
        for _ in 0..2 {
            let (_, fd) = renderer.recv_raw_with_fd()?;
            kept.extend(fd.map(std::fs::File::from));
        }
        for request in [7, 8] {
            renderer.send(&RendererToKernel::Error {
                code: ae_ipc_schema::ErrorCode::UnknownView,
                request,
                detail: String::new(),
            })?;
        }
        Ok(kept)
    });
    let (nav, one) = (NavId::new(1), view(1)?);
    handle.send_load_document(one, nav, task, 8, "about:blank", &html, 0, 0, 1)?;
    let kept = sender.join().map_err(|_| "renderer")??;
    assert_eq!(kept.len(), 2);
    for object in &kept {
        assert!(object.metadata()?.len() > 0, "released before the answer");
    }
    for _ in 0..2 {
        assert!(handle.take_within(Duration::from_secs(5))?.is_some());
    }
    for object in &kept {
        assert_eq!(object.metadata()?.len(), 0, "still held by the renderer");
    }
    Ok(())
}

#[test]
fn closing_and_destroying_a_view_unbind_its_database_key() -> TestResult {
    let broker = DatabaseBroker::in_memory();
    let (documents, socket) = broker.connect(ae_base::StoragePartitionId::new(1))?;
    drop(socket);
    let (mut handle, _renderer) = scripted(RendererEndpoint::SocketWorker(None))?;
    handle.documents = Some(documents.clone());
    handle.bind_document(view(1)?, "https://app.example/one", "https://app.example/");
    handle.bind_document(view(2)?, "https://app.example/two", "https://app.example/");
    let mut bound = documents.bound_views();
    bound.sort_unstable();
    assert_eq!(bound, [1, 2]);
    handle.destroy_view(view(1)?)?;
    assert_eq!(documents.bound_views(), [2]);
    handle.close_view(view(2)?)?;
    assert_eq!(documents.bound_views(), Vec::<u64>::new());
    Ok(())
}
