//! HTML form control state and the form data set.
//!
//! Spec: WHATWG HTML "construct the entry list". Controls are `input`,
//! `textarea`, `button`, and `select`. The first read copies content attributes
//! into IDL state; later writes stay on that state. Shadow-tree association,
//! constraint validation, and datalist are absent. An image submitter is
//! [`crate::DomError::NotSupported`] rather than a fabricated coordinate pair.
//! A customizable select uses this popup state machine. Its `appearance` comes
//! from style, which this lane does not own.

use std::collections::{HashMap, HashSet};

use ae_base::NodeSlot;
use ae_html::Namespace;

use crate::DomError;
use crate::document::{Document, NodeKind};
use crate::editing::preorder;

/// One name/value pair in a form data set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEntry {
    /// The control's `name`.
    pub name: String,
    /// The submitted value.
    pub value: String,
}

/// Whether a select popup is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectPhase {
    /// The popup is closed. Commit and highlight are rejected.
    #[default]
    Closed,
    /// The popup is open.
    Open,
}

/// Popup snapshot. Highlight is an enabled option, or `None` when there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectPopup {
    /// Open or closed.
    pub phase: SelectPhase,
    /// Enabled option under the cursor.
    pub highlighted: Option<NodeSlot>,
    /// Stored customizable-select flag. Style does not read it.
    pub customizable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct SelectState {
    chosen: Option<Vec<NodeSlot>>,
    phase: SelectPhase,
    highlighted: Option<NodeSlot>,
    customizable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Control {
    value: String,
    checked: bool,
    disabled: bool,
    select: Option<SelectState>,
}

/// IDL state for form controls, keyed by live [`NodeSlot`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Controls {
    entries: HashMap<NodeSlot, Control>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlKind {
    Input(InputKind),
    TextArea,
    Button(ButtonKind),
    Select,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputKind {
    Checkable { radio: bool },
    Submit,
    Image,
    Ignored,
    Value,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonKind {
    Submit,
    Reset,
    Button,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HighlightDir {
    Next,
    Previous,
}

impl Document {
    /// Sets the IDL value. A file input accepts only `""`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a control, and
    /// [`DomError::NotSupported`] when a file input is given a non-empty value.
    pub fn set_control_value(&mut self, node: NodeSlot, value: &str) -> Result<(), DomError> {
        self.ensure(node)?;
        match self.control_kind(node)? {
            ControlKind::Select => self.set_select_value(node, value),
            ControlKind::TextArea => self.set_stored_value(node, newline_normalize(value)),
            ControlKind::Input(InputKind::File) if !value.is_empty() => Err(DomError::NotSupported),
            ControlKind::Input(InputKind::File) => self.set_stored_value(node, String::new()),
            ControlKind::Input(_) | ControlKind::Button(_) => {
                self.set_stored_value(node, value.to_owned())
            }
        }
    }

    /// IDL value. A select reports the first resolved option, or `""`.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a control.
    pub fn control_value(&mut self, node: NodeSlot) -> Result<String, DomError> {
        self.ensure(node)?;
        if self.is_html(node, "select")? {
            let selected = self.selected_options(node)?;
            let Some(option) = selected.first().copied() else {
                return Ok(String::new());
            };
            return self.option_value(option);
        }
        self.stored_value(node)
    }

    /// Sets IDL checkedness. Checking a named radio clears the rest of its group.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a checkbox or radio.
    pub fn set_checked(&mut self, node: NodeSlot, checked: bool) -> Result<(), DomError> {
        self.ensure(node)?;
        let ControlKind::Input(InputKind::Checkable { radio }) = self.control_kind(node)? else {
            return Err(DomError::TypeMismatch);
        };
        if checked && radio {
            self.uncheck_radio_peers(node)?;
        }
        self.set_stored_checked(node, checked)
    }

    /// IDL checkedness of a checkbox or radio.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not checkable.
    pub fn is_checked(&mut self, node: NodeSlot) -> Result<bool, DomError> {
        self.ensure(node)?;
        if !matches!(
            self.control_kind(node)?,
            ControlKind::Input(InputKind::Checkable { .. })
        ) {
            return Err(DomError::TypeMismatch);
        }
        self.stored_checked(node)
    }

    /// Sets the control's own disabled flag. Fieldset disabling is separate.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a control.
    pub fn set_disabled(&mut self, node: NodeSlot, disabled: bool) -> Result<(), DomError> {
        self.ensure(node)?;
        let entry = self
            .controls
            .entries
            .get_mut(&node)
            .ok_or(DomError::InvalidNode)?;
        entry.disabled = disabled;
        Ok(())
    }

    /// The control's own disabled flag.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not a control.
    pub fn is_disabled(&mut self, node: NodeSlot) -> Result<bool, DomError> {
        self.ensure(node)?;
        self.controls
            .entries
            .get(&node)
            .map(|entry| entry.disabled)
            .ok_or(DomError::InvalidNode)
    }

    /// Records that `select` is a customizable select. The popup machine is the same.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `select` is not a `select`.
    pub fn set_customizable_select(
        &mut self,
        select: NodeSlot,
        customizable: bool,
    ) -> Result<(), DomError> {
        self.ensure_select(select)?;
        self.select_mut(select, |state| state.customizable = customizable)
    }

    /// Popup phase, highlight, and customizable flag.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `select` is not a `select`.
    pub fn select_popup(&mut self, select: NodeSlot) -> Result<SelectPopup, DomError> {
        self.ensure_select(select)?;
        let state = self.select_ref(select)?;
        Ok(SelectPopup {
            phase: state.phase,
            highlighted: state.highlighted,
            customizable: state.customizable,
        })
    }

    /// Opens the popup and highlights the resolved selection, else the first enabled option.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `select` is not a `select`.
    pub fn open_select(&mut self, select: NodeSlot) -> Result<(), DomError> {
        self.ensure_select(select)?;
        let selected = self.selected_options(select)?;
        let highlighted = if let Some(option) = selected.first().copied() {
            Some(option)
        } else {
            self.enabled_options(select)?.first().copied()
        };
        self.select_mut(select, |state| {
            state.phase = SelectPhase::Open;
            state.highlighted = highlighted;
        })
    }

    /// Closes the popup and keeps the selection.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `select` is not a `select`.
    pub fn close_select(&mut self, select: NodeSlot) -> Result<(), DomError> {
        self.ensure_select(select)?;
        self.select_mut(select, |state| state.phase = SelectPhase::Closed)
    }

    /// Moves the highlight to the next enabled option. Stays on the last.
    ///
    /// # Errors
    /// Returns [`DomError::NotSupported`] when the popup is closed, or
    /// [`DomError::TypeMismatch`] when `select` is not a `select`.
    pub fn highlight_select_next(&mut self, select: NodeSlot) -> Result<(), DomError> {
        self.move_highlight(select, HighlightDir::Next)
    }

    /// Moves the highlight to the previous enabled option. Stays on the first.
    ///
    /// # Errors
    /// Returns [`DomError::NotSupported`] when the popup is closed, or
    /// [`DomError::TypeMismatch`] when `select` is not a `select`.
    pub fn highlight_select_previous(&mut self, select: NodeSlot) -> Result<(), DomError> {
        self.move_highlight(select, HighlightDir::Previous)
    }

    /// Single select: choose the highlight and close. Multiple: toggle it and stay open.
    ///
    /// # Errors
    /// Returns [`DomError::NotSupported`] when the popup is closed, or
    /// [`DomError::TypeMismatch`] when `select` is not a `select`.
    pub fn commit_select(&mut self, select: NodeSlot) -> Result<(), DomError> {
        self.ensure_select(select)?;
        if self.select_ref(select)?.phase != SelectPhase::Open {
            return Err(DomError::NotSupported);
        }
        let highlighted = self.select_ref(select)?.highlighted;
        let multiple = self.attribute(select, "multiple")?.is_some();
        let Some(option) = highlighted else {
            return self.finish_empty_commit(select, multiple);
        };
        if !self.enabled_options(select)?.contains(&option) {
            return self.finish_empty_commit(select, multiple);
        }
        if multiple {
            return self.toggle_chosen(select, option);
        }
        self.select_mut(select, |state| {
            state.chosen = Some(vec![option]);
            state.phase = SelectPhase::Closed;
        })
    }

    /// Builds the form data set for `form`.
    ///
    /// `submitter` must be a submit button or submit input owned by `form`.
    /// An image input fails before the owner check.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `form` is not a form or the
    /// submitter cannot submit, [`DomError::NotFound`] when the submitter belongs
    /// to another form, and [`DomError::NotSupported`] for an image submitter or
    /// a barred submitter.
    pub fn submit_form(
        &mut self,
        form: NodeSlot,
        submitter: Option<NodeSlot>,
    ) -> Result<Vec<FormEntry>, DomError> {
        if !self.is_html(form, "form")? {
            return Err(DomError::TypeMismatch);
        }
        if let Some(submitter) = submitter {
            self.reject_submitter(form, submitter)?;
        }
        let winners = self.radio_winners(form)?;
        let nodes = preorder(self, self.root())?;
        let mut entries = Vec::new();
        for node in nodes {
            if !self.is_control(node)? || self.form_owner(node)? != Some(form) {
                continue;
            }
            self.ensure(node)?;
            if !self.is_successful(node, submitter, &winners)? {
                continue;
            }
            let Some(name) = self.owned_name(node)? else {
                continue;
            };
            for value in self.entry_values(node)? {
                entries.push(FormEntry {
                    name: name.clone(),
                    value,
                });
            }
        }
        Ok(entries)
    }
}

impl Document {
    fn ensure(&mut self, node: NodeSlot) -> Result<(), DomError> {
        if self.controls.entries.contains_key(&node) {
            self.control_kind(node)?;
            return Ok(());
        }
        let snapshot = self.snapshot(node)?;
        self.controls.entries.insert(node, snapshot);
        Ok(())
    }

    fn ensure_select(&mut self, select: NodeSlot) -> Result<(), DomError> {
        self.ensure(select)?;
        if !self.is_html(select, "select")? {
            return Err(DomError::TypeMismatch);
        }
        Ok(())
    }

    fn snapshot(&self, node: NodeSlot) -> Result<Control, DomError> {
        let disabled = self.attribute(node, "disabled")?.is_some();
        match self.control_kind(node)? {
            ControlKind::Select => Ok(Control {
                value: String::new(),
                checked: false,
                disabled,
                select: Some(SelectState::default()),
            }),
            ControlKind::TextArea => Ok(Control {
                value: newline_normalize(&self.descendant_text(node)?),
                checked: false,
                disabled,
                select: None,
            }),
            ControlKind::Button(_) => Ok(Control {
                value: self.attribute(node, "value")?.unwrap_or("").to_owned(),
                checked: false,
                disabled,
                select: None,
            }),
            ControlKind::Input(kind) => Ok(Control {
                value: self.input_snapshot_value(node, kind)?,
                checked: matches!(kind, InputKind::Checkable { .. })
                    && self.attribute(node, "checked")?.is_some(),
                disabled,
                select: None,
            }),
        }
    }

    fn input_snapshot_value(&self, node: NodeSlot, kind: InputKind) -> Result<String, DomError> {
        if matches!(kind, InputKind::File) {
            return Ok(String::new());
        }
        match self.attribute(node, "value")? {
            Some(value) => Ok(value.to_owned()),
            None if matches!(kind, InputKind::Checkable { .. }) => Ok(String::from("on")),
            None => Ok(String::new()),
        }
    }

    fn set_select_value(&mut self, select: NodeSlot, value: &str) -> Result<(), DomError> {
        self.ensure_select(select)?;
        let multiple = self.attribute(select, "multiple")?.is_some();
        let mut matched = Vec::new();
        for option in self.enabled_options(select)? {
            if self.option_value(option)? == value {
                matched.push(option);
                if !multiple {
                    break;
                }
            }
        }
        self.select_mut(select, |state| state.chosen = Some(matched))
    }

    fn uncheck_radio_peers(&mut self, node: NodeSlot) -> Result<(), DomError> {
        let name = match self.attribute(node, "name")? {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ => return Ok(()),
        };
        let owner = self.form_owner(node)?;
        let mut peers = Vec::new();
        for candidate in preorder(self, self.root())? {
            if candidate == node || !self.is_radio(candidate, &name, owner)? {
                continue;
            }
            peers.push(candidate);
        }
        for peer in peers {
            self.ensure(peer)?;
            self.set_stored_checked(peer, false)?;
        }
        Ok(())
    }

    fn is_radio(
        &self,
        node: NodeSlot,
        name: &str,
        owner: Option<NodeSlot>,
    ) -> Result<bool, DomError> {
        if !self.is_html(node, "input")? {
            return Ok(false);
        }
        let ControlKind::Input(InputKind::Checkable { radio: true }) = self.control_kind(node)?
        else {
            return Ok(false);
        };
        Ok(self.attribute(node, "name")? == Some(name) && self.form_owner(node)? == owner)
    }

    fn move_highlight(
        &mut self,
        select: NodeSlot,
        direction: HighlightDir,
    ) -> Result<(), DomError> {
        self.ensure_select(select)?;
        if self.select_ref(select)?.phase != SelectPhase::Open {
            return Err(DomError::NotSupported);
        }
        let current = self.select_ref(select)?.highlighted;
        let enabled = self.enabled_options(select)?;
        let highlighted = match direction {
            HighlightDir::Next => step_next(&enabled, current),
            HighlightDir::Previous => step_previous(&enabled, current),
        };
        self.select_mut(select, |state| state.highlighted = highlighted)
    }

    fn finish_empty_commit(&mut self, select: NodeSlot, multiple: bool) -> Result<(), DomError> {
        if multiple {
            return Ok(());
        }
        self.select_mut(select, |state| state.phase = SelectPhase::Closed)
    }

    fn toggle_chosen(&mut self, select: NodeSlot, option: NodeSlot) -> Result<(), DomError> {
        let mut chosen = self.selected_options(select)?;
        if let Some(index) = chosen.iter().position(|slot| *slot == option) {
            chosen.remove(index);
        } else {
            chosen.push(option);
        }
        let order = self.enabled_options(select)?;
        let chosen = order
            .into_iter()
            .filter(|slot| chosen.contains(slot))
            .collect::<Vec<_>>();
        self.select_mut(select, |state| {
            state.chosen = Some(chosen);
            state.phase = SelectPhase::Open;
        })
    }

    fn reject_submitter(&mut self, form: NodeSlot, submitter: NodeSlot) -> Result<(), DomError> {
        self.ensure(submitter)?;
        if matches!(
            self.control_kind(submitter)?,
            ControlKind::Input(InputKind::Image)
        ) {
            return Err(DomError::NotSupported);
        }
        if self.form_owner(submitter)? != Some(form) {
            return Err(DomError::NotFound);
        }
        let submits = matches!(
            self.control_kind(submitter)?,
            ControlKind::Button(ButtonKind::Submit) | ControlKind::Input(InputKind::Submit)
        );
        if !submits {
            return Err(DomError::TypeMismatch);
        }
        if self.effectively_disabled(submitter)? {
            return Err(DomError::NotSupported);
        }
        Ok(())
    }

    fn radio_winners(&mut self, form: NodeSlot) -> Result<HashSet<NodeSlot>, DomError> {
        let mut last = HashMap::<String, NodeSlot>::new();
        for node in preorder(self, self.root())? {
            if !self.is_html(node, "input")? {
                continue;
            }
            let ControlKind::Input(InputKind::Checkable { radio: true }) =
                self.control_kind(node)?
            else {
                continue;
            };
            if self.form_owner(node)? != Some(form) {
                continue;
            }
            let Some(name) = self.owned_name(node)? else {
                continue;
            };
            self.ensure(node)?;
            if self.stored_checked(node)? {
                last.insert(name, node);
            }
        }
        Ok(last.into_values().collect())
    }

    fn is_successful(
        &self,
        node: NodeSlot,
        submitter: Option<NodeSlot>,
        winners: &HashSet<NodeSlot>,
    ) -> Result<bool, DomError> {
        if self.effectively_disabled(node)? || self.owned_name(node)?.is_none() {
            return Ok(false);
        }
        match self.control_kind(node)? {
            ControlKind::TextArea
            | ControlKind::Select
            | ControlKind::Input(InputKind::Value | InputKind::File) => Ok(true),
            ControlKind::Button(ButtonKind::Submit)
            | ControlKind::Input(InputKind::Submit | InputKind::Image) => {
                Ok(Some(node) == submitter)
            }
            ControlKind::Button(_) | ControlKind::Input(InputKind::Ignored) => Ok(false),
            ControlKind::Input(InputKind::Checkable { radio: false }) => self.stored_checked(node),
            ControlKind::Input(InputKind::Checkable { radio: true }) => Ok(winners.contains(&node)),
        }
    }

    fn entry_values(&self, node: NodeSlot) -> Result<Vec<String>, DomError> {
        if self.is_html(node, "select")? {
            let selected = self.selected_options(node)?;
            let mut values = Vec::with_capacity(selected.len());
            for option in selected {
                values.push(self.option_value(option)?);
            }
            return Ok(values);
        }
        if matches!(
            self.control_kind(node)?,
            ControlKind::Input(InputKind::File)
        ) {
            return Ok(vec![String::new()]);
        }
        Ok(vec![self.stored_value(node)?])
    }

    fn selected_options(&self, select: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let enabled = self.enabled_options(select)?;
        if let Some(chosen) = self.select_ref(select)?.chosen.clone() {
            let picked: HashSet<NodeSlot> = chosen.into_iter().collect();
            return Ok(enabled
                .into_iter()
                .filter(|slot| picked.contains(slot))
                .collect());
        }
        let marked = marked_options(self, &enabled)?;
        if self.attribute(select, "multiple")?.is_some() {
            return Ok(marked);
        }
        if let Some(last) = marked.last().copied() {
            return Ok(vec![last]);
        }
        Ok(enabled.first().copied().into_iter().collect())
    }

    fn enabled_options(&self, select: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let mut enabled = Vec::new();
        for option in self.options(select)? {
            if self.option_enabled(option)? {
                enabled.push(option);
            }
        }
        Ok(enabled)
    }

    fn options(&self, select: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let mut found = Vec::new();
        let mut stack = self.children(select);
        stack.reverse();
        let mut seen = HashSet::new();
        let limit = self.columns.kind.len().saturating_add(1);
        while let Some(node) = stack.pop() {
            if !seen.insert(node) || seen.len() > limit || self.is_html(node, "select")? {
                continue;
            }
            if self.is_html(node, "option")? {
                found.push(node);
                continue;
            }
            let mut kids = self.children(node);
            kids.reverse();
            stack.extend(kids);
        }
        Ok(found)
    }

    fn option_enabled(&self, option: NodeSlot) -> Result<bool, DomError> {
        if self.attribute(option, "disabled")?.is_some() {
            return Ok(false);
        }
        if let Some(parent) = self.parent(option)?
            && self.is_html(parent, "optgroup")?
            && self.attribute(parent, "disabled")?.is_some()
        {
            return Ok(false);
        }
        Ok(true)
    }

    fn option_value(&self, option: NodeSlot) -> Result<String, DomError> {
        if let Some(value) = self.attribute(option, "value")? {
            return Ok(value.to_owned());
        }
        Ok(trim_ascii_ws(&self.descendant_text(option)?).to_owned())
    }

    fn form_owner(&self, control: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        if let Some(id) = self.attribute(control, "form")? {
            let Some(candidate) = self.element_by_id(id)? else {
                return Ok(None);
            };
            if self.is_html(candidate, "form")? {
                return Ok(Some(candidate));
            }
            return Ok(None);
        }
        let mut current = self.parent(control)?;
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(node) = current else {
                return Ok(None);
            };
            if self.is_html(node, "form")? {
                return Ok(Some(node));
            }
            current = self.parent(node)?;
        }
        Err(DomError::InvalidNode)
    }

    fn element_by_id(&self, id: &str) -> Result<Option<NodeSlot>, DomError> {
        if id.is_empty() {
            return Ok(None);
        }
        for node in preorder(self, self.root())? {
            let index = self.must(node)?;
            if self.columns.kind[index] != NodeKind::Element {
                continue;
            }
            if self.attribute(node, "id")? == Some(id) {
                return Ok(Some(node));
            }
        }
        Ok(None)
    }

    fn effectively_disabled(&self, control: NodeSlot) -> Result<bool, DomError> {
        if self
            .controls
            .entries
            .get(&control)
            .is_some_and(|entry| entry.disabled)
        {
            return Ok(true);
        }
        self.barred_by_fieldset(control)
    }

    fn barred_by_fieldset(&self, control: NodeSlot) -> Result<bool, DomError> {
        let mut current = self.parent(control)?;
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(ancestor) = current else {
                return Ok(false);
            };
            if self.is_html(ancestor, "fieldset")?
                && self.attribute(ancestor, "disabled")?.is_some()
                && !self.in_first_legend(ancestor, control)?
            {
                return Ok(true);
            }
            current = self.parent(ancestor)?;
        }
        Err(DomError::InvalidNode)
    }

    fn in_first_legend(&self, fieldset: NodeSlot, control: NodeSlot) -> Result<bool, DomError> {
        let Some(legend) = self.first_legend(fieldset)? else {
            return Ok(false);
        };
        light_descendant_or_self(self, legend, control)
    }

    fn first_legend(&self, fieldset: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        for child in self.children(fieldset) {
            if self.is_html(child, "legend")? {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    fn descendant_text(&self, root: NodeSlot) -> Result<String, DomError> {
        let mut text = String::new();
        let mut stack = self.children(root);
        stack.reverse();
        let mut seen = HashSet::new();
        let limit = self.columns.kind.len().saturating_add(1);
        while let Some(node) = stack.pop() {
            if !seen.insert(node) || seen.len() > limit || self.is_html(node, "select")? {
                continue;
            }
            let index = self.must(node)?;
            if self.columns.kind[index] == NodeKind::Text {
                if let Some(data) = self.columns.text[index].as_deref() {
                    text.push_str(data);
                }
                continue;
            }
            let mut kids = self.children(node);
            kids.reverse();
            stack.extend(kids);
        }
        Ok(text)
    }

    fn control_kind(&self, node: NodeSlot) -> Result<ControlKind, DomError> {
        if self.is_html(node, "textarea")? {
            return Ok(ControlKind::TextArea);
        }
        if self.is_html(node, "select")? {
            return Ok(ControlKind::Select);
        }
        if self.is_html(node, "button")? {
            return Ok(ControlKind::Button(self.button_kind(node)?));
        }
        if self.is_html(node, "input")? {
            return Ok(ControlKind::Input(self.input_kind(node)?));
        }
        Err(DomError::TypeMismatch)
    }

    fn input_kind(&self, node: NodeSlot) -> Result<InputKind, DomError> {
        let kind = self
            .attribute(node, "type")?
            .unwrap_or("")
            .to_ascii_lowercase();
        Ok(match kind.as_str() {
            "checkbox" => InputKind::Checkable { radio: false },
            "radio" => InputKind::Checkable { radio: true },
            "submit" => InputKind::Submit,
            "image" => InputKind::Image,
            "button" | "reset" => InputKind::Ignored,
            "file" => InputKind::File,
            _ => InputKind::Value,
        })
    }

    fn button_kind(&self, node: NodeSlot) -> Result<ButtonKind, DomError> {
        let kind = self
            .attribute(node, "type")?
            .unwrap_or("")
            .to_ascii_lowercase();
        Ok(match kind.as_str() {
            "button" => ButtonKind::Button,
            "reset" => ButtonKind::Reset,
            _ => ButtonKind::Submit,
        })
    }

    fn is_control(&self, node: NodeSlot) -> Result<bool, DomError> {
        Ok(self.is_html(node, "input")?
            || self.is_html(node, "textarea")?
            || self.is_html(node, "button")?
            || self.is_html(node, "select")?)
    }

    fn is_html(&self, node: NodeSlot, name: &str) -> Result<bool, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.kind[index] == NodeKind::Element
            && self.columns.namespace[index] == Some(Namespace::Html)
            && self.columns.local_name[index].as_deref() == Some(name))
    }

    fn owned_name(&self, node: NodeSlot) -> Result<Option<String>, DomError> {
        match self.attribute(node, "name")? {
            Some(name) if !name.is_empty() => Ok(Some(name.to_owned())),
            _ => Ok(None),
        }
    }

    fn stored_value(&self, node: NodeSlot) -> Result<String, DomError> {
        self.controls
            .entries
            .get(&node)
            .map(|entry| entry.value.clone())
            .ok_or(DomError::InvalidNode)
    }

    fn set_stored_value(&mut self, node: NodeSlot, value: String) -> Result<(), DomError> {
        let entry = self
            .controls
            .entries
            .get_mut(&node)
            .ok_or(DomError::InvalidNode)?;
        entry.value = value;
        Ok(())
    }

    fn stored_checked(&self, node: NodeSlot) -> Result<bool, DomError> {
        self.controls
            .entries
            .get(&node)
            .map(|entry| entry.checked)
            .ok_or(DomError::InvalidNode)
    }

    fn set_stored_checked(&mut self, node: NodeSlot, checked: bool) -> Result<(), DomError> {
        let entry = self
            .controls
            .entries
            .get_mut(&node)
            .ok_or(DomError::InvalidNode)?;
        entry.checked = checked;
        Ok(())
    }

    fn select_ref(&self, select: NodeSlot) -> Result<&SelectState, DomError> {
        self.controls
            .entries
            .get(&select)
            .ok_or(DomError::InvalidNode)?
            .select
            .as_ref()
            .ok_or(DomError::TypeMismatch)
    }

    fn select_mut<T>(
        &mut self,
        select: NodeSlot,
        update: impl FnOnce(&mut SelectState) -> T,
    ) -> Result<T, DomError> {
        let state = self
            .controls
            .entries
            .get_mut(&select)
            .ok_or(DomError::InvalidNode)?
            .select
            .as_mut()
            .ok_or(DomError::TypeMismatch)?;
        Ok(update(state))
    }
}

fn marked_options(document: &Document, enabled: &[NodeSlot]) -> Result<Vec<NodeSlot>, DomError> {
    let mut marked = Vec::new();
    for option in enabled {
        if document.attribute(*option, "selected")?.is_some() {
            marked.push(*option);
        }
    }
    Ok(marked)
}

fn light_descendant_or_self(
    document: &Document,
    ancestor: NodeSlot,
    mut node: NodeSlot,
) -> Result<bool, DomError> {
    let limit = document.columns.kind.len().saturating_add(1);
    for _ in 0..limit {
        if node == ancestor {
            return Ok(true);
        }
        let index = document.must(node)?;
        let Some(parent) = document.columns.parent[index] else {
            return Ok(false);
        };
        node = parent;
    }
    Err(DomError::InvalidNode)
}

fn step_next(enabled: &[NodeSlot], current: Option<NodeSlot>) -> Option<NodeSlot> {
    let Some(current) = current else {
        return enabled.first().copied();
    };
    let Some(index) = enabled.iter().position(|slot| *slot == current) else {
        return enabled.first().copied();
    };
    enabled
        .get(index.saturating_add(1))
        .copied()
        .or(Some(current))
}

fn step_previous(enabled: &[NodeSlot], current: Option<NodeSlot>) -> Option<NodeSlot> {
    let Some(current) = current else {
        return enabled.last().copied();
    };
    let Some(index) = enabled.iter().position(|slot| *slot == current) else {
        return enabled.last().copied();
    };
    if index == 0 {
        return Some(current);
    }
    enabled.get(index - 1).copied()
}

fn newline_normalize(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '\r' {
            normalized.push(character);
            continue;
        }
        normalized.push('\n');
        if characters.peek() == Some(&'\n') {
            characters.next();
        }
    }
    normalized
}

fn trim_ascii_ws(value: &str) -> &str {
    value.trim_matches(|character: char| matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{000c}'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, value: &str) -> FormEntry {
        FormEntry {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn option(document: &mut Document, value: &str, disabled: bool) -> Result<NodeSlot, DomError> {
        let option = document.create_element("option")?;
        document.set_attribute(option, "value", value)?;
        if disabled {
            document.set_attribute(option, "disabled", "")?;
        }
        Ok(option)
    }

    #[test]
    fn submit_builds_the_entry_list() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let form = document.create_element("form")?;
        let text = document.create_element("input")?;
        document.set_attribute(text, "type", "bogus")?;
        document.set_attribute(text, "name", "q")?;
        document.set_attribute(text, "value", "old")?;
        let file = document.create_element("input")?;
        document.set_attribute(file, "type", "file")?;
        document.set_attribute(file, "name", "f")?;
        let check = document.create_element("input")?;
        document.set_attribute(check, "type", "checkbox")?;
        document.set_attribute(check, "name", "c")?;
        let fieldset = document.create_element("fieldset")?;
        document.set_attribute(fieldset, "disabled", "")?;
        let legend = document.create_element("legend")?;
        let inside = document.create_element("input")?;
        document.set_attribute(inside, "name", "a")?;
        document.set_attribute(inside, "value", "leg")?;
        let outside = document.create_element("input")?;
        document.set_attribute(outside, "name", "b")?;
        document.set_attribute(outside, "value", "out")?;
        let button = document.create_element("button")?;
        document.set_attribute(button, "name", "go")?;
        document.set_attribute(button, "value", "yes")?;
        let area = document.create_element("textarea")?;
        document.set_attribute(area, "name", "t")?;
        let newlines = document.create_text("a\r\nb")?;
        document.append_child(area, newlines)?;
        document.append_child(legend, inside)?;
        document.append_child(fieldset, legend)?;
        document.append_child(fieldset, outside)?;
        document.append_child(form, text)?;
        document.append_child(form, file)?;
        document.append_child(form, check)?;
        document.append_child(form, fieldset)?;
        document.append_child(form, area)?;
        document.append_child(form, button)?;
        document.append_child(document.root(), form)?;

        assert_eq!(document.control_value(text)?, "old");
        document.set_attribute(text, "value", "attr")?;
        assert_eq!(document.control_value(text)?, "old");
        document.set_control_value(text, "new")?;
        assert_eq!(document.attribute(text, "value")?, Some("attr"));
        assert_eq!(document.control_value(area)?, "a\nb");
        assert_eq!(document.is_checked(text), Err(DomError::TypeMismatch));
        assert_eq!(
            document.set_control_value(file, "secret"),
            Err(DomError::NotSupported)
        );

        let entries = document.submit_form(form, Some(button))?;
        assert_eq!(
            entries,
            vec![
                entry("q", "new"),
                entry("f", ""),
                entry("a", "leg"),
                entry("t", "a\nb"),
                entry("go", "yes"),
            ]
        );
        assert!(
            document
                .submit_form(form, None)?
                .iter()
                .all(|item| item.name != "go")
        );
        document.set_checked(check, true)?;
        assert_eq!(document.control_value(check)?, "on");
        assert!(
            document
                .submit_form(form, None)?
                .iter()
                .any(|item| { item.name == "c" && item.value == "on" })
        );
        document.set_disabled(text, true)?;
        assert!(document.is_disabled(text)?);
        assert!(
            document
                .submit_form(form, None)?
                .iter()
                .all(|item| item.name != "q")
        );
        Ok(())
    }

    #[test]
    fn submitter_must_be_an_enabled_submit_control() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let form = document.create_element("form")?;
        let button = document.create_element("button")?;
        document.set_attribute(button, "name", "go")?;
        let reset = document.create_element("button")?;
        document.set_attribute(reset, "type", "reset")?;
        document.append_child(form, button)?;
        document.append_child(form, reset)?;
        document.append_child(document.root(), form)?;
        assert_eq!(
            document.submit_form(form, Some(reset)),
            Err(DomError::TypeMismatch)
        );
        let image = document.create_element("input")?;
        document.set_attribute(image, "type", "image")?;
        assert_eq!(
            document.submit_form(form, Some(image)),
            Err(DomError::NotSupported)
        );
        document.set_disabled(button, true)?;
        assert_eq!(
            document.submit_form(form, Some(button)),
            Err(DomError::NotSupported)
        );
        Ok(())
    }

    #[test]
    fn form_attribute_overrides_the_ancestor() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let form = document.create_element("form")?;
        document.set_attribute(form, "id", "f")?;
        let other = document.create_element("form")?;
        let input = document.create_element("input")?;
        document.set_attribute(input, "form", "f")?;
        document.set_attribute(input, "name", "q")?;
        document.set_attribute(input, "value", "1")?;
        document.append_child(other, input)?;
        document.append_child(div, form)?;
        document.append_child(div, other)?;
        document.append_child(document.root(), div)?;
        assert_eq!(document.submit_form(form, None)?, vec![entry("q", "1")]);
        assert_eq!(document.submit_form(other, None)?, Vec::new());
        document.set_attribute(input, "form", "")?;
        assert_eq!(document.submit_form(form, None)?, Vec::new());
        assert_eq!(document.submit_form(other, None)?, Vec::new());
        Ok(())
    }

    #[test]
    fn radio_group_keeps_the_last_checked_control() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let form = document.create_element("form")?;
        let first = document.create_element("input")?;
        document.set_attribute(first, "type", "radio")?;
        document.set_attribute(first, "name", "g")?;
        document.set_attribute(first, "value", "a")?;
        document.set_attribute(first, "checked", "")?;
        let second = document.create_element("input")?;
        document.set_attribute(second, "type", "radio")?;
        document.set_attribute(second, "name", "g")?;
        document.set_attribute(second, "value", "b")?;
        document.set_attribute(second, "checked", "")?;
        document.append_child(form, first)?;
        document.append_child(form, second)?;
        document.append_child(document.root(), form)?;
        assert_eq!(document.submit_form(form, None)?, vec![entry("g", "b")]);
        document.set_checked(first, true)?;
        assert!(document.is_checked(first)?);
        assert!(!document.is_checked(second)?);
        assert_eq!(document.submit_form(form, None)?, vec![entry("g", "a")]);
        Ok(())
    }

    #[test]
    fn select_uses_enabled_options_and_the_popup() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let form = document.create_element("form")?;
        let select = document.create_element("select")?;
        document.set_attribute(select, "name", "s")?;
        let blocked = option(&mut document, "no", true)?;
        document.set_attribute(blocked, "selected", "")?;
        let labeled = document.create_element("option")?;
        let label = document.create_text("  hi  ")?;
        document.append_child(labeled, label)?;
        let beta = option(&mut document, "b", false)?;
        let gamma = option(&mut document, "c", false)?;
        let group = document.create_element("optgroup")?;
        document.set_attribute(group, "disabled", "")?;
        let hidden = option(&mut document, "h", false)?;
        document.append_child(group, hidden)?;
        let nested = document.create_element("select")?;
        let nested_option = option(&mut document, "n", false)?;
        document.append_child(nested, nested_option)?;
        document.append_child(select, blocked)?;
        document.append_child(select, labeled)?;
        document.append_child(select, beta)?;
        document.append_child(select, gamma)?;
        document.append_child(select, group)?;
        document.append_child(select, nested)?;
        document.append_child(form, select)?;
        document.append_child(document.root(), form)?;

        assert_eq!(document.control_value(select)?, "hi");
        document.set_customizable_select(select, true)?;
        document.open_select(select)?;
        let popup = document.select_popup(select)?;
        assert_eq!(popup.phase, SelectPhase::Open);
        assert_eq!(popup.highlighted, Some(labeled));
        assert!(popup.customizable);
        document.highlight_select_next(select)?;
        assert_eq!(document.select_popup(select)?.highlighted, Some(beta));
        document.highlight_select_next(select)?;
        assert_eq!(document.select_popup(select)?.highlighted, Some(gamma));
        document.commit_select(select)?;
        assert_eq!(document.select_popup(select)?.phase, SelectPhase::Closed);
        assert_eq!(document.control_value(select)?, "c");
        assert_eq!(
            document.highlight_select_next(select),
            Err(DomError::NotSupported)
        );

        document.set_attribute(select, "multiple", "")?;
        document.open_select(select)?;
        document.highlight_select_previous(select)?;
        document.commit_select(select)?;
        assert_eq!(document.select_popup(select)?.phase, SelectPhase::Open);
        document.close_select(select)?;
        assert_eq!(
            document.submit_form(form, None)?,
            vec![entry("s", "b"), entry("s", "c")]
        );
        document.set_control_value(select, "missing")?;
        assert_eq!(document.control_value(select)?, "");
        assert_eq!(document.submit_form(form, None)?, Vec::new());
        Ok(())
    }
}
