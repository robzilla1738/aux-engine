# Non-blocking kernel IPC — API note (written before implementation)

Status: designed, then implemented below this note in the same lane. Host code
(`ae-shell`, `ae-appkit`, Rune) is not edited by this lane.

## Why

Every current `IsolatedSession` entry point is a synchronous round trip: the
caller enters `load_in_frame` / `eval_in_frame` / `hit_test_in_frame` /
`focusables_in_frame` / `visible_text_in_frame` / `pointer_in_frame` /
`key_in_frame` / `ime_in_frame` and blocks inside `recv_within(deadline)` until
the child answers. An AppKit event loop cannot do that per event without
stalling chrome. The engine therefore exposes a submit/poll pair; the presenters
stay free to drain frames on their own cadence.

## Shape

Submission writes the command and returns an opaque id. Nothing is waited for.
The outcome is collected later, on the host's thread, from the same session.

```rust
// ae_kernel::IsolatedSession — one pending table per session, keyed by request.

pub struct RequestId(u64);          // opaque, never reused

pub fn max_pending(&self) -> usize;          // bound, 32 per session
pub fn pending_on(&self, frame: FrameId) -> usize;

pub fn submit_load(&mut self, frame: FrameId, url: &str, html: &str,
                   trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_eval(&mut self, frame: FrameId, expr: &str,
                   trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_hit_test(&mut self, frame: FrameId, x: f32, y: f32,
                       trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_focusables(&mut self, frame: FrameId,
                         trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_visible_text(&mut self, frame: FrameId,
                           trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_pointer(&mut self, frame: FrameId, pointer: PointerKind,
                      x: f32, y: f32, dx: f32, dy: f32, button: u8,
                      click_count: u8, modifiers: u8,
                      trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_key(&mut self, frame: FrameId, key: KeyKind, name: &str, code: &str,
                  text: &str, modifiers: u8, repeat: bool,
                  trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_ime(&mut self, frame: FrameId, ime: ImeKind, text: &str,
                  trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;
pub fn submit_scroll(&mut self, frame: FrameId, x: i32, y: i32,
                     trace: &mut Trace, now: Instant) -> Result<RequestId, KernelError>;

/// Drains every completed request without blocking.
pub fn try_poll(&mut self, trace: &mut Trace)
    -> Result<Vec<Settled>, KernelError>;

/// Settles requests that expired at or before `now`, and returns them.
pub fn poll_deadline(&mut self, now: Instant, trace: &mut Trace) -> Vec<Settled>;

/// Settles one request as cancelled (host stop button, tab teardown).
pub fn cancel_request(&mut self, id: RequestId) -> Option<Settled>;
```

```rust
pub struct Settled {
    pub id: RequestId,
    pub frame: FrameId,
    pub result: Result<Outcome, KernelError>,
}

pub enum Outcome {
    Load(NavigationOutcome),
    Eval(EvalOutcome),
    Hit(HitTargetInfo),
    Focusables(Vec<(u32, String)>),
    Text(String),
    Input(InputOutcome),
    Scroll(NavigationOutcome),
    Tick(Option<NavigationOutcome>),
    Cancelled,
}
```

## Event-loop contract for the host

1. `submit_*` from the event handler; keep the returned id if the answer matters
   (focusables, hit test, text, eval) — the frame is already known, so dropping
   the id is safe for fire-and-forget input.
2. Call `poll_deadline(now, &mut trace)` on every tick and `try_poll` when you
   have spare work; both are `O(pending)` and never read from a child that has
   nothing ready.
3. On `Err(KernelError::Stale(_))` re-resolve the frame and re-submit. On
   `Timeout` decide per caller: an input may be dropped, a query usually retries
   once.
4. `Outcome::Load`, `Outcome::Input` and `Outcome::Eval` may carry a frame; if
   the presenting path is separate, the accepted frame is already recorded on
   the session — present it through the usual path.

Defaults: per-request deadline 10 s (`set_request_deadline` still applies),
pending bound 32 per session (`KernelError::QueueFull` beyond it), and every
pending entry is settled by the first of: a reply, a deadline, an explicit
cancel, or a navigation that supersedes it.

## Rules the implementation holds

- **Order per view.** One child answers in socket order; replies carry the
  request id, so several in flight on one view cannot be mismatched.
- **Supersession.** A new navigation on a frame settles every pending request on
  that frame as `KernelError::Stale(StaleReason::SupersededView)`, with no frame
  produced and no wire traffic. The child's own generation check remains the
  second line of defence.
- **Bounds.** Submitting past `max_pending` returns `KernelError::QueueFull`
  without writing.
- **Cancellation is typed.** `cancel_request` settles as `Outcome::Cancelled`
  and also sends `Cancel` for the child's task; the entry never expires later.
- **Synchronous wrappers stay.** `load_in_frame`, `eval_in_frame`, … are the same
  operations as `submit_*` + a bounded poll loop; existing callers and tests are
  unchanged in behaviour.

## Wire changes (protocol 3)

`PROTOCOL_VERSION`, min and max all become 3; the v1 legacy opener is unchanged,
so an old host still gets the lifecycle-only mode and fails cleanly on view
messages. Additive fields only:

- `request: u64` (non-zero) on `LoadDocument`, `Scroll`, `Eval`, `HitTest`,
  `Focusables`, `VisibleText`, `Pointer`, `Key`, `Ime`.
- `request: u64` on `DocLoaded`, `EvalDone`, `HitTestDone`, `FocusablesDone`,
  `VisibleTextDone`, `InputDone`, `Cancelled`, `Error`.

Frames (`FrameHeader`, `FrameReady`, `FrameChunk`) stay request-free: they always
follow their reply and the pending entry already holds the generation.
`PROTOCOL_MISMATCH_EXIT` and the `Reject` path are unchanged; the mismatch proof
moves to offering 4.

No new `unsafe`: the pending table is plain data, and `ae-ipc` keeps its
descriptor/mapping budget (`21/21`).
