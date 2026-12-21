//! Owned macOS `NSAccessibility` adapter model.
//!
//! Spec: SPEC §19 (owned native OS accessibility adapters); Core-AAM 1.2
//! §3.4.3 role mapping tables (numbered §5.4 in Core-AAM 1.1), §3.5.3 state
//! and property mapping tables, §3.7 actions, and §1.2.4 accessible name and
//! description; AX API (`NSAccessibility`) protocol constants
//! `NSAccessibilityRole*`, `NSAccessibility*Attribute`, and
//! `NSAccessibilityAction*`.
//!
//! The adapter is pure safe Rust and links no `AppKit`, so the model can be
//! built, inspected, and unit-tested on any host. A native bridge only has to
//! project [`MacNode`] into `AXUIElement` values: [`MacNode::role`] is
//! `AXRole`, [`MacNode::subrole`] is `AXSubrole`, [`MacNode::title`] is
//! `AXTitle`, [`MacNode::help`] is `AXHelp`, [`MacNode::value`] and
//! [`MacNode::attributes`] are the state and property attributes, and
//! [`MacNode::actions`] is the advertised `AXAction` set.
//!
//! Absent, because Core-AAM handles them outside the attribute table or the
//! model carries no layout: `aria-modal` and `aria-hidden` are tree pruning
//! already applied by [`crate::accessibility_tree`]; `aria-readonly` is
//! attribute settability (`AXUIElementIsAttributeSettable(AXValue)`), not a
//! value; `AXPosition`/`AXSize`, text ranges, selections, events, and
//! `AXFocusedUIElementChanged` need the layout and event layers.

use std::collections::BTreeMap;

use crate::role::Role;
use crate::snapshot::{Forest, Snapshot, SnapshotNode, attribute, local_eq};
use crate::tree::{AccessibleNode, accessibility_tree};

/// An `AXRole`/`AXSubrole` pair.
///
/// `role` is never empty. `subrole` is the Core-AAM refinement the AX API
/// expects, or `None` when Core-AAM maps the role to a nil subrole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacRole {
    /// `AXRole` value, such as `AXButton`.
    pub role: &'static str,
    /// `AXSubrole` value, such as `AXLandmarkMain`, when one applies.
    pub subrole: Option<&'static str>,
}

/// An `AX` state or property attribute emitted by the adapter.
///
/// Declaration order is the canonical attribute order, so
/// [`MacNode::attributes`] iterates deterministically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MacAttribute {
    /// `AXEnabled`: `Core-AAM` §3.5.3.27/§3.5.3.28.
    Enabled,
    /// `AXFocused`: `Core-AAM` §3.8.3.
    Focused,
    /// `AXSelected`: `Core-AAM` §3.5.3.89/§3.5.3.90.
    Selected,
    /// `AXExpanded`: `Core-AAM` §3.5.3.32/§3.5.3.33.
    Expanded,
    /// `AXRequired`: `Core-AAM` §3.5.3.81.
    Required,
    /// `AXInvalid`: `Core-AAM` §3.5.3.49 to §3.5.3.52.
    Invalid,
    /// `AXElementBusy`: `Core-AAM` §3.5.3.10/§3.5.3.11.
    ElementBusy,
    /// `AXIsMultiSelectable`: `Core-AAM` §3.5.3.65.
    IsMultiSelectable,
    /// `AXMinValue`: `Core-AAM` §3.5.3.98.
    MinValue,
    /// `AXMaxValue`: `Core-AAM` §3.5.3.97.
    MaxValue,
    /// `AXValue`: `Core-AAM` §3.5.3.99, plus `aria-checked`, `aria-pressed`,
    /// and `aria-level` on a heading (§3.5.3.12 to §3.5.3.16, §3.5.3.73 to
    /// §3.5.3.76, §3.5.3.57).
    Value,
    /// `AXValueDescription`: `Core-AAM` §3.5.3.100.
    ValueDescription,
}

impl MacAttribute {
    /// `NSAccessibility` attribute name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Enabled => "AXEnabled",
            Self::Focused => "AXFocused",
            Self::Selected => "AXSelected",
            Self::Expanded => "AXExpanded",
            Self::Required => "AXRequired",
            Self::Invalid => "AXInvalid",
            Self::ElementBusy => "AXElementBusy",
            Self::IsMultiSelectable => "AXIsMultiSelectable",
            Self::MinValue => "AXMinValue",
            Self::MaxValue => "AXMaxValue",
            Self::Value => "AXValue",
            Self::ValueDescription => "AXValueDescription",
        }
    }
}

/// The value an [`MacAttribute`] carries.
///
/// Numeric values stay fractional because `aria-valuenow` and friends are
/// real numbers; that keeps `MacValue` from implementing `Eq`.
#[derive(Debug, Clone, PartialEq)]
pub enum MacValue {
    /// `YES`/`NO`.
    Bool(bool),
    /// An `NSNumber`, such as `AXValue: 1` or `AXMinValue: 0.5`.
    Number(f64),
    /// An `NSString`, such as `AXInvalid: spelling`.
    Text(String),
}

/// An `AX` action advertised by a [`MacNode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MacAction {
    /// `AXPress`. `Core-AAM` §3.7: activating the object simulates a click.
    Press,
    /// `AXIncrement`, the upward action of a range widget.
    Increment,
    /// `AXDecrement`, the downward action of a range widget.
    Decrement,
}

impl MacAction {
    /// `NSAccessibility` action name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Press => "AXPress",
            Self::Increment => "AXIncrement",
            Self::Decrement => "AXDecrement",
        }
    }
}

/// One accessible object in the adapter tree.
#[derive(Debug, Clone, PartialEq)]
pub struct MacNode {
    /// Snapshot node id. The native bridge uses it as the object identity.
    pub id: u32,
    /// `AXRole`.
    pub role: &'static str,
    /// `AXSubrole`, when Core-AAM gives one.
    pub subrole: Option<&'static str>,
    /// `AXTitle`: the accessible name (`Core-AAM` §1.2.4).
    pub title: String,
    /// `AXHelp`: the accessible description (`Core-AAM` §1.2.4).
    pub help: String,
    /// `AXValue`, present only when the object has a value or a checkable,
    /// pressable, or heading state.
    pub value: Option<MacValue>,
    /// State and property attributes, keyed by [`MacAttribute`].
    pub attributes: BTreeMap<MacAttribute, MacValue>,
    /// Advertised `AX` actions.
    pub actions: &'static [MacAction],
    /// Accessible children in tree order.
    pub children: Vec<MacNode>,
}

/// Build the `NSAccessibility` adapter tree for `snapshot`.
///
/// `focus` is the snapshot id whose object carries `AXFocused`, normally
/// `document.activeElement`; pass `None` when no object holds focus. Role,
/// name, description, and structure come from [`accessibility_tree`], so the
/// adapter and the devtools panel always agree on what is exposed.
#[must_use]
pub fn macos_tree(snapshot: &Snapshot, focus: Option<u32>) -> Vec<MacNode> {
    let forest = Forest::index(snapshot);
    assemble(&forest, &accessibility_tree(snapshot), focus)
}

/// `AXRole`/`AXSubrole` for `role`, per the Core-AAM 1.2 §3.4.3 tables.
///
/// `rowgroup` is "Not mapped" there, so it takes the structural `AXGroup`
/// fallback. `option` maps to `AXStaticText` both inside and outside a
/// combobox, which is the mapping Core-AAM gives both rows.
#[must_use]
pub fn mac_role(role: Role) -> MacRole {
    match role {
        Role::Button => ax("AXButton", None),
        Role::Link => ax("AXLink", None),
        Role::Heading { .. } => ax("AXHeading", None),
        Role::Document => ax("AXWebArea", None),
        Role::Textbox => ax("AXTextField", None),
        Role::Searchbox => ax("AXTextField", Some("AXSearchField")),
        Role::Image | Role::GraphicsDocument | Role::GraphicsSymbol => ax("AXImage", None),
        Role::Checkbox | Role::Switch => ax("AXCheckBox", None),
        Role::Radio | Role::Tab => ax("AXRadioButton", None),
        Role::Combobox => ax("AXComboBox", None),
        Role::Listbox | Role::Feed => ax("AXList", None),
        Role::Option | Role::Mark | Role::Term | Role::Time => ax("AXStaticText", None),
        Role::Slider => ax("AXSlider", None),
        Role::SpinButton => ax("AXIncrementor", None),
        Role::List => ax("AXList", Some("AXContentList")),
        Role::Table | Role::Grid | Role::TreeGrid => ax("AXTable", None),
        Role::Row | Role::TreeItem => ax("AXRow", None),
        Role::Cell | Role::ColumnHeader | Role::RowHeader | Role::GridCell => ax("AXCell", None),
        // Core-AAM gives `rowgroup` no mapping and `listitem`, `caption`,
        // `figure`, `generic`, and `paragraph` the plain `AXGroup` container.
        Role::ListItem
        | Role::RowGroup
        | Role::Caption
        | Role::Figure
        | Role::Generic
        | Role::Paragraph
        | Role::Alert
        | Role::Application
        | Role::Blockquote
        | Role::Comment
        | Role::Definition
        | Role::Log
        | Role::Marquee
        | Role::Math
        | Role::Note
        | Role::Tabpanel
        | Role::Timer
        | Role::HtmlCite => ax("AXGroup", None),
        Role::Code => ax("AXGroup", Some("AXCodeStyleGroup")),
        Role::Deletion => ax("AXGroup", Some("AXDeleteStyleGroup")),
        Role::Emphasis => ax("AXGroup", Some("AXEmphasisStyleGroup")),
        Role::Insertion => ax("AXGroup", Some("AXInsertStyleGroup")),
        Role::Strong => ax("AXGroup", Some("AXStrongStyleGroup")),
        Role::Subscript => ax("AXGroup", Some("AXSubscriptStyleGroup")),
        Role::Superscript => ax("AXGroup", Some("AXSuperscriptStyleGroup")),
        Role::Group => ax("AXGroup", Some("AXApplicationGroup")),
        Role::Dialog => ax("AXGroup", Some("AXApplicationDialog")),
        Role::Separator => ax("AXSplitter", None),
        Role::Status => ax("AXGroup", Some("AXApplicationStatus")),
        Role::Progressbar => ax("AXProgressIndicator", None),
        Role::Meter => ax("AXLevelIndicator", Some("AXMeter")),
        Role::Main => ax("AXGroup", Some("AXLandmarkMain")),
        Role::Navigation => ax("AXGroup", Some("AXLandmarkNavigation")),
        Role::Banner => ax("AXGroup", Some("AXLandmarkBanner")),
        Role::ContentInfo => ax("AXGroup", Some("AXLandmarkContentInfo")),
        Role::Complementary => ax("AXGroup", Some("AXLandmarkComplementary")),
        Role::Region => ax("AXGroup", Some("AXLandmarkRegion")),
        Role::Form => ax("AXGroup", Some("AXLandmarkForm")),
        Role::Search => ax("AXGroup", Some("AXLandmarkSearch")),
        Role::Article => ax("AXGroup", Some("AXDocumentArticle")),
        Role::SectionHeader => ax("AXGroup", Some("AXSectionHeader")),
        Role::SectionFooter => ax("AXGroup", Some("AXSectionFooter")),
        Role::AlertDialog => ax("AXSheet", None),
        Role::Menu => ax("AXMenu", None),
        Role::Menubar => ax("AXMenuBar", None),
        Role::Menuitem | Role::MenuitemCheckbox | Role::MenuitemRadio => ax("AXMenuItem", None),
        Role::Radiogroup => ax("AXRadioGroup", None),
        Role::Scrollbar => ax("AXScrollBar", None),
        Role::Tablist => ax("AXTabGroup", None),
        Role::Toolbar => ax("AXToolbar", None),
        Role::Tooltip => ax("AXHelpTag", None),
        Role::Tree => ax("AXOutline", None),
    }
}

/// Advertised `AX` actions for `role`.
///
/// `Core-AAM` §3.7 makes `AXPress` the default activation action, which the
/// adapter keeps for the roles whose native AX widget can be activated:
/// commands and checkable inputs. Range widgets expose the two `AXIncrement`/
/// `AXDecrement` actions of their AX API class instead.
#[must_use]
pub fn mac_actions(role: Role) -> &'static [MacAction] {
    const PRESS: &[MacAction] = &[MacAction::Press];
    const STEP: &[MacAction] = &[MacAction::Increment, MacAction::Decrement];
    match role {
        Role::Button
        | Role::Link
        | Role::Checkbox
        | Role::Radio
        | Role::Combobox
        | Role::Option => PRESS,
        Role::Slider | Role::SpinButton => STEP,
        _ => &[],
    }
}

const fn ax(role: &'static str, subrole: Option<&'static str>) -> MacRole {
    MacRole { role, subrole }
}

/// One frame of the assembly work stack, so deep trees never recurse.
struct Frame<'tree> {
    node: &'tree AccessibleNode,
    next: usize,
    built: Vec<MacNode>,
}

impl<'tree> Frame<'tree> {
    fn new(node: &'tree AccessibleNode) -> Self {
        Self {
            node,
            next: 0,
            built: Vec::new(),
        }
    }
}

fn assemble<'tree>(
    forest: &Forest<'_>,
    roots: &'tree [AccessibleNode],
    focus: Option<u32>,
) -> Vec<MacNode> {
    let mut out = Vec::new();
    let mut stack: Vec<Frame<'tree>> = Vec::new();
    for root in roots {
        stack.push(Frame::new(root));
        while let Some(top) = stack.len().checked_sub(1) {
            let child = stack
                .get(top)
                .and_then(|frame| frame.node.children.get(frame.next));
            if let Some(child) = child {
                if let Some(frame) = stack.get_mut(top) {
                    frame.next += 1;
                }
                stack.push(Frame::new(child));
                continue;
            }
            let Some(frame) = stack.pop() else {
                break;
            };
            let node = mac_node(forest, frame.node, focus, frame.built);
            match stack.last_mut() {
                Some(parent) => parent.built.push(node),
                None => out.push(node),
            }
        }
    }
    out
}

fn mac_node(
    forest: &Forest<'_>,
    node: &AccessibleNode,
    focus: Option<u32>,
    children: Vec<MacNode>,
) -> MacNode {
    let mac = mac_role(node.role);
    let mut attributes = BTreeMap::new();
    let mut value = None;
    if let Some(source) = forest.node(node.id) {
        states(source, node.role, focus == Some(node.id), &mut attributes);
        value = attributes.remove(&MacAttribute::Value);
    }
    MacNode {
        id: node.id,
        role: mac.role,
        subrole: mac.subrole,
        title: node.name.clone(),
        help: node.description.clone(),
        value,
        attributes,
        actions: mac_actions(node.role),
        children,
    }
}

/// Fill `out` with the state and property attributes `Core-AAM` §3.5.3 maps
/// from the ARIA attributes on `node`. Absent or unmapped attributes are
/// omitted, never defaulted.
fn states(
    node: &SnapshotNode,
    role: Role,
    focused: bool,
    out: &mut BTreeMap<MacAttribute, MacValue>,
) {
    if focused {
        out.insert(MacAttribute::Focused, MacValue::Bool(true));
    }
    if let Some(raw) = attribute(node, "aria-disabled") {
        out.insert(MacAttribute::Enabled, MacValue::Bool(!is_true(raw)));
    } else if is_native_disabled(node) {
        out.insert(MacAttribute::Enabled, MacValue::Bool(false));
    }
    if let Some(raw) = attribute(node, "aria-busy") {
        out.insert(MacAttribute::ElementBusy, MacValue::Bool(is_true(raw)));
    }
    if let Some(raw) = attribute(node, "aria-expanded").and_then(aria_bool) {
        out.insert(MacAttribute::Expanded, MacValue::Bool(raw));
    }
    if let Some(raw) = attribute(node, "aria-selected").and_then(aria_bool) {
        out.insert(MacAttribute::Selected, MacValue::Bool(raw));
    }
    // `aria-required="false"` is not mapped (§3.5.3.82).
    if attribute(node, "aria-required").is_some_and(is_true) {
        out.insert(MacAttribute::Required, MacValue::Bool(true));
    }
    if let Some(raw) = attribute(node, "aria-invalid") {
        out.insert(MacAttribute::Invalid, MacValue::Text(invalid(raw)));
    }
    // `aria-multiselectable="false"` is not mapped (§3.5.3.66).
    if attribute(node, "aria-multiselectable").is_some_and(is_true) {
        out.insert(MacAttribute::IsMultiSelectable, MacValue::Bool(true));
    }
    if let Some(raw) = attribute(node, "aria-valuemin").and_then(number) {
        out.insert(MacAttribute::MinValue, MacValue::Number(raw));
    }
    if let Some(raw) = attribute(node, "aria-valuemax").and_then(number) {
        out.insert(MacAttribute::MaxValue, MacValue::Number(raw));
    }
    if let Some(raw) = attribute(node, "aria-valuetext") {
        out.insert(
            MacAttribute::ValueDescription,
            MacValue::Text(raw.to_owned()),
        );
    }
    // §3.5.3.99, §3.5.3.12 to §3.5.3.16, and §3.5.3.73 to §3.5.3.76 all land
    // on `AXValue`; a value wins over a checkable state, which wins over the
    // heading level.
    if let Some(raw) = attribute(node, "aria-valuenow").and_then(number) {
        out.insert(MacAttribute::Value, MacValue::Number(raw));
    } else if let Some(state) = checkable_value(node) {
        out.insert(MacAttribute::Value, state);
    } else if let Role::Heading { level } = role {
        out.insert(MacAttribute::Value, MacValue::Number(f64::from(level)));
    }
}

/// `AXValue` for `aria-checked` or `aria-pressed`: `1` true, `0` false, and
/// `2` mixed (`Core-AAM` §3.5.3.12 to §3.5.3.16, §3.5.3.73 to §3.5.3.76).
fn checkable_value(node: &SnapshotNode) -> Option<MacValue> {
    for name in ["aria-checked", "aria-pressed"] {
        let Some(raw) = attribute(node, name) else {
            continue;
        };
        let trimmed = raw.trim();
        let value = if trimmed.eq_ignore_ascii_case("true") {
            1.0
        } else if trimmed.eq_ignore_ascii_case("false") {
            0.0
        } else if trimmed.eq_ignore_ascii_case("mixed") {
            2.0
        } else {
            continue;
        };
        return Some(MacValue::Number(value));
    }
    None
}

/// `AXInvalid` value: `spelling`/`grammar` pass through, `true`/`false` stay
/// boolean strings, and an unrecognized value reports `true` (§3.5.3.52).
fn invalid(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "spelling" | "grammar" | "false" => lower,
        _ => "true".to_owned(),
    }
}

/// `true`/`false` for the ARIA states whose third value is `undefined`, which
/// Core-AAM leaves unmapped.
fn aria_bool(raw: &str) -> Option<bool> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

fn is_true(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case("true")
}

fn number(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok()
}

/// HTML §4.10.18: `disabled` only applies to form controls and option groups.
fn is_native_disabled(node: &SnapshotNode) -> bool {
    const DISABLEABLE: &[&str] = &[
        "button", "fieldset", "input", "optgroup", "option", "select", "textarea",
    ];
    DISABLEABLE.iter().any(|name| local_eq(node, name)) && attribute(node, "disabled").is_some()
}

#[cfg(test)]
mod tests {
    use super::{MacAction, MacAttribute, MacNode, MacValue, mac_actions, mac_role, macos_tree};
    use crate::role::Role;
    use crate::snapshot::{Attribute, Snapshot, SnapshotNode};

    fn element(
        id: u32,
        parent: Option<u32>,
        local_name: &str,
        attributes: &[(&str, &str)],
    ) -> SnapshotNode {
        SnapshotNode {
            id,
            parent,
            local_name: local_name.to_owned(),
            attributes: attributes
                .iter()
                .map(|(name, value)| Attribute {
                    name: (*name).to_owned(),
                    value: (*value).to_owned(),
                })
                .collect(),
            text: String::new(),
        }
    }

    fn text(id: u32, parent: u32, value: &str) -> SnapshotNode {
        SnapshotNode {
            id,
            parent: Some(parent),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: value.to_owned(),
        }
    }

    fn adapter_with_focus(nodes: Vec<SnapshotNode>, focus: Option<u32>) -> Vec<MacNode> {
        match Snapshot::new(nodes) {
            Ok(snapshot) => macos_tree(&snapshot, focus),
            Err(_) => Vec::new(),
        }
    }

    fn adapter(nodes: Vec<SnapshotNode>) -> Vec<MacNode> {
        adapter_with_focus(nodes, None)
    }

    fn find(tree: &[MacNode], id: u32) -> Option<&MacNode> {
        let mut pending: Vec<&MacNode> = tree.iter().collect();
        while let Some(node) = pending.pop() {
            if node.id == id {
                return Some(node);
            }
            for child in &node.children {
                pending.push(child);
            }
        }
        None
    }

    /// `AXValue`-style numbers as their decimal text, which keeps float
    /// comparisons out of the assertions.
    fn numeric(value: Option<&MacValue>) -> Option<String> {
        match value {
            Some(MacValue::Number(raw)) => Some(raw.to_string()),
            _ => None,
        }
    }

    fn text_value(value: Option<&MacValue>) -> Option<&str> {
        match value {
            Some(MacValue::Text(raw)) => Some(raw.as_str()),
            _ => None,
        }
    }

    fn attribute_of(node: &MacNode, attribute: MacAttribute) -> Option<String> {
        match node.attributes.get(&attribute) {
            Some(MacValue::Bool(flag)) => Some(flag.to_string()),
            Some(MacValue::Number(raw)) => Some(raw.to_string()),
            Some(MacValue::Text(raw)) => Some(raw.clone()),
            None => None,
        }
    }

    fn all_roles() -> Vec<Role> {
        vec![
            Role::Button,
            Role::Link,
            Role::Heading { level: 2 },
            Role::Document,
            Role::Textbox,
            Role::Searchbox,
            Role::Image,
            Role::Checkbox,
            Role::Radio,
            Role::Combobox,
            Role::Listbox,
            Role::Option,
            Role::Slider,
            Role::SpinButton,
            Role::List,
            Role::ListItem,
            Role::Table,
            Role::Row,
            Role::RowGroup,
            Role::Cell,
            Role::ColumnHeader,
            Role::RowHeader,
            Role::Grid,
            Role::TreeGrid,
            Role::GridCell,
            Role::Caption,
            Role::Code,
            Role::Deletion,
            Role::Emphasis,
            Role::Generic,
            Role::Insertion,
            Role::Paragraph,
            Role::Strong,
            Role::Subscript,
            Role::Superscript,
            Role::Group,
            Role::Figure,
            Role::Dialog,
            Role::Separator,
            Role::Status,
            Role::Progressbar,
            Role::Meter,
            Role::Main,
            Role::Navigation,
            Role::Banner,
            Role::ContentInfo,
            Role::Complementary,
            Role::Region,
            Role::Form,
            Role::Search,
            Role::Article,
            Role::SectionHeader,
            Role::SectionFooter,
        ]
    }

    // --- Core-AAM 1.2 §3.4.3 role tables ---

    #[test]
    fn every_role_maps_to_an_ax_role() {
        for role in all_roles() {
            let mac = mac_role(role);
            assert!(
                mac.role.starts_with("AX") && mac.role.len() > 2,
                "{role:?} mapped to {:?}",
                mac.role
            );
            if let Some(subrole) = mac.subrole {
                assert!(
                    subrole.starts_with("AX") && subrole.len() > 2,
                    "{role:?} subrole {subrole:?}"
                );
            }
        }
    }

    #[test]
    fn role_pairs_match_core_aam() {
        let cases: Vec<(Role, &str, Option<&str>)> = vec![
            (Role::Button, "AXButton", None),
            (Role::Link, "AXLink", None),
            (Role::Heading { level: 3 }, "AXHeading", None),
            // Core-AAM 1.2 §3.4.3: the `document` role's web area is AXWebArea.
            (Role::Document, "AXWebArea", None),
            (Role::Textbox, "AXTextField", None),
            (Role::Searchbox, "AXTextField", Some("AXSearchField")),
            (Role::Image, "AXImage", None),
            (Role::Checkbox, "AXCheckBox", None),
            (Role::Radio, "AXRadioButton", None),
            (Role::Combobox, "AXComboBox", None),
            (Role::Listbox, "AXList", None),
            (Role::Option, "AXStaticText", None),
            (Role::Slider, "AXSlider", None),
            (Role::SpinButton, "AXIncrementor", None),
            (Role::List, "AXList", Some("AXContentList")),
            (Role::ListItem, "AXGroup", None),
            (Role::Table, "AXTable", None),
            (Role::Row, "AXRow", None),
            // Core-AAM: rowgroup is "Not mapped", so it falls back to AXGroup.
            (Role::RowGroup, "AXGroup", None),
            (Role::Cell, "AXCell", None),
            (Role::ColumnHeader, "AXCell", None),
            (Role::RowHeader, "AXCell", None),
            (Role::Grid, "AXTable", None),
            (Role::TreeGrid, "AXTable", None),
            (Role::GridCell, "AXCell", None),
            (Role::Caption, "AXGroup", None),
            (Role::Code, "AXGroup", Some("AXCodeStyleGroup")),
            (Role::Deletion, "AXGroup", Some("AXDeleteStyleGroup")),
            (Role::Emphasis, "AXGroup", Some("AXEmphasisStyleGroup")),
            (Role::Insertion, "AXGroup", Some("AXInsertStyleGroup")),
            (Role::Strong, "AXGroup", Some("AXStrongStyleGroup")),
            (Role::Subscript, "AXGroup", Some("AXSubscriptStyleGroup")),
            (
                Role::Superscript,
                "AXGroup",
                Some("AXSuperscriptStyleGroup"),
            ),
            (Role::Generic, "AXGroup", None),
            (Role::Paragraph, "AXGroup", None),
            (Role::Group, "AXGroup", Some("AXApplicationGroup")),
            (Role::Figure, "AXGroup", None),
            (Role::Dialog, "AXGroup", Some("AXApplicationDialog")),
            (Role::Separator, "AXSplitter", None),
            (Role::Status, "AXGroup", Some("AXApplicationStatus")),
            (Role::Progressbar, "AXProgressIndicator", None),
            (Role::Meter, "AXLevelIndicator", Some("AXMeter")),
            (Role::Main, "AXGroup", Some("AXLandmarkMain")),
            (Role::Navigation, "AXGroup", Some("AXLandmarkNavigation")),
            (Role::Banner, "AXGroup", Some("AXLandmarkBanner")),
            (Role::ContentInfo, "AXGroup", Some("AXLandmarkContentInfo")),
            (
                Role::Complementary,
                "AXGroup",
                Some("AXLandmarkComplementary"),
            ),
            (Role::Region, "AXGroup", Some("AXLandmarkRegion")),
            (Role::Form, "AXGroup", Some("AXLandmarkForm")),
            (Role::Search, "AXGroup", Some("AXLandmarkSearch")),
            (Role::Article, "AXGroup", Some("AXDocumentArticle")),
            (Role::SectionHeader, "AXGroup", Some("AXSectionHeader")),
            (Role::SectionFooter, "AXGroup", Some("AXSectionFooter")),
        ];
        for (role, ax_role, ax_subrole) in cases {
            let mac = mac_role(role);
            assert_eq!(mac.role, ax_role, "role {role:?}");
            assert_eq!(mac.subrole, ax_subrole, "subrole for {role:?}");
        }
    }

    #[test]
    fn attribute_and_action_names_are_ax_constants() {
        let attributes = [
            MacAttribute::Enabled,
            MacAttribute::Focused,
            MacAttribute::Selected,
            MacAttribute::Expanded,
            MacAttribute::Required,
            MacAttribute::Invalid,
            MacAttribute::ElementBusy,
            MacAttribute::IsMultiSelectable,
            MacAttribute::MinValue,
            MacAttribute::MaxValue,
            MacAttribute::Value,
            MacAttribute::ValueDescription,
        ];
        for attribute in attributes {
            assert!(attribute.name().starts_with("AX"), "{attribute:?}");
        }
        let actions = [MacAction::Press, MacAction::Increment, MacAction::Decrement];
        for action in actions {
            assert!(action.name().starts_with("AX"), "{action:?}");
        }
        // Core-AAM §3.7 and the AX API report the busy property as
        // AXElementBusy, not AXBusy.
        assert_eq!(MacAttribute::ElementBusy.name(), "AXElementBusy");
        assert_eq!(MacAction::Press.name(), "AXPress");
    }

    // --- Names and descriptions ---

    #[test]
    fn title_and_help_carry_the_name_and_description() {
        let tree = adapter(vec![
            element(
                1,
                None,
                "button",
                &[
                    ("aria-label", "Save"),
                    ("aria-description", "Writes the file"),
                ],
            ),
            element(2, None, "h2", &[]),
            text(3, 2, "Section"),
        ]);
        let Some(button) = find(&tree, 1) else {
            return;
        };
        assert_eq!(button.role, "AXButton");
        assert_eq!(button.title, "Save");
        assert_eq!(button.help, "Writes the file");
        // A button with no ARIA state carries no state attributes at all.
        assert!(button.attributes.is_empty(), "{:?}", button.attributes);
        let Some(heading) = find(&tree, 2) else {
            return;
        };
        assert_eq!(heading.title, "Section");
        assert_eq!(heading.help, "");
    }

    #[test]
    fn focus_marks_exactly_one_object() {
        let nodes = vec![
            element(1, None, "button", &[("aria-label", "One")]),
            element(2, None, "button", &[("aria-label", "Two")]),
        ];
        let tree = adapter_with_focus(nodes, Some(2));
        let Some(first) = find(&tree, 1) else {
            return;
        };
        let Some(second) = find(&tree, 2) else {
            return;
        };
        assert_eq!(attribute_of(first, MacAttribute::Focused), None);
        assert_eq!(
            attribute_of(second, MacAttribute::Focused),
            Some("true".to_owned())
        );
    }

    // --- Core-AAM 1.2 §3.5.3 state and property tables ---

    #[test]
    fn checkable_state_maps_to_ax_value() {
        let cases = [("true", "1"), ("false", "0"), ("mixed", "2")];
        for (checked, expected) in cases {
            let tree = adapter(vec![element(
                1,
                None,
                "input",
                &[("type", "checkbox"), ("aria-checked", checked)],
            )]);
            let Some(checkbox) = tree.first() else {
                continue;
            };
            assert_eq!(checkbox.role, "AXCheckBox");
            assert_eq!(numeric(checkbox.value.as_ref()), Some(expected.to_owned()));
        }
        // A toggle button's aria-pressed uses the same AXValue encoding.
        let tree = adapter(vec![element(
            1,
            None,
            "button",
            &[("aria-pressed", "mixed"), ("aria-label", "Bold")],
        )]);
        let Some(toggle) = tree.first() else {
            return;
        };
        assert_eq!(numeric(toggle.value.as_ref()), Some("2".to_owned()));
    }

    #[test]
    fn range_state_maps_to_value_attributes() {
        let tree = adapter(vec![element(
            1,
            None,
            "input",
            &[
                ("type", "range"),
                ("aria-label", "Volume"),
                ("aria-valuemin", "0"),
                ("aria-valuemax", "10"),
                ("aria-valuenow", "3.5"),
                ("aria-valuetext", "three and a half"),
            ],
        )]);
        let Some(slider) = tree.first() else {
            return;
        };
        assert_eq!(slider.role, "AXSlider");
        assert_eq!(numeric(slider.value.as_ref()), Some("3.5".to_owned()));
        assert_eq!(
            attribute_of(slider, MacAttribute::MinValue),
            Some("0".to_owned())
        );
        assert_eq!(
            attribute_of(slider, MacAttribute::MaxValue),
            Some("10".to_owned())
        );
        assert_eq!(
            text_value(slider.attributes.get(&MacAttribute::ValueDescription)),
            Some("three and a half")
        );
    }

    #[test]
    fn boolean_states_follow_the_mapping_table() {
        let tree = adapter(vec![
            element(1, None, "div", &[("role", "group"), ("aria-busy", "false")]),
            element(
                2,
                None,
                "div",
                &[("role", "group"), ("aria-expanded", "true")],
            ),
            element(
                3,
                None,
                "div",
                &[("role", "listbox"), ("aria-multiselectable", "true")],
            ),
            element(
                4,
                None,
                "div",
                &[("role", "option"), ("aria-selected", "false")],
            ),
            element(
                5,
                None,
                "input",
                &[("type", "text"), ("aria-required", "true")],
            ),
            element(
                6,
                None,
                "input",
                &[("type", "text"), ("aria-invalid", "spelling")],
            ),
            // Unmapped values are omitted rather than defaulted.
            element(
                7,
                None,
                "div",
                &[
                    ("role", "group"),
                    ("aria-expanded", "undefined"),
                    ("aria-required", "false"),
                    ("aria-multiselectable", "false"),
                ],
            ),
        ]);
        assert_eq!(
            attribute_of(&tree[0], MacAttribute::ElementBusy),
            Some("false".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[1], MacAttribute::Expanded),
            Some("true".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[2], MacAttribute::IsMultiSelectable),
            Some("true".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[3], MacAttribute::Selected),
            Some("false".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[4], MacAttribute::Required),
            Some("true".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[5], MacAttribute::Invalid),
            Some("spelling".to_owned())
        );
        assert!(tree[6].attributes.is_empty(), "{:?}", tree[6].attributes);
    }

    #[test]
    fn invalid_values_report_true_when_unrecognized() {
        let tree = adapter(vec![
            element(
                1,
                None,
                "input",
                &[("type", "text"), ("aria-invalid", "bogus")],
            ),
            element(
                2,
                None,
                "input",
                &[("type", "text"), ("aria-invalid", "grammar")],
            ),
        ]);
        assert_eq!(
            attribute_of(&tree[0], MacAttribute::Invalid),
            Some("true".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[1], MacAttribute::Invalid),
            Some("grammar".to_owned())
        );
    }

    #[test]
    fn heading_level_is_ax_value() {
        let tree = adapter(vec![
            element(1, None, "h2", &[]),
            text(2, 1, "Section"),
            element(3, None, "div", &[("role", "heading"), ("aria-level", "4")]),
            text(4, 3, "Topic"),
        ]);
        let Some(tag) = find(&tree, 1) else {
            return;
        };
        assert_eq!(tag.role, "AXHeading");
        assert_eq!(numeric(tag.value.as_ref()), Some("2".to_owned()));
        let Some(aria) = find(&tree, 3) else {
            return;
        };
        assert_eq!(numeric(aria.value.as_ref()), Some("4".to_owned()));
    }

    #[test]
    fn disabled_controls_report_ax_enabled() {
        let tree = adapter(vec![
            element(
                1,
                None,
                "button",
                &[("disabled", ""), ("aria-label", "One")],
            ),
            element(
                2,
                None,
                "input",
                &[("type", "text"), ("aria-disabled", "true")],
            ),
            element(
                3,
                None,
                "input",
                &[("type", "text"), ("aria-disabled", "false")],
            ),
            element(4, None, "button", &[("aria-label", "Four")]),
            // `disabled` does not apply to a `div`.
            element(5, None, "div", &[("role", "group"), ("disabled", "")]),
        ]);
        assert_eq!(
            attribute_of(&tree[0], MacAttribute::Enabled),
            Some("false".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[1], MacAttribute::Enabled),
            Some("false".to_owned())
        );
        assert_eq!(
            attribute_of(&tree[2], MacAttribute::Enabled),
            Some("true".to_owned())
        );
        assert_eq!(attribute_of(&tree[3], MacAttribute::Enabled), None);
        assert_eq!(attribute_of(&tree[4], MacAttribute::Enabled), None);
    }

    #[test]
    fn attributes_iterate_in_canonical_order() {
        let tree = adapter(vec![element(
            1,
            None,
            "input",
            &[
                ("type", "checkbox"),
                ("aria-valuetext", "half"),
                ("aria-selected", "true"),
                ("aria-expanded", "true"),
                ("aria-disabled", "false"),
                ("aria-checked", "mixed"),
            ],
        )]);
        let Some(checkbox) = tree.first() else {
            return;
        };
        let order: Vec<MacAttribute> = checkbox.attributes.keys().copied().collect();
        assert_eq!(
            order,
            vec![
                MacAttribute::Enabled,
                MacAttribute::Selected,
                MacAttribute::Expanded,
                MacAttribute::ValueDescription,
            ]
        );
        assert_eq!(
            numeric(checkbox.value.as_ref()),
            Some("2".to_owned()),
            "AXValue lives outside the attribute map"
        );
    }

    // --- Actions (Core-AAM §3.7) ---

    #[test]
    fn actions_follow_the_role() {
        for role in [
            Role::Button,
            Role::Link,
            Role::Checkbox,
            Role::Radio,
            Role::Combobox,
            Role::Option,
        ] {
            assert_eq!(mac_actions(role), [MacAction::Press], "{role:?}");
        }
        assert_eq!(
            mac_actions(Role::Slider),
            [MacAction::Increment, MacAction::Decrement]
        );
        assert_eq!(
            mac_actions(Role::SpinButton),
            [MacAction::Increment, MacAction::Decrement]
        );
        for role in [
            Role::Heading { level: 2 },
            Role::Table,
            Role::Textbox,
            Role::Image,
        ] {
            assert!(mac_actions(role).is_empty(), "{role:?}");
        }
    }

    // --- Structure ---

    #[test]
    fn hidden_subtrees_never_reach_the_adapter() {
        let tree = adapter(vec![
            element(
                1,
                None,
                "div",
                &[("role", "group"), ("aria-hidden", "true")],
            ),
            text(2, 1, "gone"),
            element(3, None, "div", &[("hidden", "")]),
            element(4, Some(3), "button", &[("aria-label", "also gone")]),
            element(5, None, "button", &[("aria-label", "visible")]),
        ]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].title, "visible");
    }

    #[test]
    fn deep_tree_assembles_without_recursion() {
        let mut nodes = vec![element(1, None, "div", &[("role", "group")])];
        for id in 2..=4096 {
            nodes.push(element(id, Some(id - 1), "span", &[]));
        }
        nodes.push(element(5000, Some(4096), "button", &[]));
        nodes.push(text(5001, 5000, "deep"));
        let tree = adapter(nodes);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].role, "AXGroup");
        let Some(button) = tree[0].children.first() else {
            return;
        };
        assert_eq!(button.id, 5000);
        assert_eq!(button.title, "deep");
        assert_eq!(button.role, "AXButton");
    }
}
