#![forbid(unsafe_code)]

//! Large messages to and from one renderer, bounded and accounted.
//!
//! An answer longer than one frame arrives as a `BulkBegin` naming the request
//! and its exact length, then `BulkChunk`s. The kernel copies every chunk off
//! the socket before it looks at the message, so nothing the renderer does
//! later can change bytes that were already validated. The stream paces itself:
//! a renderer blocks once the socket is full and the kernel has not read.
//!
//! What one renderer can make the kernel hold is bounded: it has at most one
//! stream open, only for a request the kernel is waiting on, and the buffer
//! grows with the bytes that arrive rather than with the length it announced.
//! The buffer is given up as soon as nobody will use it: when the request is
//! cancelled, its view closes, the renderer goes, or the stream stops making
//! progress for a request's deadline. The rest of such a stream is drained.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ae_ipc::shm::{Lent, Ring};
use ae_ipc_schema::{
    ErrorCode, KernelToRenderer, MAX_BULK_BYTES, RendererToKernel, TaskId, ViewId,
    decode_renderer_message,
};

use crate::{DEFAULT_REQUEST_TIMEOUT, KernelError};

/// Bytes a stream must add within each deadline to count as still arriving.
const STREAM_PROGRESS_BYTES: usize = 1024 * 1024;

/// Bytes of commands in shared memory one renderer may leave unanswered.
pub(crate) const MAX_UNANSWERED_COMMAND_BYTES: usize = 2 * MAX_BULK_BYTES;

/// Bytes of answers one renderer may leave queued for tabs that have not read them.
pub(crate) const MAX_QUEUED_ANSWER_BYTES: usize = 2 * MAX_BULK_BYTES;

/// An answer that is still arriving.
#[derive(Debug)]
struct OpenStream {
    request: u64,
    total: usize,
    received: usize,
    /// `None` when nobody waits for the answer any more: it is counted, not kept.
    bytes: Option<Vec<u8>>,
    /// `received` past which the deadline starts again.
    mark: usize,
    due: Instant,
}

/// One command the renderer has not answered.
#[derive(Debug)]
struct Unanswered {
    view: ViewId,
    task: Option<TaskId>,
    /// Cancelled or given up on: a streamed answer is drained, not kept.
    unwanted: bool,
    shared_bytes: usize,
    /// The memory lent for it, released with this entry.
    memory: Vec<Lent>,
}

/// Bulk traffic state of one renderer.
#[derive(Debug)]
pub(crate) struct BulkLedger {
    unanswered: HashMap<u64, Unanswered>,
    /// Commands holding shared memory whose view closed before the answer.
    abandoned: HashMap<u64, Unanswered>,
    shared_bytes: usize,
    newest_request: u64,
    stream: Option<OpenStream>,
    stall_deadline: Duration,
}

impl Default for BulkLedger {
    fn default() -> Self {
        Self {
            unanswered: HashMap::new(),
            abandoned: HashMap::new(),
            shared_bytes: 0,
            newest_request: 0,
            stream: None,
            stall_deadline: DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

impl BulkLedger {
    /// Checks that `shared_bytes` more command bytes fit this renderer's budget.
    ///
    /// # Errors
    /// Returns [`KernelError::QueueFull`] when the renderer already holds too
    /// much unanswered work.
    pub(crate) fn admit(&self, shared_bytes: usize) -> Result<(), KernelError> {
        if self.shared_bytes.saturating_add(shared_bytes) > MAX_UNANSWERED_COMMAND_BYTES {
            return Err(KernelError::QueueFull);
        }
        Ok(())
    }

    /// Records a command that was sent, with the shared memory it occupies.
    /// The memory stays charged and is released when the command is answered;
    /// that of a command nothing answers is left to the renderer.
    pub(crate) fn sent(&mut self, msg: &KernelToRenderer, memory: Option<(Ring, usize)>) {
        let Some((request, view)) = msg.request_route() else {
            return;
        };
        self.newest_request = self.newest_request.max(request);
        let entry = self.unanswered.entry(request).or_insert(Unanswered {
            view,
            task: msg.task(),
            unwanted: false,
            shared_bytes: 0,
            memory: Vec::new(),
        });
        if let Some((ring, shared_bytes)) = memory {
            self.shared_bytes = self.shared_bytes.saturating_add(shared_bytes);
            entry.shared_bytes = entry.shared_bytes.saturating_add(shared_bytes);
            entry.memory.push(ring.lend());
        }
    }

    /// Stops keeping what is streamed back for `task`.
    pub(crate) fn cancel(&mut self, task: TaskId) {
        for (request, entry) in &mut self.unanswered {
            if entry.task == Some(task) {
                entry.unwanted = true;
                if let Some(stream) = self.stream.as_mut()
                    && stream.request == *request
                {
                    stream.bytes = None;
                }
            }
        }
    }

    /// Gives up on a stream that has made no progress for its deadline. Called
    /// when there is nothing to read from the renderer.
    pub(crate) fn expire(&mut self, now: Instant) {
        if let Some(stream) = self.stream.as_mut()
            && stream.bytes.is_some()
            && now >= stream.due
        {
            stream.bytes = None;
            if let Some(entry) = self.unanswered.get_mut(&stream.request) {
                entry.unwanted = true;
            }
        }
    }

    /// Releases everything kept for a renderer that is gone.
    pub(crate) fn release(&mut self) {
        self.stream = None;
        self.unanswered.clear();
        self.abandoned.clear();
        self.shared_bytes = 0;
    }

    /// Bytes of the answer being assembled.
    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.stream
            .as_ref()
            .and_then(|stream| stream.bytes.as_ref())
            .map_or(0, Vec::capacity)
    }

    /// Bytes of the answer that have arrived so far.
    #[cfg(test)]
    pub(crate) fn received_bytes(&self) -> usize {
        self.stream.as_ref().map_or(0, |stream| stream.received)
    }

    #[cfg(test)]
    pub(crate) fn set_stall_deadline(&mut self, deadline: Duration) {
        self.stall_deadline = deadline;
        if let Some(stream) = self.stream.as_mut() {
            stream.due = Instant::now() + deadline;
        }
    }

    /// Stops waiting for the answers of a closed view.
    pub(crate) fn forget_view(&mut self, view: ViewId) {
        let closed: Vec<u64> = self
            .unanswered
            .iter()
            .filter(|(_, entry)| entry.view == view)
            .map(|(request, _)| *request)
            .collect();
        for request in closed {
            if let Some(open) = self.stream.as_mut()
                && open.request == request
            {
                open.bytes = None;
            }
            if let Some(entry) = self.unanswered.remove(&request)
                && entry.shared_bytes > 0
            {
                self.abandoned.insert(request, entry);
            }
        }
    }

    /// Takes one message of `wire_bytes` off the wire, returning it once it is
    /// whole, with the length of its encoding.
    ///
    /// # Errors
    /// Returns [`KernelError::ProtocolViolation`] when the renderer breaks the
    /// stream rules, or a wire error when the streamed answer does not decode.
    pub(crate) fn receive(
        &mut self,
        msg: RendererToKernel,
        wire_bytes: usize,
    ) -> Result<Option<(RendererToKernel, usize)>, KernelError> {
        match msg {
            RendererToKernel::BulkBegin { request, bytes } => {
                self.begin(request, bytes)?;
                Ok(None)
            }
            RendererToKernel::BulkChunk { request, bytes } => self.chunk(request, &bytes),
            other => {
                if let Some(request) = other.answered_request() {
                    self.settle(request);
                }
                Ok(Some((other, wire_bytes)))
            }
        }
    }

    fn begin(&mut self, request: u64, bytes: u32) -> Result<(), KernelError> {
        if self.stream.is_some() {
            return Err(KernelError::ProtocolViolation(
                "a second bulk answer opened inside another",
            ));
        }
        if request > self.newest_request {
            return Err(KernelError::ProtocolViolation(
                "a bulk answer names a request that was never sent",
            ));
        }
        let total = usize::try_from(bytes)
            .map_err(|_| KernelError::ProtocolViolation("bulk answer length overflow"))?;
        let awaited = self
            .unanswered
            .get(&request)
            .is_some_and(|entry| !entry.unwanted);
        self.stream = Some(OpenStream {
            request,
            total,
            received: 0,
            bytes: awaited.then(Vec::new),
            mark: STREAM_PROGRESS_BYTES,
            due: Instant::now() + self.stall_deadline,
        });
        Ok(())
    }

    fn chunk(
        &mut self,
        request: u64,
        bytes: &[u8],
    ) -> Result<Option<(RendererToKernel, usize)>, KernelError> {
        let Some(stream) = self.stream.as_mut() else {
            return Err(KernelError::ProtocolViolation(
                "bulk chunk without an open answer",
            ));
        };
        if stream.request != request {
            return Err(KernelError::ProtocolViolation(
                "bulk chunk names another answer",
            ));
        }
        stream.received = stream.received.saturating_add(bytes.len());
        if stream.received > stream.total {
            return Err(KernelError::ProtocolViolation(
                "bulk answer is longer than announced",
            ));
        }
        if stream.received >= stream.mark {
            stream.mark = stream.received.saturating_add(STREAM_PROGRESS_BYTES);
            stream.due = Instant::now() + self.stall_deadline;
        }
        if let Some(buffer) = stream.bytes.as_mut() {
            buffer.extend_from_slice(bytes);
        }
        if stream.received < stream.total {
            return Ok(None);
        }
        let whole = self.stream.take().and_then(|stream| stream.bytes);
        let waiting = self.unanswered.get(&request).map(|entry| entry.task);
        self.settle(request);
        let Some(whole) = whole else {
            return Ok(waiting.map(|task| (dropped_answer(request, task), 0)));
        };
        let message = decode_renderer_message(&whole).map_err(ae_ipc::IpcError::from)?;
        if message.answered_request() != Some(request) {
            return Err(KernelError::ProtocolViolation(
                "bulk answer holds a different message than announced",
            ));
        }
        Ok(Some((message, whole.len())))
    }

    fn settle(&mut self, request: u64) {
        let entry = self
            .unanswered
            .remove(&request)
            .or_else(|| self.abandoned.remove(&request));
        let released = entry.map_or(0, |entry| entry.shared_bytes);
        self.shared_bytes = self.shared_bytes.saturating_sub(released);
    }
}

/// Drives the bulk ledger with arbitrary message sequences for libFuzzer.
///
/// Every answer is either a decoded renderer message or a synthetic streamed
/// answer built from the input. Protocol violations release the ledger, as a
/// terminated renderer would, and accounting invariants are checked after
/// each step.
///
/// # Panics
/// Panics when the ledger's accounting invariants do not hold.
#[cfg(feature = "fuzzing")]
#[allow(clippy::too_many_lines)]
pub fn fuzz_bulk_ledger(data: &[u8]) {
    let Some(view) = ViewId::new(1) else {
        return;
    };
    let nav = ae_ipc_schema::NavId::new(1);
    let Some(task) = TaskId::new(1) else {
        return;
    };
    let mut ledger = BulkLedger::default();
    let mut requests: std::collections::VecDeque<u64> = (1..=4).collect();
    for request in 1..=4u64 {
        let msg = KernelToRenderer::Eval {
            view,
            nav,
            task,
            request,
            expr: String::new(),
        };
        ledger.sent(&msg, None);
    }
    let mut cursor = 0usize;
    let next = |cursor: &mut usize| -> u8 {
        let byte = data.get(*cursor).copied().unwrap_or(0);
        *cursor = cursor.saturating_add(1);
        byte
    };
    let steps = 1 + usize::from(next(&mut cursor) % 64);
    let mut active_request: Option<u64> = None;
    let mut serial = 5u64;
    for _ in 0..steps {
        let op = next(&mut cursor) % 10;
        match op {
            0 | 1 => {
                let request = serial;
                serial = serial.saturating_add(1);
                let msg = KernelToRenderer::Eval {
                    view,
                    nav,
                    task,
                    request,
                    expr: String::new(),
                };
                let _ = ledger.admit(usize::from(next(&mut cursor)));
                ledger.sent(&msg, None);
                requests.push_back(request);
            }
            2 => {
                let request = requests.pop_front().unwrap_or(1);
                let reply = RendererToKernel::EvalDone {
                    view,
                    nav,
                    task,
                    request,
                    dom_mutations: 0,
                    painted: false,
                    value: String::new(),
                };
                let wire =
                    ae_ipc_schema::encode_renderer_message(&reply).map_or(0, |bytes| bytes.len());
                if ledger.receive(reply, wire).is_err() {
                    ledger.release();
                }
            }
            3 => {
                let request = requests.front().copied().unwrap_or(1);
                let bytes = u32::from_le_bytes([
                    next(&mut cursor),
                    next(&mut cursor),
                    next(&mut cursor),
                    next(&mut cursor),
                ]);
                active_request = Some(request);
                if ledger
                    .receive(RendererToKernel::BulkBegin { request, bytes }, 0)
                    .is_err()
                {
                    ledger.release();
                    active_request = None;
                }
            }
            4 | 5 => {
                let request = active_request.unwrap_or_else(|| u64::from(next(&mut cursor)) + 1);
                let take = 1 + usize::from(next(&mut cursor) % 64);
                let mut bytes = Vec::with_capacity(take);
                for _ in 0..take {
                    bytes.push(next(&mut cursor));
                }
                let wire = bytes.len();
                match ledger.receive(RendererToKernel::BulkChunk { request, bytes }, wire) {
                    Ok(Some(_)) => active_request = None,
                    Ok(None) => {}
                    Err(_) => {
                        ledger.release();
                        active_request = None;
                    }
                }
            }
            6 => {
                let raw = u64::from(next(&mut cursor) % 4) + 1;
                if let Some(task) = TaskId::new(raw) {
                    ledger.cancel(task);
                }
            }
            7 => {
                let raw = u64::from(next(&mut cursor) % 4) + 1;
                if let Some(view) = ViewId::new(raw) {
                    ledger.forget_view(view);
                }
            }
            8 => {
                ledger.expire(Instant::now() + Duration::from_secs(1));
                if next(&mut cursor) % 2 == 0 {
                    ledger.release();
                }
            }
            _ => {
                if let Some(request) = requests.pop_front() {
                    let start = cursor.min(data.len());
                    let value: String = String::from_utf8_lossy(&data[start..])
                        .chars()
                        .take(64)
                        .collect();
                    let reply = RendererToKernel::EvalDone {
                        view,
                        nav,
                        task,
                        request,
                        dom_mutations: 0,
                        painted: false,
                        value,
                    };
                    if let Ok(encoded) = ae_ipc_schema::encode_renderer_message(&reply) {
                        let total = u32::try_from(encoded.len()).unwrap_or(u32::MAX);
                        let opened = ledger.receive(
                            RendererToKernel::BulkBegin {
                                request,
                                bytes: total,
                            },
                            0,
                        );
                        if opened.is_err() {
                            ledger.release();
                        } else {
                            let split = 1 + usize::from(next(&mut cursor) % 32);
                            for chunk in encoded.chunks(split) {
                                let len = chunk.len();
                                if ledger
                                    .receive(
                                        RendererToKernel::BulkChunk {
                                            request,
                                            bytes: chunk.to_vec(),
                                        },
                                        len,
                                    )
                                    .is_err()
                                {
                                    ledger.release();
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        let accounted = ledger
            .unanswered
            .values()
            .chain(ledger.abandoned.values())
            .map(|entry| entry.shared_bytes)
            .sum::<usize>();
        assert_eq!(accounted, ledger.shared_bytes);
        if let Some(stream) = &ledger.stream {
            assert!(stream.received <= stream.total);
            if let Some(bytes) = &stream.bytes {
                assert_eq!(bytes.len(), stream.received);
            }
        }
    }
    ledger.release();
}

/// Tells whoever waits that the answer to `request` was drained.
fn dropped_answer(request: u64, task: Option<TaskId>) -> RendererToKernel {
    match task {
        Some(task) => RendererToKernel::Cancelled { task, request },
        None => RendererToKernel::Error {
            code: ErrorCode::Cancelled,
            request,
            detail: "the answer was no longer wanted".to_owned(),
        },
    }
}

/// What a message of `wire_bytes` is charged while it waits to be read: the
/// slot it takes, and its encoded length or the memory it decodes into,
/// whichever is greater. Every kind of message is charged this way.
pub(crate) fn queued_charge(msg: &RendererToKernel, wire_bytes: usize) -> usize {
    size_of::<RendererToKernel>().saturating_add(decoded_bytes(msg).max(wire_bytes))
}

/// Approximate heap bytes behind the lists and texts of an answer, which can be
/// several times their encoding.
fn decoded_bytes(msg: &RendererToKernel) -> usize {
    use ae_ipc_schema::{ActivationResult, DomResult};
    match msg {
        RendererToKernel::EvalDone { value, .. } => value.len(),
        RendererToKernel::VisibleTextDone { text, .. } => text.len(),
        RendererToKernel::FrameChunk { bytes, .. } => bytes.len(),
        RendererToKernel::HitTestDone { href, .. } => href.len(),
        RendererToKernel::AccessibilityDone { nodes, .. } => nodes
            .iter()
            .map(|node| size_of_val(node) + node.name.len() + node.description.len())
            .sum(),
        RendererToKernel::FocusablesDone { stops, .. } => stops
            .iter()
            .map(|stop| size_of_val(stop) + stop.label.len())
            .sum(),
        RendererToKernel::DomDone { result, .. } => match result {
            DomResult::Text { text } => text.len(),
            DomResult::Selection(report) => report.selected_text.len() + report.copied_text.len(),
            DomResult::Find(matches) => size_of_val(matches.as_slice()),
            DomResult::Activation(ActivationResult::Form { action, body, .. }) => {
                action.len() + body.as_ref().map_or(0, Vec::len)
            }
            _ => 0,
        },
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_ipc_schema::{MAX_CHUNK_BYTES, NavId, TaskId, encode_renderer_message};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// An object charged as `bytes`, whatever its real size.
    fn lent(bytes: usize) -> Result<Option<(Ring, usize)>, ae_ipc::IpcError> {
        Ok(Some((Ring::create_readonly("bulk-test", &[0])?, bytes)))
    }

    fn eval(request: u64, view: u64) -> Result<KernelToRenderer, KernelError> {
        Ok(KernelToRenderer::Eval {
            view: ViewId::new(view).ok_or(KernelError::MissingView)?,
            nav: NavId::new(1),
            task: TaskId::FIRST,
            request,
            expr: String::new(),
        })
    }

    fn answer(request: u64, value: String) -> Result<RendererToKernel, KernelError> {
        Ok(RendererToKernel::EvalDone {
            view: ViewId::new(1).ok_or(KernelError::MissingView)?,
            nav: NavId::new(1),
            task: TaskId::FIRST,
            request,
            dom_mutations: 0,
            painted: false,
            value,
        })
    }

    /// Streams `payload` as the answer to `request`, returning the last result.
    fn stream(
        ledger: &mut BulkLedger,
        request: u64,
        payload: &[u8],
    ) -> Result<Option<RendererToKernel>, KernelError> {
        let bytes = u32::try_from(payload.len()).map_err(|_| KernelError::QueueFull)?;
        ledger.receive(RendererToKernel::BulkBegin { request, bytes }, 0)?;
        let mut last = None;
        for chunk in payload.chunks(MAX_CHUNK_BYTES) {
            let bytes = chunk.to_vec();
            last = ledger.receive(RendererToKernel::BulkChunk { request, bytes }, 0)?;
        }
        Ok(last.map(|(message, _)| message))
    }

    #[test]
    fn a_streamed_answer_is_whole_and_settles_its_request() -> TestResult {
        let mut ledger = BulkLedger::default();
        ledger.sent(&eval(7, 1)?, lent(1000)?);
        let message = answer(7, "z".repeat(1 << 20))?;
        let payload = encode_renderer_message(&message)?;
        assert_eq!(stream(&mut ledger, 7, &payload)?, Some(message));
        assert_eq!(ledger.shared_bytes, 0);
        assert!(ledger.unanswered.is_empty());
        Ok(())
    }

    #[test]
    fn stream_rules_are_enforced() -> TestResult {
        let begin = |request| RendererToKernel::BulkBegin { request, bytes: 8 };
        let chunk = |request, len| RendererToKernel::BulkChunk {
            request,
            bytes: vec![0; len],
        };
        let broken: [&[RendererToKernel]; 6] = [
            // Never sent, no stream, nested, another request, too long, not a message.
            &[begin(9)],
            &[chunk(7, 1)],
            &[begin(7), begin(7)],
            &[begin(7), chunk(6, 1)],
            &[begin(7), chunk(7, 9)],
            &[begin(7), chunk(7, 8)],
        ];
        for messages in broken {
            let mut ledger = BulkLedger::default();
            ledger.sent(&eval(6, 1)?, None);
            ledger.sent(&eval(7, 1)?, None);
            let refused = messages
                .iter()
                .any(|message| ledger.receive(message.clone(), 0).is_err());
            assert!(refused, "accepted {messages:?}");
        }
        Ok(())
    }

    #[test]
    fn a_stream_cannot_smuggle_the_answer_to_another_request() -> TestResult {
        let mut ledger = BulkLedger::default();
        ledger.sent(&eval(6, 1)?, None);
        ledger.sent(&eval(7, 1)?, None);
        let payload = encode_renderer_message(&answer(6, "x".repeat(200_000))?)?;
        assert!(stream(&mut ledger, 7, &payload).is_err());
        Ok(())
    }

    #[test]
    fn an_answer_for_a_closed_view_is_drained_without_being_kept() -> TestResult {
        let mut ledger = BulkLedger::default();
        ledger.sent(&eval(7, 1)?, lent(500)?);
        ledger.sent(&eval(8, 2)?, None);
        let payload = encode_renderer_message(&answer(7, "x".repeat(200_000))?)?;
        let bytes = u32::try_from(payload.len())?;
        ledger.receive(RendererToKernel::BulkBegin { request: 7, bytes }, 0)?;
        ledger.forget_view(ViewId::new(1).ok_or("view")?);
        for chunk in payload.chunks(MAX_CHUNK_BYTES) {
            let bytes = chunk.to_vec();
            let next = RendererToKernel::BulkChunk { request: 7, bytes };
            assert_eq!(ledger.receive(next, 0)?, None);
            assert!(
                ledger
                    .stream
                    .as_ref()
                    .is_none_or(|open| open.bytes.is_none())
            );
        }
        // Its shared memory stayed charged until the renderer was done with it.
        assert_eq!(ledger.shared_bytes, 0);
        let other = answer(8, "y".repeat(200_000))?;
        let payload = encode_renderer_message(&other)?;
        assert_eq!(stream(&mut ledger, 8, &payload)?, Some(other));
        Ok(())
    }

    #[test]
    fn unanswered_command_bytes_are_bounded_per_renderer() -> TestResult {
        let mut ledger = BulkLedger::default();
        ledger.admit(MAX_BULK_BYTES)?;
        ledger.sent(&eval(1, 1)?, lent(MAX_BULK_BYTES)?);
        ledger.sent(&eval(2, 1)?, lent(MAX_BULK_BYTES)?);
        assert!(matches!(ledger.admit(1), Err(KernelError::QueueFull)));
        ledger.forget_view(ViewId::new(1).ok_or("view")?);
        assert!(ledger.admit(1).is_err(), "closing a view frees nothing yet");
        ledger.receive(answer(1, String::new())?, 0)?;
        ledger.admit(1)?;
        Ok(())
    }
}
