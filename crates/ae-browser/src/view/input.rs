//! Input events and what they activate.

use std::time::Instant;

use super::{
    ActionResult, ActivateBy, ActivationResult, ActivationTarget, AgentAction, DomOp, DomResult,
    EmbedError, HistoryStep, IDLE_LIMIT, ImeKind, InputOutcome, InputReply, InputTx, InputWaiter,
    KeyKind, LoadEvent, NavigationRequest, Notice, Outcome, PointerKind, PointerPhase,
    QUIET_PERIOD, Reply, ResultSender, ScriptWorld, View, ViewInput, Waiter, failed, unexpected,
};
use crate::contract::JsValue;
use ae_ipc_schema::FocusAction;

/// CSS pixels an arrow key scrolls.
const ARROW_SCROLL: f32 = 40.0;
/// Part of the viewport a page key scrolls.
const PAGE_SCROLL: f32 = 0.875;
/// Shift, in the modifier bits of a [`ViewInput`].
const SHIFT: u8 = 1;

impl View {
    pub(super) fn input(&mut self, input: ViewInput, reply: InputTx) {
        let now = Instant::now();
        self.last_change = now;
        let mut activates = None;
        let mut context_menu = None;
        let submitted = match input {
            ViewInput::Pointer {
                phase,
                x,
                y,
                dx,
                dy,
                button,
                clicks,
                modifiers,
            } => {
                if phase == PointerPhase::Up && button == 0 && clicks > 0 {
                    activates = Some(ActivateBy::Click(x, y));
                }
                if phase == PointerPhase::Down && button == 2 {
                    context_menu = Some((x, y));
                }
                let kind = match phase {
                    PointerPhase::Down => PointerKind::Down,
                    PointerPhase::Up => PointerKind::Up,
                    PointerPhase::Move => PointerKind::Move,
                    PointerPhase::Wheel => PointerKind::Wheel,
                };
                self.submit(|session, trace| {
                    let frame = session.root_frame();
                    session.submit_pointer(
                        frame, kind, x, y, dx, dy, button, clicks, modifiers, trace, now,
                    )
                })
            }
            ViewInput::Key {
                down,
                key,
                code,
                text,
                modifiers,
                repeat,
            } => {
                if down {
                    activates = self.key_activates(&key, modifiers, repeat);
                }
                let text = self.typed_text(&key, text);
                let kind = if down { KeyKind::Down } else { KeyKind::Up };
                self.submit(|session, trace| {
                    let frame = session.root_frame();
                    session.submit_key(
                        frame, kind, &key, &code, &text, modifiers, repeat, trace, now,
                    )
                })
            }
            ViewInput::Preedit(text) => self.submit_ime(ImeKind::Preedit, &text),
            ViewInput::Commit(text) => self.submit_ime(ImeKind::Commit, &text),
            ViewInput::CancelComposition => self.submit_ime(ImeKind::Cancel, ""),
        };
        let waiter = InputWaiter {
            activates,
            context_menu,
            reply,
        };
        match submitted {
            Ok(id) => {
                self.waiting.insert(id, Waiter::Input(waiter));
            }
            Err(error) => waiter.reply.fail(error),
        }
    }

    fn submit_ime(
        &mut self,
        kind: ImeKind,
        text: &str,
    ) -> Result<ae_kernel::RequestId, EmbedError> {
        self.submit(|session, trace| {
            let frame = session.root_frame();
            session.submit_ime(frame, kind, text, trace, Instant::now())
        })
    }

    /// Text a key inserts: control characters are commands, except that Enter
    /// breaks a line where lines exist.
    fn typed_text(&self, key: &str, text: String) -> String {
        if key == "Enter" {
            let multiline =
                self.document.focused_tag == "textarea" || self.document.focused_is_editable;
            return if multiline {
                "\n".to_owned()
            } else {
                String::new()
            };
        }
        if text.chars().any(char::is_control) {
            return String::new();
        }
        text
    }

    /// Default action of a key press.
    ///
    /// Spec: WHATWG HTML §6.4.1 (activation), §4.10.21.2 (implicit submission),
    /// §6.6.3 (sequential focus navigation).
    fn key_activates(&self, key: &str, modifiers: u8, repeat: bool) -> Option<ActivateBy> {
        let page = &self.document;
        let button = page.focused_tag == "button"
            || (page.focused_tag == "input"
                && matches!(
                    page.focused_input_type.as_str(),
                    "submit" | "button" | "reset"
                ));
        let checkable = page.focused_tag == "input"
            && matches!(page.focused_input_type.as_str(), "checkbox" | "radio");
        let types_text = page.focused_is_text_entry || page.focused_is_editable;
        // Keys that activate the focused element.
        let activates = match key {
            "Enter" => button || page.focused_has_link,
            " " => button || checkable,
            _ => false,
        };
        match key {
            "Tab" => Some(ActivateBy::NextStop {
                backwards: modifiers & SHIFT != 0,
            }),
            "Enter" | " " if repeat => None,
            _ if activates => page.focused_handle.map(ActivateBy::Focus),
            "Enter" if page.focused_tag == "input" => Some(ActivateBy::FormOfFocus),
            _ if types_text => None,
            _ => self.key_scrolls(key, modifiers),
        }
    }

    fn key_scrolls(&self, key: &str, modifiers: u8) -> Option<ActivateBy> {
        let scale = f64::from(self.extent.scale_milli.max(1)) / 1000.0;
        #[allow(clippy::cast_possible_truncation)]
        let page = (f64::from(self.extent.height) / scale) as f32 * PAGE_SCROLL;
        let (dx, dy) = match key {
            "ArrowUp" => (0.0, -ARROW_SCROLL),
            "ArrowDown" => (0.0, ARROW_SCROLL),
            "ArrowLeft" => (-ARROW_SCROLL, 0.0),
            "ArrowRight" => (ARROW_SCROLL, 0.0),
            "PageUp" => (0.0, -page),
            " " if modifiers & SHIFT != 0 => (0.0, -page),
            "PageDown" | " " => (0.0, page),
            // The document clamps what lies beyond its ends.
            "Home" => (0.0, -1.0e7),
            "End" => (0.0, 1.0e7),
            _ => return None,
        };
        Some(ActivateBy::Scroll { dx, dy })
    }

    /// The page's listeners ran; runs the default action unless they objected.
    pub(super) fn input_dispatched(
        &mut self,
        waiter: InputWaiter,
        result: Result<Outcome, EmbedError>,
    ) {
        let InputOutcome {
            changed,
            allowed,
            frame,
            ..
        } = match result {
            Ok(Outcome::Input(outcome)) => outcome,
            other => {
                waiter.reply.fail(unexpected(other));
                return;
            }
        };
        if let Some(frame) = &frame {
            self.present(frame);
        }
        let reply = InputReply { changed, allowed };
        let context_menu = waiter.context_menu.filter(|_| allowed);
        let Some(activation) = waiter.activates.filter(|_| allowed) else {
            self.finish_input(waiter.reply, reply);
            if let Some((x, y)) = context_menu {
                self.ask_context_menu(x, y);
            }
            return;
        };
        let submitted = match activation {
            ActivateBy::Click(x, y) => self
                .submit(|session, trace| {
                    let frame = session.root_frame();
                    session.submit_hit_test(frame, x, y, trace, Instant::now())
                })
                .map(|id| (id, true)),
            ActivateBy::NextStop { backwards } => {
                self.finish_input(waiter.reply, reply);
                self.ask_focus_stops(backwards);
                return;
            }
            ActivateBy::Scroll { dx, dy } => {
                self.finish_input(waiter.reply, reply);
                self.scroll_by(dx, dy, Waiter::Frame);
                return;
            }
            ActivateBy::Focus(handle) => self
                .submit_activation(ActivationTarget::Handle(handle))
                .map(|id| (id, false)),
            ActivateBy::FormOfFocus => self
                .submit_activation(ActivationTarget::FocusedForm)
                .map(|id| (id, false)),
        };
        match submitted {
            Ok((id, true)) => {
                self.waiting.insert(id, Waiter::ClickTarget(waiter, reply));
            }
            Ok((id, false)) => {
                self.waiting.insert(id, Waiter::Activation(waiter, reply));
            }
            Err(_) => self.finish_input(waiter.reply, reply),
        }
    }

    /// Bucketizes a viewport point for a context-menu request.
    fn css_pixel(value: f32) -> i32 {
        let rounded = value.round();
        if rounded.is_finite() {
            #[allow(clippy::cast_possible_truncation)]
            {
                rounded as i32
            }
        } else {
            0
        }
    }

    /// Hit-tests the element a context menu was requested on and tells the
    /// delegate once the renderer answers.
    fn ask_context_menu(&mut self, x: f32, y: f32) {
        let submitted = self.submit(|session, trace| {
            let frame = session.root_frame();
            session.submit_hit_test(frame, x, y, trace, Instant::now())
        });
        if let Ok(id) = submitted {
            self.waiting.insert(
                id,
                Waiter::ContextMenu {
                    x: Self::css_pixel(x),
                    y: Self::css_pixel(y),
                },
            );
        }
    }

    fn submit_activation(
        &mut self,
        target: ActivationTarget,
    ) -> Result<ae_kernel::RequestId, EmbedError> {
        self.submit(|session, trace| {
            let frame = session.root_frame();
            session.submit_dom(frame, DomOp::Activate(target), trace, Instant::now())
        })
    }

    fn ask_focus_stops(&mut self, backwards: bool) {
        let submitted = self.submit(|session, trace| {
            session.submit_focusables(session.root_frame(), trace, Instant::now())
        });
        if let Ok(id) = submitted {
            self.waiting.insert(id, Waiter::FocusStops { backwards });
        }
    }

    /// Moves focus to the stop after the focused one.
    pub(super) fn focus_stops(&mut self, backwards: bool, result: Result<Outcome, EmbedError>) {
        let Ok(Outcome::Focusables(stops)) = result else {
            return;
        };
        if stops.is_empty() {
            return;
        }
        let at = self
            .document
            .focused_handle
            .and_then(|focused| stops.iter().position(|stop| stop.handle == focused));
        let next = match (at, backwards) {
            (Some(at), false) => (at + 1) % stops.len(),
            (Some(at), true) => (at + stops.len() - 1) % stops.len(),
            (None, false) => 0,
            (None, true) => stops.len() - 1,
        };
        self.ask_page(
            DomOp::Focus(FocusAction::Handle(stops[next].handle)),
            Waiter::Settled,
        );
        self.ask_page(DomOp::Focus(FocusAction::SetVisible(true)), Waiter::Settled);
        self.refresh_state();
    }

    pub(super) fn click_target(
        &mut self,
        waiter: InputWaiter,
        reply: InputReply,
        result: Result<Outcome, EmbedError>,
    ) {
        let handle = match result {
            Ok(Outcome::Hit(target)) if target.found => target.handle,
            _ => 0,
        };
        if handle != 0
            && let Ok(id) = self.submit_activation(ActivationTarget::Handle(handle))
        {
            self.waiting.insert(id, Waiter::Activation(waiter, reply));
            return;
        }
        self.finish_input(waiter.reply, reply);
    }

    pub(super) fn activated(
        &mut self,
        waiter: InputWaiter,
        mut reply: InputReply,
        result: Result<Outcome, EmbedError>,
    ) {
        if let Ok(Outcome::Dom(DomResult::Activation(activation))) = result {
            reply.changed |= activation == ActivationResult::Toggled;
            match activation {
                ActivationResult::None | ActivationResult::Toggled => {}
                ActivationResult::Link { href, target } => {
                    let id = self.next_navigation();
                    self.follow(id, &href, target.as_deref(), HistoryStep::Push);
                }
                ActivationResult::Form {
                    action,
                    method,
                    encoding,
                    body,
                } => self.submit_form(action, method, encoding, body),
            }
        }
        self.finish_input(waiter.reply, reply);
    }

    /// Spec: WHATWG HTML §4.10.21.3 (form submission algorithm).
    fn submit_form(&mut self, action: String, method: u8, encoding: u8, body: Option<Vec<u8>>) {
        let id = self.next_navigation();
        if self
            .policy
            .as_ref()
            .is_some_and(|policy| !policy.allows_form_action(&action))
        {
            self.fail_form(id, action, "the Content Security Policy blocks this form");
            return;
        }
        if method == 0 {
            self.follow(id, &action, None, HistoryStep::Push);
            return;
        }
        let content_type = match encoding {
            0 => "application/x-www-form-urlencoded",
            1 => "text/plain",
            _ => {
                self.fail_form(
                    id,
                    action,
                    "this form uploads files, which is not supported yet",
                );
                return;
            }
        };
        let mut request = NavigationRequest::get(action);
        "POST".clone_into(&mut request.method);
        request
            .headers
            .push(("content-type".to_owned(), content_type.to_owned()));
        request.body = Some(body.unwrap_or_default());
        request.referrer = Some(self.page.url.clone());
        self.propose(id, request, HistoryStep::Push, Reply::Nobody);
    }

    fn fail_form(&self, id: super::NavigationId, url: String, reason: &str) {
        let reason = reason.to_owned();
        self.callbacks
            .notify(Notice::Load(id, LoadEvent::Failed { url, reason }));
    }

    fn finish_input(&mut self, tx: InputTx, reply: InputReply) {
        self.refresh_state();
        match tx {
            InputTx::Nobody => {}
            InputTx::Host(tx) => tx.send(Ok(reply)),
            InputTx::Agent(tx, summary) => {
                tx.send(Ok(self.action_result(reply.changed, summary)));
            }
        }
    }

    pub(super) fn action_result(&self, dom_changed: bool, summary: String) -> ActionResult {
        ActionResult {
            ok: true,
            url: self.page.url.clone(),
            dom_changed,
            summary,
        }
    }

    /// Scrolls the document by a distance in CSS pixels.
    fn scroll_by(&mut self, dx: f32, dy: f32, waiter: Waiter) {
        #[allow(clippy::cast_possible_truncation)]
        let (dx, dy) = (dx.round() as i32, dy.round() as i32);
        let x = self.document.scroll_x.saturating_add(dx).max(0);
        let y = self.document.scroll_y.saturating_add(dy).max(0);
        let submitted = self.submit(|session, trace| {
            session.submit_scroll(session.root_frame(), x, y, trace, Instant::now())
        });
        if let Ok(id) = submitted {
            self.waiting.insert(id, waiter);
        }
    }

    /// Carries out one step of an agent the way a person's input would.
    pub(super) fn perform(&mut self, action: AgentAction, tx: ResultSender<ActionResult>) {
        match action {
            AgentAction::Click { x, y } => {
                for phase in [PointerPhase::Move, PointerPhase::Down] {
                    self.input(pointer(phase, x, y), InputTx::Nobody);
                }
                let summary = format!("click ({x:.1}, {y:.1})");
                self.input(pointer(PointerPhase::Up, x, y), InputTx::Agent(tx, summary));
            }
            AgentAction::TypeText { text } => {
                let summary = format!("typed {} chars", text.chars().count());
                self.input(ViewInput::Commit(text), InputTx::Agent(tx, summary));
            }
            #[allow(clippy::cast_precision_loss)]
            AgentAction::Scroll { dx, dy } => {
                if self.session.is_none() {
                    tx.send(Err(failed("the view has no live document")));
                    return;
                }
                let summary = format!("scrolled ({dx}, {dy})");
                self.scroll_by(dx as f32, dy as f32, Waiter::ActionFrame(tx, summary));
            }
            AgentAction::WaitIdle => self.idle.push((Instant::now(), tx)),
        }
    }

    /// Answers whoever waits for the view to settle: nothing is loading or in
    /// flight, and the page has not changed for a while.
    pub(super) fn report_idle(&mut self) {
        if self.idle.is_empty() {
            return;
        }
        let quiet = self.proposal.is_none()
            && self.navigation.is_none()
            && self.waiting.is_empty()
            && self.last_change.elapsed() >= QUIET_PERIOD;
        let mut still_waiting = Vec::new();
        for (since, tx) in std::mem::take(&mut self.idle) {
            if quiet {
                tx.send(Ok(self.action_result(false, "idle".to_owned())));
            } else if since.elapsed() >= IDLE_LIMIT {
                let mut result = self.action_result(false, "the page is still busy".to_owned());
                result.ok = false;
                tx.send(Ok(result));
            } else {
                still_waiting.push((since, tx));
            }
        }
        self.idle = still_waiting;
    }

    pub(super) fn evaluate(
        &mut self,
        world: &ScriptWorld,
        source: &str,
        tx: ResultSender<JsValue>,
    ) {
        if let ScriptWorld::Isolated(_) = world {
            tx.send(Err(failed(
                "isolated script worlds require renderer world table support",
            )));
            return;
        }
        self.ask(
            |session, trace| {
                session.submit_eval(session.root_frame(), source, trace, Instant::now())
            },
            tx,
            Waiter::Evaluate,
        );
    }
}

const fn pointer(phase: PointerPhase, x: f32, y: f32) -> ViewInput {
    ViewInput::Pointer {
        phase,
        x,
        y,
        dx: 0.0,
        dy: 0.0,
        button: 0,
        clicks: 1,
        modifiers: 0,
    }
}

impl InputTx {
    fn fail(self, error: EmbedError) {
        match self {
            Self::Nobody => {}
            Self::Host(tx) => tx.send(Err(error)),
            Self::Agent(tx, _) => tx.send(Err(error)),
        }
    }
}
