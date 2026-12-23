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

use std::collections::HashMap;

use ae_ipc_schema::{
    KernelToRenderer, MAX_BULK_BYTES, RendererToKernel, ViewId, decode_renderer_message,
};

use crate::KernelError;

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
}

/// One command the renderer has not answered.
#[derive(Debug)]
struct Unanswered {
    view: ViewId,
    shared_bytes: usize,
}

/// Bulk traffic state of one renderer.
#[derive(Debug, Default)]
pub(crate) struct BulkLedger {
    unanswered: HashMap<u64, Unanswered>,
    /// Shared bytes held by commands whose view closed before the answer.
    abandoned: HashMap<u64, usize>,
    shared_bytes: usize,
    newest_request: u64,
    stream: Option<OpenStream>,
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
    pub(crate) fn sent(&mut self, msg: &KernelToRenderer, shared_bytes: usize) {
        let Some((request, view)) = msg.request_route() else {
            return;
        };
        self.newest_request = self.newest_request.max(request);
        self.shared_bytes = self.shared_bytes.saturating_add(shared_bytes);
        self.unanswered
            .insert(request, Unanswered { view, shared_bytes });
    }

    /// Stops waiting for the answers of a closed view.
    pub(crate) fn forget_view(&mut self, view: ViewId) {
        let abandoned = &mut self.abandoned;
        self.unanswered.retain(|request, entry| {
            if entry.view != view {
                return true;
            }
            if entry.shared_bytes > 0 {
                abandoned.insert(*request, entry.shared_bytes);
            }
            false
        });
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
        let awaited = self.unanswered.contains_key(&request);
        self.stream = Some(OpenStream {
            request,
            total,
            received: 0,
            bytes: awaited.then(Vec::new),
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
        // The view may have closed since the stream opened.
        if !self.unanswered.contains_key(&request) {
            stream.bytes = None;
        }
        if let Some(buffer) = stream.bytes.as_mut() {
            buffer.extend_from_slice(bytes);
        }
        if stream.received < stream.total {
            return Ok(None);
        }
        let whole = self.stream.take().and_then(|stream| stream.bytes);
        self.settle(request);
        let Some(whole) = whole else {
            return Ok(None);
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
        let released = match self.unanswered.remove(&request) {
            Some(entry) => entry.shared_bytes,
            None => self.abandoned.remove(&request).unwrap_or(0),
        };
        self.shared_bytes = self.shared_bytes.saturating_sub(released);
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
        ledger.sent(&eval(7, 1)?, 1000);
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
            ledger.sent(&eval(6, 1)?, 0);
            ledger.sent(&eval(7, 1)?, 0);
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
        ledger.sent(&eval(6, 1)?, 0);
        ledger.sent(&eval(7, 1)?, 0);
        let payload = encode_renderer_message(&answer(6, "x".repeat(200_000))?)?;
        assert!(stream(&mut ledger, 7, &payload).is_err());
        Ok(())
    }

    #[test]
    fn an_answer_for_a_closed_view_is_drained_without_being_kept() -> TestResult {
        let mut ledger = BulkLedger::default();
        ledger.sent(&eval(7, 1)?, 500);
        ledger.sent(&eval(8, 2)?, 0);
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
        ledger.sent(&eval(1, 1)?, MAX_BULK_BYTES);
        ledger.sent(&eval(2, 1)?, MAX_BULK_BYTES);
        assert!(matches!(ledger.admit(1), Err(KernelError::QueueFull)));
        ledger.forget_view(ViewId::new(1).ok_or("view")?);
        assert!(ledger.admit(1).is_err(), "closing a view frees nothing yet");
        ledger.receive(answer(1, String::new())?, 0)?;
        ledger.admit(1)?;
        Ok(())
    }
}
