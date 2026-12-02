//! Constraint-validation state and algorithms for HTML form controls.
//!
//! Spec: WHATWG HTML §4.10.21.1–§4.10.21.3 and §4.10.23.

use ae_base::NodeSlot;
use ae_html::forms::{
    InputType, InputValueMode, email_input_values, is_valid_email_address,
    is_valid_email_address_list, parse_floating_point_number, parse_nonnegative_integer,
};
use ae_regex::RegExp;
use ae_url::Url;

use crate::DomError;
use crate::document::Document;
use crate::editing::preorder;
use crate::types::EventInit;

use super::{ButtonKind, ControlFlags, ControlKind, InputKind};

/// The ten independent HTML validity flags, stored as one bitset.
///
/// Spec: WHATWG HTML §4.10.21.1 (`ValidityState`). The flags are orthogonal
/// rather than states of one state machine; the bitset keeps that exact
/// representation without duplicating ten machine words per snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValidityState(u16);

impl ValidityState {
    /// The control has no value but has a `required` constraint.
    pub const VALUE_MISSING: Self = Self(1 << 0);
    /// The value is not in the syntax required by `type`.
    pub const TYPE_MISMATCH: Self = Self(1 << 1);
    /// The value does not match `pattern`.
    pub const PATTERN_MISMATCH: Self = Self(1 << 2);
    /// The value is longer than the maximum allowed length.
    pub const TOO_LONG: Self = Self(1 << 3);
    /// The value is shorter than the minimum allowed length.
    pub const TOO_SHORT: Self = Self(1 << 4);
    /// The value is below `min`.
    pub const RANGE_UNDERFLOW: Self = Self(1 << 5);
    /// The value is above `max`.
    pub const RANGE_OVERFLOW: Self = Self(1 << 6);
    /// The value does not fit the step grid.
    pub const STEP_MISMATCH: Self = Self(1 << 7);
    /// The user agent is unable to convert input to a value.
    pub const BAD_INPUT: Self = Self(1 << 8);
    /// A custom error message is set.
    pub const CUSTOM_ERROR: Self = Self(1 << 9);

    /// Whether `flag` is set.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        self.0 & flag.0 != 0
    }

    /// The control has no value but has a `required` constraint.
    #[must_use]
    pub const fn value_missing(self) -> bool {
        self.contains(Self::VALUE_MISSING)
    }

    /// The value is not in the syntax required by `type`.
    #[must_use]
    pub const fn type_mismatch(self) -> bool {
        self.contains(Self::TYPE_MISMATCH)
    }

    /// The value does not match `pattern`.
    #[must_use]
    pub const fn pattern_mismatch(self) -> bool {
        self.contains(Self::PATTERN_MISMATCH)
    }

    /// The value is longer than the maximum allowed length.
    #[must_use]
    pub const fn too_long(self) -> bool {
        self.contains(Self::TOO_LONG)
    }

    /// The value is shorter than the minimum allowed length.
    #[must_use]
    pub const fn too_short(self) -> bool {
        self.contains(Self::TOO_SHORT)
    }

    /// The value is below `min`.
    #[must_use]
    pub const fn range_underflow(self) -> bool {
        self.contains(Self::RANGE_UNDERFLOW)
    }

    /// The value is above `max`.
    #[must_use]
    pub const fn range_overflow(self) -> bool {
        self.contains(Self::RANGE_OVERFLOW)
    }

    /// The value does not fit the step grid.
    #[must_use]
    pub const fn step_mismatch(self) -> bool {
        self.contains(Self::STEP_MISMATCH)
    }

    /// The user agent is unable to convert input to a value.
    #[must_use]
    pub const fn bad_input(self) -> bool {
        self.contains(Self::BAD_INPUT)
    }

    /// A custom error message is set.
    #[must_use]
    pub const fn custom_error(self) -> bool {
        self.contains(Self::CUSTOM_ERROR)
    }

    /// `ValidityState.valid`: all ten flags are false.
    #[must_use]
    pub const fn valid(self) -> bool {
        self.0 == 0
    }

    fn insert(&mut self, flag: Self) {
        self.0 |= flag.0;
    }
}

/// Result of `reportValidity`.
///
/// The DOM primitive cannot paint a browser validation bubble. It reports the
/// exact controls that remain unhandled after cancelable `invalid` events;
/// embedders use `report_to_user` and `unhandled` to perform that UI step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    /// Whether every candidate is valid.
    pub valid: bool,
    /// Candidates whose invalid events were not canceled.
    pub unhandled: Vec<NodeSlot>,
    /// Whether the user agent report-problems step should run.
    pub report_to_user: bool,
}

impl Document {
    /// Whether the control is a candidate for constraint validation.
    ///
    /// Spec: WHATWG HTML §4.10.21.2 (`willValidate`).
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn will_validate(&mut self, control: NodeSlot) -> Result<bool, DomError> {
        self.validation_candidate(control)
    }

    /// Computes all current validity flags.
    ///
    /// Spec: WHATWG HTML §4.10.21.1 and the per-control constraint clauses.
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn validity(&mut self, control: NodeSlot) -> Result<ValidityState, DomError> {
        self.ensure(control)?;
        let mut flags = ValidityState::default();
        if !self.validation_candidate(control)? {
            return Ok(flags);
        }
        if !self
            .controls
            .entries
            .get(&control)
            .is_none_or(|entry| entry.custom_validity.is_empty())
        {
            flags.insert(ValidityState::CUSTOM_ERROR);
        }
        if self.suffers_missing(control)? {
            flags.insert(ValidityState::VALUE_MISSING);
        }
        if self.is_html(control, "input")? {
            self.input_type_flags(control, &mut flags)?;
        }
        if self.suffers_length(control, true)? {
            flags.insert(ValidityState::TOO_LONG);
        }
        if self.suffers_length(control, false)? {
            flags.insert(ValidityState::TOO_SHORT);
        }
        self.range_flags(control, &mut flags)?;
        Ok(flags)
    }

    /// Sets or clears the control's custom validity message.
    ///
    /// Spec: WHATWG HTML §4.10.21.2 (`setCustomValidity`).
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn set_custom_validity(&mut self, control: NodeSlot, error: &str) -> Result<(), DomError> {
        self.validation_api_element(control)?;
        self.ensure(control)?;
        let entry = self
            .controls
            .entries
            .get_mut(&control)
            .ok_or(DomError::InvalidNode)?;
        error.clone_into(&mut entry.custom_validity);
        Ok(())
    }

    /// The control's validation message.
    ///
    /// Spec: WHATWG HTML §4.10.21.2. Custom errors return the exact custom
    /// message. This embedder-facing engine does not localize UA-generated
    /// messages, so non-custom failures return the empty string as the spec
    /// permits for user agents that do not use a message.
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn validation_message(&mut self, control: NodeSlot) -> Result<String, DomError> {
        self.validation_api_element(control)?;
        self.ensure(control)?;
        if !self.validation_candidate(control)? {
            return Ok(String::new());
        }
        let custom = self
            .controls
            .entries
            .get(&control)
            .map(|entry| entry.custom_validity.clone())
            .unwrap_or_default();
        if !custom.is_empty() {
            return Ok(custom);
        }
        Ok(String::new())
    }

    /// Runs `checkValidity` on one control or on every candidate owned by a form.
    ///
    /// Spec: WHATWG HTML §4.10.21.3, static validation. Cancelable, non-bubbling
    /// `invalid` events are fired for invalid controls; cancellation does not
    /// change the boolean result.
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn check_validity(&mut self, node: NodeSlot) -> Result<bool, DomError> {
        let controls = self.validation_controls(node)?;
        let mut valid = true;
        for control in controls {
            if self.validity(control)?.valid() {
                continue;
            }
            valid = false;
            let init = EventInit {
                bubbles: false,
                cancelable: true,
                composed: false,
            };
            let _ = self.dispatch(control, "invalid", init)?;
        }
        Ok(valid)
    }

    /// Runs `reportValidity` and returns the controls that remain unhandled.
    ///
    /// Spec: WHATWG HTML §4.10.21.3, interactive validation. Cancellation of an
    /// `invalid` event marks that control as handled.
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn report_validity(&mut self, node: NodeSlot) -> Result<ValidationReport, DomError> {
        let controls = self.validation_controls(node)?;
        let mut unhandled = Vec::new();
        for control in controls {
            if self.validity(control)?.valid() {
                continue;
            }
            let init = EventInit {
                bubbles: false,
                cancelable: true,
                composed: false,
            };
            let outcome = self.dispatch(control, "invalid", init)?;
            if !outcome.default_prevented {
                unhandled.push(control);
            }
        }
        let valid = unhandled.is_empty()
            && self
                .validation_controls(node)?
                .into_iter()
                .try_fold(true, |all, control| {
                    self.validity(control).map(|flags| all && flags.valid())
                })?;
        Ok(ValidationReport {
            valid,
            report_to_user: !unhandled.is_empty(),
            unhandled,
        })
    }

    /// Resets all resettable elements owned by `form` in tree order.
    ///
    /// Spec: WHATWG HTML §4.10.23. Reset restores default values/checkedness,
    /// clears dirty flags and user validity, restores select selectedness, and
    /// clears output values. This primitive performs the state reset; task
    /// queuing of `input`/`change` notifications belongs to the event-loop owner.
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn reset_form(&mut self, form: NodeSlot) -> Result<(), DomError> {
        if !self.is_html_form(form)? {
            return Err(DomError::TypeMismatch);
        }
        let root = self.tree_root(form)?;
        for node in preorder(self, root)? {
            if self.form_owner(node)? != Some(form) || !self.resettable(node)? {
                continue;
            }
            self.reset_control(node)?;
        }
        Ok(())
    }

    /// Reset activation behavior for an input reset button or reset `button`.
    ///
    /// Spec: WHATWG HTML §4.10.5.1.20 and §4.10.6. Activation is a no-op when
    /// the element has no form owner.
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn activate_reset(&mut self, button: NodeSlot) -> Result<bool, DomError> {
        let resettable_button = match self.control_kind(button)? {
            ControlKind::Input(InputKind::Ignored) => self.input_type(button)? == InputType::Reset,
            ControlKind::Button(ButtonKind::Reset) => true,
            _ => false,
        };
        if !resettable_button {
            return Err(DomError::TypeMismatch);
        }
        let Some(form) = self.form_owner(button)? else {
            return Ok(false);
        };
        self.reset_form(form)?;
        Ok(true)
    }

    /// Marks a control as edited by the user and sets its value.
    ///
    /// Spec: WHATWG HTML §4.10.18.1, dirty value flag and user-validity state.
    /// This is distinct from the `value` IDL setter, which does not represent a
    /// user edit.
    /// # Errors
    /// Returns a DOM node/type error when the target is not a live validation element.
    pub fn set_control_value_from_user(
        &mut self,
        node: NodeSlot,
        value: &str,
    ) -> Result<(), DomError> {
        self.set_control_value(node, value)?;
        if let Some(entry) = self.controls.entries.get_mut(&node) {
            entry.flags.set(ControlFlags::USER_EDITED, true);
            entry.flags.set(ControlFlags::USER_VALIDITY, true);
        }
        Ok(())
    }

    fn validation_api_element(&self, node: NodeSlot) -> Result<(), DomError> {
        if self.is_control(node)?
            || self.is_html(node, "fieldset")?
            || self.is_html(node, "output")?
        {
            return Ok(());
        }
        Err(DomError::TypeMismatch)
    }

    fn validation_controls(&mut self, node: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        if self.is_html_form(node)? {
            let root = self.tree_root(node)?;
            let mut found = Vec::new();
            for candidate in preorder(self, root)? {
                if self.form_owner(candidate)? == Some(node)
                    && self.validation_candidate(candidate)?
                {
                    found.push(candidate);
                }
            }
            return Ok(found);
        }
        self.validation_api_element(node)?;
        Ok(if self.validation_candidate(node)? {
            vec![node]
        } else {
            Vec::new()
        })
    }

    fn validation_candidate(&mut self, control: NodeSlot) -> Result<bool, DomError> {
        if !self.is_control(control)? {
            return Ok(false);
        }
        if self.is_html(control, "input")?
            && self
                .input_type(control)?
                .barred_from_constraint_validation()
        {
            return Ok(false);
        }
        if let ControlKind::Button(kind) = self.control_kind(control)?
            && kind != ButtonKind::Submit
        {
            return Ok(false);
        }
        self.ensure(control)?;
        if self.effectively_disabled(control)? || self.has_datalist_ancestor(control)? {
            return Ok(false);
        }
        if matches!(
            self.control_kind(control)?,
            ControlKind::Input(_) | ControlKind::TextArea
        ) && self.attribute(control, "readonly")?.is_some()
        {
            return Ok(false);
        }
        Ok(true)
    }

    fn mutable(&mut self, control: NodeSlot) -> Result<bool, DomError> {
        self.ensure(control)?;
        Ok(!(self.effectively_disabled(control)?
            || (matches!(
                self.control_kind(control)?,
                ControlKind::Input(_) | ControlKind::TextArea
            ) && self.attribute(control, "readonly")?.is_some())))
    }

    fn has_datalist_ancestor(&self, node: NodeSlot) -> Result<bool, DomError> {
        let mut current = self.parent(node)?;
        for _ in 0..self.columns.kind.len().saturating_add(1) {
            let Some(ancestor) = current else {
                return Ok(false);
            };
            if self.is_html(ancestor, "datalist")? {
                return Ok(true);
            }
            current = self.parent(ancestor)?;
        }
        Err(DomError::InvalidNode)
    }

    fn suffers_missing(&mut self, control: NodeSlot) -> Result<bool, DomError> {
        if self.attribute(control, "required")?.is_none() {
            return Ok(false);
        }
        match self.control_kind(control)? {
            ControlKind::TextArea => {
                Ok(self.mutable(control)? && self.control_value(control)?.is_empty())
            }
            ControlKind::Select => {
                let selected = self.selected_options(control)?;
                if selected.is_empty() {
                    return Ok(true);
                }
                if selected.len() != 1 {
                    return Ok(false);
                }
                let placeholder = self.placeholder_label_option(control)?;
                Ok(placeholder == Some(selected[0]))
            }
            ControlKind::Button(_) => Ok(false),
            ControlKind::Input(kind) => {
                let input_type = self.input_type(control)?;
                if !input_type.applies_required() {
                    return Ok(false);
                }
                match kind {
                    InputKind::Checkable { radio: false } => Ok(!self.stored_checked(control)?),
                    InputKind::Checkable { radio: true } => self.radio_group_missing(control),
                    InputKind::File => Ok(self.control_value(control)?.is_empty()),
                    InputKind::Value => Ok(input_type.value_mode() == InputValueMode::Value
                        && self.mutable(control)?
                        && self.control_value(control)?.is_empty()),
                    _ => Ok(false),
                }
            }
        }
    }

    fn radio_group_missing(&mut self, radio: NodeSlot) -> Result<bool, DomError> {
        let name = self.attribute(radio, "name")?.unwrap_or("").to_owned();
        if name.is_empty() {
            return Ok(!self.stored_checked(radio)?);
        }
        let owner = self.form_owner(radio)?;
        let root = self.tree_root(radio)?;
        let mut any_required = false;
        let mut any_checked = false;
        for node in preorder(self, root)? {
            if !self.is_html(node, "input")?
                || self.input_type(node)? != InputType::Radio
                || self.attribute(node, "name")? != Some(name.as_str())
                || self.form_owner(node)? != owner
            {
                continue;
            }
            self.ensure(node)?;
            any_required |= self.attribute(node, "required")?.is_some();
            any_checked |= self.stored_checked(node)?;
        }
        Ok(any_required && !any_checked)
    }

    fn placeholder_label_option(&mut self, select: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        if self.attribute(select, "required")?.is_none() || self.display_size(select)? != 1 {
            return Ok(None);
        }
        let Some(first) = self.options(select)?.first().copied() else {
            return Ok(None);
        };
        if !self.option_value(first)?.is_empty() {
            return Ok(None);
        }
        let mut current = self.parent(first)?;
        while let Some(parent) = current {
            if parent == select {
                return Ok(Some(first));
            }
            if self.is_html(parent, "optgroup")? {
                return Ok(None);
            }
            current = self.parent(parent)?;
        }
        Ok(None)
    }

    fn display_size(&self, select: NodeSlot) -> Result<usize, DomError> {
        if let Some(size) = self.attribute(select, "size").ok().flatten()
            && let Some(size) = parse_nonnegative_integer(size)
            && size > 0
        {
            return usize::try_from(size).map_err(|_| DomError::Capacity);
        }
        Ok(if self.attribute(select, "multiple")?.is_some() {
            4
        } else {
            1
        })
    }

    fn input_type_flags(
        &mut self,
        control: NodeSlot,
        flags: &mut ValidityState,
    ) -> Result<(), DomError> {
        let kind = self.input_type(control)?;
        let value = self.control_value(control)?;
        if kind == InputType::Url && !value.is_empty() && Url::parse(&value).is_err() {
            flags.insert(ValidityState::TYPE_MISMATCH);
        }
        if kind == InputType::Email && !value.is_empty() {
            let valid = if self.attribute(control, "multiple")?.is_some() {
                is_valid_email_address_list(&value)
            } else {
                is_valid_email_address(&value)
            };
            if !valid {
                flags.insert(ValidityState::TYPE_MISMATCH);
            }
        }
        if kind.applies_pattern()
            && !value.is_empty()
            && let Some(pattern) = self.attribute(control, "pattern")?
        {
            // HTML compiles the standalone source once, then the anchored source.
            // `u` is the closest mode implemented by ae-regex; UnicodeSets-only
            // syntax is intentionally rejected by that engine rather than treated
            // as a match.
            if RegExp::compile(pattern, "u").is_ok()
                && let Ok(regex) = RegExp::compile(&format!("^(?:{pattern})$"), "u")
            {
                let matches =
                    if self.attribute(control, "multiple")?.is_some() && kind.applies_multiple() {
                        email_input_values(&value)
                            .iter()
                            .all(|item| regex.test(item).unwrap_or(false))
                    } else {
                        regex.test(&value).unwrap_or(false)
                    };
                if !matches {
                    flags.insert(ValidityState::PATTERN_MISMATCH);
                }
            }
        }
        Ok(())
    }

    fn suffers_length(&mut self, control: NodeSlot, maximum: bool) -> Result<bool, DomError> {
        let applies = if self.is_html(control, "textarea")? {
            true
        } else if self.is_html(control, "input")? {
            self.input_type(control)?.applies_length_constraints()
        } else {
            false
        };
        if !applies || !self.mutable(control)? {
            return Ok(false);
        }
        let entry = self
            .controls
            .entries
            .get(&control)
            .ok_or(DomError::InvalidNode)?;
        if !entry.flags.contains(ControlFlags::DIRTY_VALUE)
            || !entry.flags.contains(ControlFlags::USER_EDITED)
        {
            return Ok(false);
        }
        let attr = if maximum { "maxlength" } else { "minlength" };
        let Some(raw) = self.attribute(control, attr)? else {
            return Ok(false);
        };
        let Some(limit) = parse_nonnegative_integer(raw) else {
            return Ok(false);
        };
        let len = self.control_value(control)?.encode_utf16().count();
        Ok(if maximum {
            len > usize::try_from(limit).map_err(|_| DomError::Capacity)?
        } else {
            len < usize::try_from(limit).map_err(|_| DomError::Capacity)?
        })
    }

    fn range_flags(
        &mut self,
        control: NodeSlot,
        flags: &mut ValidityState,
    ) -> Result<(), DomError> {
        if !self.is_html(control, "input")? {
            return Ok(());
        }
        let kind = self.input_type(control)?;
        if !kind.applies_range_constraints() {
            return Ok(());
        }
        let value = self.control_value(control)?;
        let Some(number) = kind.string_to_number(&value) else {
            return Ok(());
        };
        let minimum = self.range_limit(control, kind, true)?;
        let maximum = self.range_limit(control, kind, false)?;
        let reversed = kind.has_periodic_domain()
            && minimum.is_some_and(|min| maximum.is_some_and(|max| max < min));
        if reversed {
            if number > maximum.unwrap_or(f64::NEG_INFINITY)
                && number < minimum.unwrap_or(f64::INFINITY)
            {
                flags.insert(ValidityState::RANGE_UNDERFLOW);
                flags.insert(ValidityState::RANGE_OVERFLOW);
            }
        } else {
            if minimum.is_some_and(|min| number < min) {
                flags.insert(ValidityState::RANGE_UNDERFLOW);
            }
            if maximum.is_some_and(|max| number > max) {
                flags.insert(ValidityState::RANGE_OVERFLOW);
            }
        }
        if let Some(step) = self.allowed_step(control, kind)? {
            let base = self.step_base(control, kind)?;
            let distance = number - base;
            let quotient = distance / step;
            if (quotient - quotient.round()).abs() > 1e-9 {
                flags.insert(ValidityState::STEP_MISMATCH);
            }
        }
        Ok(())
    }

    fn range_limit(
        &mut self,
        control: NodeSlot,
        kind: InputType,
        minimum: bool,
    ) -> Result<Option<f64>, DomError> {
        let attr = self.attribute(control, if minimum { "min" } else { "max" })?;
        if let Some(value) = attr
            && let Some(number) = kind.string_to_number(value)
        {
            return Ok(Some(number));
        }
        Ok(if minimum {
            kind.default_minimum()
        } else {
            kind.default_maximum()
        })
    }

    fn allowed_step(
        &mut self,
        control: NodeSlot,
        kind: InputType,
    ) -> Result<Option<f64>, DomError> {
        let scale = kind.step_scale_factor();
        let Some(raw) = self.attribute(control, "step")? else {
            return Ok(Some(kind.default_step() * scale));
        };
        if raw.eq_ignore_ascii_case("any") {
            return Ok(None);
        }
        Ok(match parse_floating_point_number(raw) {
            Some(value) if value > 0.0 => Some(value * scale),
            _ => Some(kind.default_step() * scale),
        })
    }

    fn step_base(&mut self, control: NodeSlot, kind: InputType) -> Result<f64, DomError> {
        if let Some(min) = self.attribute(control, "min")?
            && let Some(number) = kind.string_to_number(min)
        {
            return Ok(number);
        }
        if let Some(value) = self.attribute(control, "value")?
            && let Some(number) = kind.string_to_number(value)
        {
            return Ok(number);
        }
        Ok(kind.default_step_base().unwrap_or(0.0))
    }

    fn resettable(&mut self, node: NodeSlot) -> Result<bool, DomError> {
        Ok(self.is_html(node, "input")?
            || self.is_html(node, "textarea")?
            || self.is_html(node, "select")?
            || self.is_html(node, "output")?)
    }

    fn reset_control(&mut self, node: NodeSlot) -> Result<(), DomError> {
        if self.is_html(node, "output")? {
            return Ok(());
        }
        self.ensure(node)?;
        let checked = self.attribute(node, "checked")?.is_some();
        let entry = self
            .controls
            .entries
            .get_mut(&node)
            .ok_or(DomError::InvalidNode)?;
        entry.flags.set(ControlFlags::CHECKED, checked);
        entry.flags.set(ControlFlags::DIRTY_VALUE, false);
        entry.flags.set(ControlFlags::USER_EDITED, false);
        entry.flags.set(ControlFlags::USER_VALIDITY, false);
        if let Some(select) = entry.select.as_mut() {
            select.chosen = None;
        }
        Ok(())
    }
}
