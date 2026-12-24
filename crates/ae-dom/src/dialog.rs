//! HTML `<dialog>` showing, closing, close watchers, and light dismiss.
//!
//! Spec: WHATWG HTML, the dialog element. `show`, `showModal`, `close`, and
//! `requestClose` follow those method steps. Adding or removing the `open`
//! attribute runs the dialog setup and cleanup steps. This document is the
//! fully active page document: there is no discarded browsing context.
//! Toggle and `close` tasks wait for [`Document::flush_dialog_tasks`]. Focus
//! is a document field. The rendering loop, top-layer animations, and inert
//! subtrees are not invented here. A modal records the dialog that blocks the
//! document and moves focus; it does not mark every outside node inert.

use std::collections::{BTreeSet, HashMap, VecDeque};

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;
use crate::types::{ClosedBy, DialogEvent, DialogPointer, EventInit};

const CLOSED: &str = "closed";
const OPEN: &str = "open";

#[derive(Debug, Clone, Copy)]
struct ToggleTracker {
    task: u64,
    old_state: &'static str,
}

#[derive(Debug, Clone, Default)]
struct DialogRecord {
    modal: bool,
    return_value: String,
    previously_focused: Option<NodeSlot>,
    watcher: Option<u32>,
    request_return: Option<String>,
    request_source: Option<NodeSlot>,
    enable_request: bool,
    toggle: Option<ToggleTracker>,
}

#[derive(Debug, Clone, Copy)]
struct CloseWatcher {
    dialog: NodeSlot,
    can_prevent_close: bool,
    active: bool,
    running_cancel: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclaredClosedBy {
    Any,
    CloseRequest,
    None,
    Auto,
}

#[derive(Debug)]
enum DialogTask {
    Toggle {
        id: u64,
        element: NodeSlot,
        old_state: &'static str,
        new_state: &'static str,
        source: Option<NodeSlot>,
    },
    Close {
        element: NodeSlot,
    },
}

/// Document state for dialogs and their close watchers.
#[derive(Debug)]
pub(crate) struct DialogHost {
    records: HashMap<NodeSlot, DialogRecord>,
    open: Vec<NodeSlot>,
    top_layer: Vec<NodeSlot>,
    pending_top_layer: Vec<NodeSlot>,
    tasks: VecDeque<DialogTask>,
    cancelled: BTreeSet<u64>,
    events: Vec<DialogEvent>,
    next_task: u64,
    groups: Vec<Vec<u32>>,
    watchers: HashMap<u32, CloseWatcher>,
    next_watcher: u32,
    activation: bool,
    pointerdown: Option<NodeSlot>,
    blocked_by: Option<NodeSlot>,
}

impl Default for DialogHost {
    fn default() -> Self {
        Self {
            records: HashMap::new(),
            open: Vec::new(),
            top_layer: Vec::new(),
            pending_top_layer: Vec::new(),
            tasks: VecDeque::new(),
            cancelled: BTreeSet::new(),
            events: Vec::new(),
            next_task: 1,
            groups: vec![Vec::new()],
            watchers: HashMap::new(),
            next_watcher: 1,
            activation: false,
            pointerdown: None,
            blocked_by: None,
        }
    }
}

/// Whether `command` is a dialog command token.
///
/// Spec: WHATWG HTML, dialog is-valid-command steps. The tokens are
/// `close`, `request-close`, and `show-modal`, compared ASCII-case-insensitively.
#[must_use]
pub fn dialog_command_valid(command: &str) -> bool {
    matches!(
        command.to_ascii_lowercase().as_str(),
        "close" | "request-close" | "show-modal"
    )
}

impl Document {
    /// `dialog.show()`.
    ///
    /// An already-open non-modal dialog returns. An already-open modal dialog
    /// throws. A canceled `beforetoggle` leaves the dialog closed.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `dialog` is not an HTML `dialog`.
    /// [`DomError::InvalidState`] when the dialog is already open as a modal.
    /// [`DomError::InvalidNode`] when `dialog` is stale.
    pub fn show_dialog(&mut self, dialog: NodeSlot) -> Result<(), DomError> {
        self.show_dialog_with(dialog, None)
    }

    /// `dialog.showModal()`.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `dialog` is not an HTML `dialog`.
    /// [`DomError::InvalidState`] when the dialog is open and not modal, disconnected,
    /// or already showing as a popover.
    /// [`DomError::InvalidNode`] when `dialog` is stale.
    pub fn show_modal_dialog(&mut self, dialog: NodeSlot) -> Result<(), DomError> {
        self.show_modal_with(dialog, None)
    }

    /// `dialog.close(returnValue)`. `None` omits the argument.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn close_dialog(
        &mut self,
        dialog: NodeSlot,
        return_value: Option<&str>,
    ) -> Result<(), DomError> {
        self.require_dialog(dialog)?;
        self.close_the_dialog(dialog, return_value.map(str::to_owned), None)
    }

    /// `dialog.requestClose(returnValue)`. `None` omits the argument.
    ///
    /// A `cancel` listener can keep the dialog open when the close watcher is
    /// allowed to prevent close. `closedby=none` does not block this method.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    /// [`DomError::InvalidState`] when an open connected dialog has no close watcher.
    pub fn request_close_dialog(
        &mut self,
        dialog: NodeSlot,
        return_value: Option<&str>,
    ) -> Result<(), DomError> {
        self.require_dialog(dialog)?;
        self.request_to_close(dialog, return_value.map(str::to_owned), None)
    }

    /// The dialog's `returnValue`. The element starts as the empty string.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn dialog_return_value(&self, dialog: NodeSlot) -> Result<String, DomError> {
        self.require_dialog(dialog)?;
        Ok(self
            .dialog_host
            .records
            .get(&dialog)
            .map(|record| record.return_value.clone())
            .unwrap_or_default())
    }

    /// Sets `returnValue` without closing the dialog.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn set_dialog_return_value(
        &mut self,
        dialog: NodeSlot,
        value: &str,
    ) -> Result<(), DomError> {
        self.require_dialog(dialog)?;
        value.clone_into(&mut self.record_mut(dialog).return_value);
        Ok(())
    }

    /// Whether the `open` attribute is present.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn dialog_open(&self, dialog: NodeSlot) -> Result<bool, DomError> {
        self.require_dialog(dialog)?;
        self.has_attribute(dialog, OPEN)
    }

    /// The dialog's is-modal flag.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn dialog_is_modal(&self, dialog: NodeSlot) -> Result<bool, DomError> {
        self.require_dialog(dialog)?;
        Ok(self
            .dialog_host
            .records
            .get(&dialog)
            .is_some_and(|record| record.modal))
    }

    /// The computed closed-by state.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn dialog_closed_by(&self, dialog: NodeSlot) -> Result<ClosedBy, DomError> {
        self.require_dialog(dialog)?;
        self.computed_closed_by(dialog)
    }

    /// Open dialogs, oldest first. The last entry is the topmost dialog.
    #[must_use]
    pub fn open_dialogs(&self) -> &[NodeSlot] {
        &self.dialog_host.open
    }

    /// Top layer, bottom first. Modal dialogs are appended when shown.
    ///
    /// A closed modal stays here until [`Document::update_rendering`] processes
    /// the pending removal. Removing the element from the tree drops it immediately.
    #[must_use]
    pub fn top_layer(&self) -> &[NodeSlot] {
        &self.dialog_host.top_layer
    }

    pub(crate) fn request_top_layer_removal(&mut self, element: NodeSlot) {
        if !self.dialog_host.top_layer.contains(&element)
            || self.dialog_host.pending_top_layer.contains(&element)
        {
            return;
        }
        self.dialog_host.pending_top_layer.push(element);
    }

    pub(crate) fn remove_top_layer_immediately(&mut self, element: NodeSlot) {
        self.dialog_host
            .pending_top_layer
            .retain(|slot| *slot != element);
        self.dialog_host.top_layer.retain(|slot| *slot != element);
    }

    pub(crate) fn process_top_layer_removals(&mut self) -> Vec<NodeSlot> {
        let pending = std::mem::take(&mut self.dialog_host.pending_top_layer);
        for element in &pending {
            self.dialog_host.top_layer.retain(|slot| slot != element);
        }
        pending
    }

    /// The modal dialog currently blocking the document, if any.
    #[must_use]
    pub fn blocked_by_modal(&self) -> Option<NodeSlot> {
        self.dialog_host.blocked_by
    }

    /// The focused element, or `None` when focus is the viewport.
    #[must_use]
    pub fn focused_element(&self) -> Option<NodeSlot> {
        self.focused_element
    }

    /// Whether the current focus should match `:focus-visible`.
    ///
    /// Spec: Selectors 4 §8.2. The input modality decides: keyboard focus is
    /// visible, a pointer or script focus is not, unless the embedder records
    /// otherwise.
    #[must_use]
    pub const fn focus_visible(&self) -> bool {
        self.focus_visible
    }

    /// Records the modality of the current focus.
    pub fn set_focus_visible(&mut self, visible: bool) {
        if self.focus_visible != visible {
            self.focus_visible = visible;
            self.touch_state();
        }
    }

    /// Runs the focusing steps for `element`.
    ///
    /// A disconnected element, or an element that is not focusable, does not
    /// take focus. A `dialog` is focusable. Disabled controls and `input`
    /// `type=hidden` are not.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `element` is not an element.
    /// [`DomError::InvalidNode`] when `element` is stale.
    pub fn focus_element(&mut self, element: NodeSlot) -> Result<(), DomError> {
        self.require_element(element)?;
        if !self.is_connected(element)? || !self.is_focusable(element)? {
            return Ok(());
        }
        let changed = self.focused_element != Some(element) || self.focus_visible;
        self.focused_element = Some(element);
        // A focusing step does not itself establish a keyboard modality; the
        // embedder raises the flag when the focus came from a keyboard event.
        self.focus_visible = false;
        if changed {
            self.touch_state();
        }
        Ok(())
    }

    /// Directly sets or clears the focused element (used by the DOM host).
    pub fn set_focused_element(&mut self, element: Option<NodeSlot>) {
        if self.focused_element != element || self.focus_visible {
            self.focused_element = element;
            self.focus_visible = false;
            self.touch_state();
        }
    }

    /// Runs queued dialog `toggle` and `close` tasks, in queue order.
    ///
    /// A show followed by a close before this runs keeps the original old state
    /// on the single remaining toggle task.
    ///
    /// # Errors
    /// [`DomError::InvalidNode`] when a queued dialog slot is stale.
    pub fn flush_dialog_tasks(&mut self) -> Result<(), DomError> {
        let tasks: Vec<DialogTask> = self.dialog_host.tasks.drain(..).collect();
        for task in tasks {
            match task {
                DialogTask::Toggle {
                    id,
                    element,
                    old_state,
                    new_state,
                    source,
                } => {
                    if self.dialog_host.cancelled.contains(&id) {
                        continue;
                    }
                    if self
                        .dialog_host
                        .records
                        .get(&element)
                        .and_then(|record| record.toggle)
                        .is_some_and(|tracker| tracker.task == id)
                    {
                        self.record_mut(element).toggle = None;
                    }
                    self.fire_dialog(
                        element,
                        "toggle",
                        false,
                        Some(old_state),
                        Some(new_state),
                        source,
                    )?;
                }
                DialogTask::Close { element } => {
                    self.fire_dialog(element, "close", false, None, None, None)?;
                }
            }
        }
        self.dialog_host.cancelled.clear();
        Ok(())
    }

    /// Dialog events fired so far, in order.
    #[must_use]
    pub fn dialog_events(&self) -> &[DialogEvent] {
        &self.dialog_host.events
    }

    /// Light-dismiss pointerdown or pointerup at `target`.
    ///
    /// `outside_bounds` is true when the event hits the modal dialog's backdrop
    /// rather than its box. The event is treated as trusted. An empty open-dialog
    /// list returns without looking at `target`.
    ///
    /// # Errors
    /// [`DomError::InvalidNode`] when `target` is stale.
    /// [`DomError::InvalidState`] when the topmost dialog's close watcher is missing.
    pub fn light_dismiss_dialog(
        &mut self,
        kind: DialogPointer,
        target: NodeSlot,
        outside_bounds: bool,
    ) -> Result<(), DomError> {
        if self.dialog_host.open.is_empty() {
            return Ok(());
        }
        let ancestor = self.nearest_clicked_dialog(target, outside_bounds)?;
        match kind {
            DialogPointer::Down => self.dialog_host.pointerdown = ancestor,
            DialogPointer::Up => {
                let same = ancestor == self.dialog_host.pointerdown;
                self.dialog_host.pointerdown = None;
                if !same {
                    return Ok(());
                }
                let Some(top) = self.dialog_host.open.last().copied() else {
                    return Ok(());
                };
                if ancestor == Some(top) || self.computed_closed_by(top)? != ClosedBy::Any {
                    return Ok(());
                }
                let watcher = self
                    .dialog_host
                    .records
                    .get(&top)
                    .and_then(|record| record.watcher)
                    .ok_or(DomError::InvalidState)?;
                self.request_close_watcher(watcher)?;
            }
        }
        Ok(())
    }

    /// Delivers a user close request, such as Escape, to the topmost close watcher.
    ///
    /// A watcher whose computed closed-by state is [`ClosedBy::None`] does not close.
    ///
    /// # Errors
    /// [`DomError::InvalidNode`] when the watcher's dialog is stale.
    pub fn send_close_request(&mut self) -> Result<(), DomError> {
        let Some(watcher) = self.top_close_watcher() else {
            return Ok(());
        };
        self.request_close_watcher(watcher)
    }

    /// Dialog command steps for `command` invoked from `source`.
    ///
    /// `source`'s `value` attribute is the optional value. An invalid token does
    /// nothing. A dialog that is showing as a popover does nothing.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `dialog` is not a dialog or `source` is not
    /// an element. [`DomError::InvalidNode`] for a stale slot. [`DomError::InvalidState`]
    /// when `show-modal` or `request-close` hits those methods' state errors.
    pub fn run_dialog_command(
        &mut self,
        dialog: NodeSlot,
        source: NodeSlot,
        command: &str,
    ) -> Result<(), DomError> {
        self.require_dialog(dialog)?;
        self.require_element(source)?;
        if !dialog_command_valid(command) || self.popover_open(dialog)? {
            return Ok(());
        }
        let value = self.attribute(source, "value")?.map(str::to_owned);
        match command.to_ascii_lowercase().as_str() {
            "close" if self.has_attribute(dialog, OPEN)? => {
                self.close_the_dialog(dialog, value, Some(source))?;
            }
            "request-close" if self.has_attribute(dialog, OPEN)? => {
                self.request_to_close(dialog, value, Some(source))?;
            }
            "show-modal" if !self.has_attribute(dialog, OPEN)? => {
                self.show_modal_with(dialog, Some(source))?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Gives the next established close watcher history-action activation.
    ///
    /// The flag is consumed by the next watcher. That watcher can prevent close
    /// even when older watchers already share the document.
    pub fn set_close_watcher_activation(&mut self, active: bool) {
        self.dialog_host.activation = active;
    }

    pub(crate) fn dialog_inserted(&mut self, node: NodeSlot) -> Result<(), DomError> {
        let descendants = self.preorder(node);
        for current in descendants {
            if self.is_html_dialog(current)?
                && self.is_connected(current)?
                && self.has_attribute(current, OPEN)?
                && !self.dialog_host.open.contains(&current)
            {
                self.dialog_setup(current)?;
            }
        }
        Ok(())
    }

    pub(crate) fn dialog_removed_subtree(&mut self, node: NodeSlot) -> Result<(), DomError> {
        for current in self.preorder(node) {
            self.dialog_removing_steps(current)?;
        }
        Ok(())
    }

    pub(crate) fn dialog_open_attribute_changed(
        &mut self,
        element: NodeSlot,
        old_value: Option<&str>,
        new_value: Option<&str>,
    ) -> Result<(), DomError> {
        if !self.is_html_dialog(element)? {
            return Ok(());
        }
        if new_value.is_none() && old_value.is_some() {
            self.dialog_cleanup(element);
        }
        if new_value.is_some() && old_value.is_none() && self.is_connected(element)? {
            self.dialog_setup(element)?;
        }
        Ok(())
    }

    fn show_dialog_with(
        &mut self,
        dialog: NodeSlot,
        source: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        self.require_dialog(dialog)?;
        let open = self.has_attribute(dialog, OPEN)?;
        if open && !self.is_modal(dialog) {
            return Ok(());
        }
        if open {
            return Err(DomError::InvalidState);
        }
        let canceled = self.fire_dialog(
            dialog,
            "beforetoggle",
            true,
            Some(CLOSED),
            Some(OPEN),
            source,
        )?;
        if canceled || self.has_attribute(dialog, OPEN)? {
            return Ok(());
        }
        self.queue_dialog_toggle(dialog, CLOSED, OPEN, source);
        self.set_attribute(dialog, OPEN, "")?;
        self.record_mut(dialog).previously_focused = self.focused_element;
        let endpoint = self.topmost_popover_ancestor(dialog);
        self.hide_popovers_until(endpoint)?;
        self.run_dialog_focusing_steps(dialog)?;
        Ok(())
    }

    fn show_modal_with(
        &mut self,
        dialog: NodeSlot,
        source: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        self.require_dialog(dialog)?;
        let open = self.has_attribute(dialog, OPEN)?;
        if open && self.is_modal(dialog) {
            return Ok(());
        }
        if open || !self.is_connected(dialog)? || self.popover_open(dialog)? {
            return Err(DomError::InvalidState);
        }
        let canceled = self.fire_dialog(
            dialog,
            "beforetoggle",
            true,
            Some(CLOSED),
            Some(OPEN),
            source,
        )?;
        if canceled
            || self.has_attribute(dialog, OPEN)?
            || !self.is_connected(dialog)?
            || self.popover_open(dialog)?
        {
            return Ok(());
        }
        self.queue_dialog_toggle(dialog, CLOSED, OPEN, source);
        self.set_attribute(dialog, OPEN, "")?;
        if self
            .dialog_host
            .records
            .get(&dialog)
            .and_then(|record| record.watcher)
            .is_none()
        {
            return Err(DomError::InvalidState);
        }
        self.record_mut(dialog).modal = true;
        self.dialog_host.blocked_by = Some(dialog);
        if !self.dialog_host.top_layer.contains(&dialog) {
            self.dialog_host.top_layer.push(dialog);
        }
        self.record_mut(dialog).previously_focused = self.focused_element;
        let endpoint = self.topmost_popover_ancestor(dialog);
        self.hide_popovers_until(endpoint)?;
        self.run_dialog_focusing_steps(dialog)?;
        Ok(())
    }

    fn close_the_dialog(
        &mut self,
        subject: NodeSlot,
        result: Option<String>,
        source: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        if !self.has_attribute(subject, OPEN)? {
            return Ok(());
        }
        let _ = self.fire_dialog(
            subject,
            "beforetoggle",
            false,
            Some(OPEN),
            Some(CLOSED),
            source,
        )?;
        if !self.has_attribute(subject, OPEN)? {
            return Ok(());
        }
        self.queue_dialog_toggle(subject, OPEN, CLOSED, source);
        self.remove_attribute(subject, OPEN)?;
        let was_modal = self.is_modal(subject);
        if was_modal {
            self.request_top_layer_removal(subject);
        }
        self.record_mut(subject).modal = false;
        if let Some(result) = result {
            self.record_mut(subject).return_value = result;
        }
        self.record_mut(subject).request_return = None;
        self.record_mut(subject).request_source = None;
        let previous = self.record_mut(subject).previously_focused.take();
        if self.dialog_host.blocked_by == Some(subject) {
            self.dialog_host.blocked_by = self
                .dialog_host
                .open
                .iter()
                .rev()
                .copied()
                .find(|slot| self.is_modal(*slot));
        }
        if let Some(element) = previous {
            let inside = self
                .focused_element
                .is_some_and(|focused| self.node_inside(focused, subject));
            if inside || was_modal {
                self.focus_element(element)?;
            }
        }
        self.dialog_host
            .tasks
            .push_back(DialogTask::Close { element: subject });
        Ok(())
    }

    fn request_to_close(
        &mut self,
        subject: NodeSlot,
        return_value: Option<String>,
        source: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        if !self.has_attribute(subject, OPEN)? || !self.is_connected(subject)? {
            return Ok(());
        }
        let watcher = self
            .dialog_host
            .records
            .get(&subject)
            .and_then(|record| record.watcher)
            .ok_or(DomError::InvalidState)?;
        self.record_mut(subject).enable_request = true;
        self.record_mut(subject).request_return = return_value;
        self.record_mut(subject).request_source = source;
        let result = self.request_close_watcher(watcher);
        if let Some(record) = self.dialog_host.records.get_mut(&subject) {
            record.enable_request = false;
        }
        result
    }

    fn dialog_setup(&mut self, subject: NodeSlot) -> Result<(), DomError> {
        if self.dialog_host.open.contains(&subject) {
            return Err(DomError::InvalidState);
        }
        if self
            .dialog_host
            .records
            .get(&subject)
            .and_then(|record| record.watcher)
            .is_some()
        {
            return Err(DomError::InvalidState);
        }
        self.dialog_host.open.push(subject);
        let watcher = self.establish_close_watcher(subject)?;
        self.record_mut(subject).watcher = Some(watcher);
        Ok(())
    }

    fn dialog_cleanup(&mut self, subject: NodeSlot) {
        self.dialog_host.open.retain(|slot| *slot != subject);
        let watcher = self
            .dialog_host
            .records
            .get(&subject)
            .and_then(|record| record.watcher);
        if let Some(watcher) = watcher {
            self.destroy_close_watcher(watcher);
            self.record_mut(subject).watcher = None;
        }
    }

    fn dialog_removing_steps(&mut self, node: NodeSlot) -> Result<(), DomError> {
        if !self.is_html_dialog(node)? {
            return Ok(());
        }
        if self.has_attribute(node, OPEN)? {
            self.dialog_cleanup(node);
        }
        self.remove_top_layer_immediately(node);
        self.record_mut(node).modal = false;
        if self.dialog_host.blocked_by == Some(node) {
            self.dialog_host.blocked_by = self
                .dialog_host
                .open
                .iter()
                .rev()
                .copied()
                .find(|slot| self.is_modal(*slot));
        }
        Ok(())
    }

    fn establish_close_watcher(&mut self, dialog: NodeSlot) -> Result<u32, DomError> {
        self.must(dialog)?;
        if self.dialog_host.groups.is_empty() {
            self.dialog_host.groups.push(Vec::new());
        }
        if self.dialog_host.activation {
            let occupied = self
                .dialog_host
                .groups
                .last()
                .is_some_and(|group| !group.is_empty());
            if occupied {
                self.dialog_host.groups.push(Vec::new());
            }
        }
        let can_prevent_close = self.dialog_host.groups.last().is_some_and(Vec::is_empty);
        let id = self.dialog_host.next_watcher;
        self.dialog_host.next_watcher = id.saturating_add(1);
        if let Some(group) = self.dialog_host.groups.last_mut() {
            group.push(id);
        }
        self.dialog_host.watchers.insert(
            id,
            CloseWatcher {
                dialog,
                can_prevent_close,
                active: true,
                running_cancel: false,
            },
        );
        self.dialog_host.activation = false;
        Ok(id)
    }

    fn destroy_close_watcher(&mut self, id: u32) {
        if let Some(watcher) = self.dialog_host.watchers.get_mut(&id) {
            watcher.active = false;
        }
        for group in &mut self.dialog_host.groups {
            group.retain(|watcher| *watcher != id);
        }
        while self.dialog_host.groups.len() > 1
            && self.dialog_host.groups.first().is_some_and(Vec::is_empty)
        {
            self.dialog_host.groups.remove(0);
        }
    }

    fn request_close_watcher(&mut self, id: u32) -> Result<(), DomError> {
        let Some(watcher) = self.dialog_host.watchers.get(&id).copied() else {
            return Ok(());
        };
        if !watcher.active || watcher.running_cancel {
            return Ok(());
        }
        let dialog = watcher.dialog;
        if !self.close_watcher_enabled(dialog) {
            return Ok(());
        }
        if let Some(stored) = self.dialog_host.watchers.get_mut(&id) {
            stored.running_cancel = true;
        }
        let prevented = self.fire_dialog(
            dialog,
            "cancel",
            watcher.can_prevent_close,
            None,
            None,
            None,
        )?;
        if let Some(stored) = self.dialog_host.watchers.get_mut(&id) {
            stored.running_cancel = false;
        }
        if prevented && watcher.can_prevent_close {
            return Ok(());
        }
        let (result, source) = self
            .dialog_host
            .records
            .get(&dialog)
            .map_or((None, None), |record| {
                (record.request_return.clone(), record.request_source)
            });
        self.close_the_dialog(dialog, result, source)
    }

    fn close_watcher_enabled(&self, dialog: NodeSlot) -> bool {
        let forced = self
            .dialog_host
            .records
            .get(&dialog)
            .is_some_and(|record| record.enable_request);
        forced || self.computed_closed_by(dialog).ok() != Some(ClosedBy::None)
    }

    fn top_close_watcher(&self) -> Option<u32> {
        self.dialog_host.groups.iter().rev().find_map(|group| {
            group.iter().rev().copied().find(|id| {
                self.dialog_host
                    .watchers
                    .get(id)
                    .is_some_and(|watcher| watcher.active)
            })
        })
    }

    fn run_dialog_focusing_steps(&mut self, subject: NodeSlot) -> Result<(), DomError> {
        let control = if self.has_attribute(subject, "autofocus")? {
            subject
        } else {
            self.focus_delegate(subject)?.unwrap_or(subject)
        };
        self.focus_element(control)
    }

    fn focus_delegate(&self, subject: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let mut sequential = None;
        for node in self.preorder(subject) {
            if node == subject || !self.is_connected(node)? {
                continue;
            }
            let index = self.must(node)?;
            if self.columns.kind[index] != NodeKind::Element {
                continue;
            }
            if self.has_attribute(node, "autofocus")? {
                return Ok(Some(node));
            }
            if sequential.is_none() && self.is_sequentially_focusable(node)? {
                sequential = Some(node);
            }
        }
        Ok(sequential)
    }

    pub(crate) fn is_focusable(&self, element: NodeSlot) -> Result<bool, DomError> {
        if self.in_inert_subtree(element)? {
            return Ok(false);
        }
        if self.is_html_dialog(element)? {
            return Ok(!self.has_attribute(element, "disabled")?);
        }
        self.is_sequentially_focusable(element)
    }

    /// Whether `element` or an ancestor carries `inert`.
    ///
    /// Spec: WHATWG HTML §6.4: an inert node is not a focusable area.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for a stale node.
    pub fn in_inert_subtree(&self, element: NodeSlot) -> Result<bool, DomError> {
        let mut current = Some(element);
        while let Some(node) = current {
            if self.columns.kind[self.must(node)?] == NodeKind::Element
                && self.has_attribute(node, "inert")?
            {
                return Ok(true);
            }
            current = match self.parent(node)? {
                Some(parent) => Some(parent),
                None => self.shadow_host(node)?,
            };
        }
        Ok(false)
    }

    fn is_sequentially_focusable(&self, element: NodeSlot) -> Result<bool, DomError> {
        let index = self.require_element(element)?;
        if self.columns.namespace[index] != Some(ae_html::Namespace::Html) {
            return Ok(false);
        }
        if self.has_attribute(element, "disabled")? {
            return Ok(false);
        }
        let name = self.columns.local_name[index].as_deref().unwrap_or("");
        if name == "input"
            && self
                .attribute(element, "type")?
                .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden"))
        {
            return Ok(false);
        }
        if matches!(name, "button" | "input" | "select" | "textarea" | "summary") {
            return Ok(true);
        }
        if matches!(name, "a" | "area") && self.has_attribute(element, "href")? {
            return Ok(true);
        }
        self.has_attribute(element, "tabindex")
    }

    fn computed_closed_by(&self, dialog: NodeSlot) -> Result<ClosedBy, DomError> {
        Ok(match self.declared_closed_by(dialog)? {
            DeclaredClosedBy::Any => ClosedBy::Any,
            DeclaredClosedBy::CloseRequest => ClosedBy::CloseRequest,
            DeclaredClosedBy::None => ClosedBy::None,
            DeclaredClosedBy::Auto => {
                if self.is_modal(dialog) {
                    ClosedBy::CloseRequest
                } else {
                    ClosedBy::None
                }
            }
        })
    }

    fn declared_closed_by(&self, dialog: NodeSlot) -> Result<DeclaredClosedBy, DomError> {
        let Some(value) = self.attribute(dialog, "closedby")? else {
            return Ok(DeclaredClosedBy::Auto);
        };
        Ok(match value.to_ascii_lowercase().as_str() {
            "any" => DeclaredClosedBy::Any,
            "closerequest" => DeclaredClosedBy::CloseRequest,
            "none" => DeclaredClosedBy::None,
            _ => DeclaredClosedBy::Auto,
        })
    }

    fn nearest_clicked_dialog(
        &self,
        target: NodeSlot,
        outside_bounds: bool,
    ) -> Result<Option<NodeSlot>, DomError> {
        self.must(target)?;
        if outside_bounds
            && self.is_html_dialog(target)?
            && self.has_attribute(target, OPEN)?
            && self.is_modal(target)
        {
            return Ok(None);
        }
        let mut current = Some(target);
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(node) = current else {
                return Ok(None);
            };
            if self.is_html_dialog(node)? && self.has_attribute(node, OPEN)? {
                return Ok(Some(node));
            }
            current = self.flat_parent(node)?;
        }
        Err(DomError::InvalidNode)
    }

    fn flat_parent(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let Some(parent) = self.parent(node)? else {
            return Ok(None);
        };
        let index = self.must(parent)?;
        if self.columns.kind[index] == NodeKind::ShadowRoot {
            return Ok(self.columns.host[index]);
        }
        Ok(Some(parent))
    }

    fn topmost_popover_ancestor(&self, element: NodeSlot) -> Option<NodeSlot> {
        self.popover_showing
            .iter()
            .rev()
            .copied()
            .find(|&popover| popover != element && self.node_inside(element, popover))
    }

    fn queue_dialog_toggle(
        &mut self,
        element: NodeSlot,
        mut old_state: &'static str,
        new_state: &'static str,
        source: Option<NodeSlot>,
    ) {
        if let Some(tracker) = self
            .dialog_host
            .records
            .get(&element)
            .and_then(|record| record.toggle)
        {
            old_state = tracker.old_state;
            self.dialog_host.cancelled.insert(tracker.task);
            self.record_mut(element).toggle = None;
        }
        let id = self.dialog_host.next_task;
        self.dialog_host.next_task = id.saturating_add(1);
        self.dialog_host.tasks.push_back(DialogTask::Toggle {
            id,
            element,
            old_state,
            new_state,
            source,
        });
        self.record_mut(element).toggle = Some(ToggleTracker {
            task: id,
            old_state,
        });
    }

    fn fire_dialog(
        &mut self,
        element: NodeSlot,
        name: &'static str,
        cancelable: bool,
        old_state: Option<&'static str>,
        new_state: Option<&'static str>,
        source: Option<NodeSlot>,
    ) -> Result<bool, DomError> {
        let outcome = self.dispatch(
            element,
            name,
            EventInit {
                bubbles: false,
                cancelable,
                composed: false,
            },
        )?;
        self.dialog_host.events.push(DialogEvent {
            element,
            name,
            old_state,
            new_state,
            source,
            cancelable,
            default_prevented: outcome.default_prevented,
        });
        Ok(outcome.default_prevented)
    }

    pub(crate) fn preorder(&self, root: NodeSlot) -> Vec<NodeSlot> {
        let mut ordered = Vec::new();
        let mut stack = vec![root];
        let limit = self.columns.kind.len().saturating_add(1);
        while let Some(node) = stack.pop() {
            if ordered.len() > limit {
                break;
            }
            ordered.push(node);
            let mut children = self.children(node);
            if let Ok(index) = self.must(node)
                && let Some(shadow) = self.attached_shadow(index)
            {
                children.insert(0, shadow);
            }
            children.reverse();
            stack.extend(children);
        }
        ordered
    }

    pub(crate) fn node_inside(&self, node: NodeSlot, root: NodeSlot) -> bool {
        if node == root {
            return true;
        }
        let mut current = self.parent(node).ok().flatten();
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(next) = current else {
                return false;
            };
            if next == root {
                return true;
            }
            current = self.parent(next).ok().flatten();
        }
        false
    }

    fn is_modal(&self, dialog: NodeSlot) -> bool {
        self.dialog_host
            .records
            .get(&dialog)
            .is_some_and(|record| record.modal)
    }

    fn record_mut(&mut self, dialog: NodeSlot) -> &mut DialogRecord {
        self.dialog_host.records.entry(dialog).or_default()
    }

    fn require_dialog(&self, dialog: NodeSlot) -> Result<(), DomError> {
        if self.is_html_dialog(dialog)? {
            Ok(())
        } else {
            Err(DomError::TypeMismatch)
        }
    }

    fn is_html_dialog(&self, node: NodeSlot) -> Result<bool, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.kind[index] == NodeKind::Element
            && self.columns.namespace[index] == Some(ae_html::Namespace::Html)
            && self.columns.local_name[index].as_deref() == Some("dialog"))
    }

    fn has_attribute(&self, element: NodeSlot, name: &str) -> Result<bool, DomError> {
        Ok(self.attribute(element, name)?.is_some())
    }
}
