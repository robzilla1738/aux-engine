//! View-transition style capture: old/new computed-style snapshots grouped into the
//! `::view-transition` pseudo-element tree.
//!
//! Spec: CSS View Transitions Level 1 §2.1 (`view-transition-name`), §3.2 (view transition
//! pseudo-elements), §5 (UA stylesheet) and §7.1.3/§7.3.1–§7.3.3 (captured elements and the
//! capture/setup algorithms); CSS View Transitions Level 2 §3.1 (the `auto`/`match-element`
//! exclusions from `<custom-ident>`).
//!
//! The style engine captures computed styles, not pixels: image capture and layout geometry
//! belong to later milestones. What this module owns is the part of the capture algorithm
//! that is pure style — which elements participate, which computed style is the old snapshot
//! and which is the new one, duplicate-name abort behavior, paint-order grouping, and the
//! old/new pseudo-element children each `::view-transition-group()` receives.

use ae_css::parser::{ComponentValue, trim_whitespace_slice};
use ae_css::tokenizer::Token;

use crate::computed::{ComputedStyle, PropertyValue};

/// The view transition name given to the document element by the UA stylesheet.
///
/// Spec: CSS View Transitions Level 1 §3.2 — "For convenience, the document element is given
/// the `view-transition-name` `root` in the user agent style sheet."
pub const ROOT_VIEW_TRANSITION_NAME: &str = "root";

/// A computed `view-transition-name` value.
///
/// Spec: CSS View Transitions Level 1 §2.1 — `none | <custom-ident>`, where `none`, `auto`
/// and `match-element` are excluded from `<custom-ident>`. Names are tree-scoped custom
/// idents and are therefore case-sensitive. The value is not inherited.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewTransitionName {
    /// The element does not participate independently in a view transition.
    None,
    /// The element participates under this (tree-scoped) name.
    Named(String),
}

impl ViewTransitionName {
    /// Parses a computed `view-transition-name` value.
    ///
    /// An invalid value would have been dropped at the cascade boundary, so a caller that
    /// stores one anyway should treat this error as `none` rather than aborting a transition
    /// ([`ViewTransitionName::from_style`] does exactly that).
    ///
    /// Spec: CSS View Transitions Level 1 §2.1 and CSS Values Level 4 §4.2 (the CSS-wide
    /// keywords and `default` are never `<custom-ident>`s).
    ///
    /// # Errors
    /// Returns [`InvalidViewTransitionName`] for a CSS-wide keyword, a reserved view
    /// transition keyword (`auto`, `match-element`), `default`, or a value that is not a
    /// single identifier token.
    pub fn parse(value: &PropertyValue) -> Result<Self, InvalidViewTransitionName> {
        match value {
            PropertyValue::Keyword(ident) => Self::from_ident(ident),
            PropertyValue::Tokens(tokens) => match trim_whitespace_slice(tokens) {
                [ComponentValue::PreservedToken(Token::Ident(ident))] => Self::from_ident(ident),
                _ => Err(InvalidViewTransitionName),
            },
            PropertyValue::Color(_)
            | PropertyValue::DynamicColor(_)
            | PropertyValue::LengthPercentage(_)
            | PropertyValue::Number(_)
            | PropertyValue::Percentage(_) => Err(InvalidViewTransitionName),
        }
    }

    /// Reads the computed `view-transition-name` of `style`, treating an absent or invalid
    /// value as `none` (the initial value).
    ///
    /// Spec: CSS View Transitions Level 1 §2.1 — initial value `none`; a declaration that
    /// fails the property grammar is dropped before it reaches the computed style.
    #[must_use]
    pub fn from_style(style: &ComputedStyle) -> Self {
        style
            .get("view-transition-name")
            .map_or(Self::None, |value| Self::parse(value).unwrap_or(Self::None))
    }

    /// The name string when the element participates, else `None`.
    #[must_use]
    pub fn as_named(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Named(name) => Some(name),
        }
    }

    fn from_ident(ident: &str) -> Result<Self, InvalidViewTransitionName> {
        if ident.eq_ignore_ascii_case("none") {
            return Ok(Self::None);
        }
        if is_excluded_custom_ident(ident) {
            return Err(InvalidViewTransitionName);
        }
        Ok(Self::Named(ident.to_owned()))
    }

    fn into_named(self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Named(name) => Some(name),
        }
    }
}

/// A computed `view-transition-name` that is not a usable `<custom-ident>`.
///
/// Spec: CSS View Transitions Level 1 §2.1; CSS Values Level 4 §4.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidViewTransitionName;

impl std::fmt::Display for InvalidViewTransitionName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid view-transition-name value")
    }
}

impl std::error::Error for InvalidViewTransitionName {}

fn is_excluded_custom_ident(ident: &str) -> bool {
    matches!(
        ident.to_ascii_lowercase().as_str(),
        "initial"
            | "inherit"
            | "unset"
            | "revert"
            | "revert-layer"
            | "default"
            | "auto"
            | "match-element"
    )
}

/// One element offered to a capture pass, with the name it participates under.
///
/// Spec: CSS View Transitions Level 1 §7.3.1 step 7 — the name comes from the element's
/// computed `view-transition-name`; elements whose name is `none` are skipped.
#[derive(Debug, Clone)]
pub struct ViewTransitionStyle<'a> {
    /// Name derived from the element's computed style, or supplied by the caller.
    pub name: ViewTransitionName,
    /// Computed style snapshot to capture.
    pub style: &'a ComputedStyle,
}

impl<'a> ViewTransitionStyle<'a> {
    /// Derives the name from `style`'s computed `view-transition-name`.
    #[must_use]
    pub fn from_style(style: &'a ComputedStyle) -> Self {
        Self {
            name: ViewTransitionName::from_style(style),
            style,
        }
    }

    /// Uses an explicit tree-scoped name for `style`.
    ///
    /// Callers that already resolved a tree-scoped name (or apply the UA `root` name from
    /// [`ROOT_VIEW_TRANSITION_NAME`]) can pass it here instead of re-reading the computed
    /// property.
    #[must_use]
    pub fn named(name: &str, style: &'a ComputedStyle) -> Self {
        Self {
            name: ViewTransitionName::Named(name.to_owned()),
            style,
        }
    }
}

/// A captured computed style for one side of a view transition.
///
/// Spec: CSS View Transitions Level 1 §7.1.3 and §7.3.1 steps 8.7–8.12 — the captured
/// element records the computed `writing-mode`, `direction`, `text-orientation`,
/// `mix-blend-mode`, `backdrop-filter` and `color-scheme` of the old state. The whole
/// computed style is snapshotted so later DOM mutation cannot change a capture, and those
/// six spec-recorded properties are exposed with their initial values when absent.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedStyle {
    /// Full computed style snapshot at capture time.
    pub computed: ComputedStyle,
}

impl CapturedStyle {
    /// Snapshots `style`.
    #[must_use]
    pub fn new(style: &ComputedStyle) -> Self {
        Self {
            computed: style.clone(),
        }
    }

    /// Captured `writing-mode` (`horizontal-tb` initially; CSS Writing Modes Level 4 §3.1).
    #[must_use]
    pub fn writing_mode(&self) -> String {
        self.serialized("writing-mode", "horizontal-tb")
    }

    /// Captured `direction` (`ltr` initially; CSS Writing Modes Level 3 §2.1).
    #[must_use]
    pub fn direction(&self) -> String {
        self.serialized("direction", "ltr")
    }

    /// Captured `text-orientation` (`mixed` initially; CSS Writing Modes Level 4 §5.1).
    #[must_use]
    pub fn text_orientation(&self) -> String {
        self.serialized("text-orientation", "mixed")
    }

    /// Captured `mix-blend-mode` (`normal` initially; CSS Compositing Level 2 §5.1).
    #[must_use]
    pub fn mix_blend_mode(&self) -> String {
        self.serialized("mix-blend-mode", "normal")
    }

    /// Captured `backdrop-filter` (`none` initially; Filter Effects Level 2 §2.1).
    #[must_use]
    pub fn backdrop_filter(&self) -> String {
        self.serialized("backdrop-filter", "none")
    }

    /// Captured `color-scheme` (`normal` initially; CSS Color Adjust Level 1 §3.1).
    #[must_use]
    pub fn color_scheme(&self) -> String {
        self.serialized("color-scheme", "normal")
    }

    fn serialized(&self, property: &str, initial: &str) -> String {
        self.computed
            .get(property)
            .map_or_else(|| initial.to_owned(), PropertyValue::serialize)
    }
}

/// One named element in a view transition: the old snapshot, the new snapshot, or both.
///
/// Spec: CSS View Transitions Level 1 §7.1.3 — a captured element whose old image and new
/// element are independently nullable. A name present in only one state produces only that
/// pseudo-element child.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedElement {
    name: String,
    old: Option<CapturedStyle>,
    new: Option<CapturedStyle>,
}

impl CapturedElement {
    /// The tree-scoped view transition name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The old-state computed style, if this name existed before the update.
    #[must_use]
    pub fn old_state(&self) -> Option<&CapturedStyle> {
        self.old.as_ref()
    }

    /// The new-state computed style, if this name exists after the update.
    #[must_use]
    pub fn new_state(&self) -> Option<&CapturedStyle> {
        self.new.as_ref()
    }

    /// Whether an old snapshot was captured.
    #[must_use]
    pub fn has_old(&self) -> bool {
        self.old.is_some()
    }

    /// Whether a new snapshot was captured.
    #[must_use]
    pub fn has_new(&self) -> bool {
        self.new.is_some()
    }

    /// Whether `::view-transition-old(name)` is the only child of its image pair.
    ///
    /// Spec: CSS View Transitions Level 1 §3.2 — the `:only-child` case selects an exit
    /// animation when no new state exists.
    #[must_use]
    pub fn old_is_only_child(&self) -> bool {
        self.old.is_some() && self.new.is_none()
    }

    /// Whether `::view-transition-new(name)` is the only child of its image pair
    /// (entry animation; no old state).
    #[must_use]
    pub fn new_is_only_child(&self) -> bool {
        self.new.is_some() && self.old.is_none()
    }
}

/// Failure while capturing a view transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// Two elements in one capture pass used the same name.
    ///
    /// Spec: CSS View Transitions Level 1 §2.1 and §7.3.1 step 7.5 / §7.3.2 step 7.5 — a
    /// non-unique name aborts the whole transition. The capture is left unchanged so the
    /// caller can report failure and skip the visual transition while still committing the
    /// underlying DOM update (§1.4).
    DuplicateName(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateName(name) => {
                write!(f, "duplicate view transition name {name:?}")
            }
        }
    }
}

impl std::error::Error for CaptureError {}

/// The `::view-transition-group()` subtree generated for one captured element.
///
/// Spec: CSS View Transitions Level 1 §3.2.3 and §7.3.3 — one group per view transition
/// name, containing an image pair with an old child when the old image exists and a new
/// child when the new element exists.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewTransitionGroup {
    /// The tree-scoped view transition name.
    pub name: String,
    /// Old-state computed style, captured before the update.
    pub old: Option<CapturedStyle>,
    /// New-state computed style, captured after the update.
    pub new: Option<CapturedStyle>,
}

impl ViewTransitionGroup {
    /// Whether this group has an old child.
    #[must_use]
    pub fn has_old(&self) -> bool {
        self.old.is_some()
    }

    /// Whether this group has a new child.
    #[must_use]
    pub fn has_new(&self) -> bool {
        self.new.is_some()
    }

    /// Whether `::view-transition-old(name)` is the image pair's only child.
    #[must_use]
    pub fn old_is_only_child(&self) -> bool {
        self.old.is_some() && self.new.is_none()
    }

    /// Whether `::view-transition-new(name)` is the image pair's only child.
    #[must_use]
    pub fn new_is_only_child(&self) -> bool {
        self.new.is_some() && self.old.is_none()
    }
}

/// The root `::view-transition` pseudo-element tree.
///
/// Spec: CSS View Transitions Level 1 §3.2 and §7.3.3 — groups appear in the order names
/// were added to the named-elements map: old-state paint order first, followed by names that
/// only exist in the new state (§7.3.2 step 7.7).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewTransitionPseudoTree {
    /// Direct children of `::view-transition`, in named-elements order.
    pub groups: Vec<ViewTransitionGroup>,
}

impl ViewTransitionPseudoTree {
    /// Looks up one group by name.
    #[must_use]
    pub fn group(&self, name: &str) -> Option<&ViewTransitionGroup> {
        self.groups.iter().find(|group| group.name == name)
    }

    /// Number of groups.
    #[must_use]
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Whether the transition produced no groups.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
}

/// The named-elements map of a view transition, populated by the old and new capture passes.
///
/// Names keep insertion order: old-state paint order, then new-only names appended in new
/// paint order. That order is the document order of the generated
/// `::view-transition-group()` pseudo-elements.
///
/// Spec: CSS View Transitions Level 1 §7.3 (setup view transition) and §7.3.1–§7.3.2.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewTransitionCapture {
    elements: Vec<CapturedElement>,
}

impl ViewTransitionCapture {
    /// Creates an empty capture (before the old state is captured).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            elements: Vec::new(),
        }
    }

    /// Captures the old state for `elements`, which must be offered in paint order.
    ///
    /// Elements named `none` are skipped. A duplicate name aborts the capture and leaves the
    /// map unchanged.
    ///
    /// Spec: CSS View Transitions Level 1 §7.3.1.
    ///
    /// # Errors
    /// Returns [`CaptureError::DuplicateName`] when two participating elements share a name.
    pub fn capture_old<'a, I>(&mut self, elements: I) -> Result<(), CaptureError>
    where
        I: IntoIterator<Item = ViewTransitionStyle<'a>>,
    {
        for (name, style) in unique_participants(elements)? {
            self.elements.push(CapturedElement {
                name,
                old: Some(CapturedStyle::new(style)),
                new: None,
            });
        }
        Ok(())
    }

    /// Captures the new state for `elements`, which must be offered in paint order.
    ///
    /// Names captured in the old state are paired with their new style; names that only
    /// exist now are appended as entry animations. A duplicate name aborts the capture and
    /// leaves the map unchanged.
    ///
    /// Spec: CSS View Transitions Level 1 §7.3.2.
    ///
    /// # Errors
    /// Returns [`CaptureError::DuplicateName`] when two participating elements share a name.
    pub fn capture_new<'a, I>(&mut self, elements: I) -> Result<(), CaptureError>
    where
        I: IntoIterator<Item = ViewTransitionStyle<'a>>,
    {
        let participating = unique_participants(elements)?;
        for (name, style) in participating {
            let captured = CapturedStyle::new(style);
            if let Some(existing) = self
                .elements
                .iter_mut()
                .find(|element| element.name == name)
            {
                existing.new = Some(captured);
            } else {
                self.elements.push(CapturedElement {
                    name,
                    old: None,
                    new: Some(captured),
                });
            }
        }
        Ok(())
    }

    /// All captured elements in named-elements order.
    #[must_use]
    pub fn elements(&self) -> &[CapturedElement] {
        &self.elements
    }

    /// Looks up one captured element by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&CapturedElement> {
        self.elements.iter().find(|element| element.name == name)
    }

    /// Number of captured elements.
    #[must_use]
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// Whether nothing was captured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Builds the `::view-transition` pseudo-element tree.
    ///
    /// Spec: CSS View Transitions Level 1 §7.3.3 (setup transition pseudo-elements).
    #[must_use]
    pub fn pseudo_tree(&self) -> ViewTransitionPseudoTree {
        ViewTransitionPseudoTree {
            groups: self
                .elements
                .iter()
                .map(|element| ViewTransitionGroup {
                    name: element.name.clone(),
                    old: element.old.clone(),
                    new: element.new.clone(),
                })
                .collect(),
        }
    }
}

/// Collects participating elements in order, rejecting duplicate names before any state is
/// mutated (so a failed capture leaves the map usable for the error path).
fn unique_participants<'a, I>(elements: I) -> Result<Vec<(String, &'a ComputedStyle)>, CaptureError>
where
    I: IntoIterator<Item = ViewTransitionStyle<'a>>,
{
    let mut participating: Vec<(String, &'a ComputedStyle)> = Vec::new();
    for element in elements {
        let Some(name) = element.name.into_named() else {
            continue;
        };
        if participating.iter().any(|(seen, _)| seen == &name) {
            return Err(CaptureError::DuplicateName(name));
        }
        participating.push((name, element.style));
    }
    Ok(participating)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parser::parse_component_values_str;

    fn named_style(name: &str) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        style.properties.insert(
            "view-transition-name".to_owned(),
            PropertyValue::Keyword(name.to_owned()),
        );
        style
    }

    fn with_property(mut style: ComputedStyle, name: &str, value: PropertyValue) -> ComputedStyle {
        style.properties.insert(name.to_owned(), value);
        style
    }

    #[test]
    fn name_parses_none_and_custom_idents() {
        assert_eq!(
            ViewTransitionName::parse(&PropertyValue::Keyword("none".to_owned())),
            Ok(ViewTransitionName::None)
        );
        assert_eq!(
            ViewTransitionName::parse(&PropertyValue::Keyword("hero".to_owned())),
            Ok(ViewTransitionName::Named("hero".to_owned()))
        );
        // CSS keyword matching is ASCII case-insensitive, so `None` is still the `none`
        // keyword rather than a custom ident.
        assert_eq!(
            ViewTransitionName::parse(&PropertyValue::Keyword("None".to_owned())),
            Ok(ViewTransitionName::None)
        );
    }

    #[test]
    fn reserved_and_css_wide_keywords_are_not_custom_idents() {
        for reserved in [
            "auto",
            "match-element",
            "default",
            "initial",
            "inherit",
            "unset",
            "revert",
            "revert-layer",
        ] {
            assert_eq!(
                ViewTransitionName::parse(&PropertyValue::Keyword(reserved.to_owned())),
                Err(InvalidViewTransitionName),
                "{reserved} must be excluded from <custom-ident>"
            );
        }
    }

    #[test]
    fn name_requires_a_single_ident_token_and_preserves_case() {
        let single = PropertyValue::Tokens(parse_component_values_str("Hero"));
        assert_eq!(
            ViewTransitionName::parse(&single),
            Ok(ViewTransitionName::Named("Hero".to_owned()))
        );
        let multiple = PropertyValue::Tokens(parse_component_values_str("hero card"));
        assert_eq!(
            ViewTransitionName::parse(&multiple),
            Err(InvalidViewTransitionName)
        );
        assert_eq!(
            ViewTransitionName::parse(&PropertyValue::Number(1.0)),
            Err(InvalidViewTransitionName)
        );
    }

    #[test]
    fn from_style_defaults_to_none_and_ignores_invalid_injected_values() {
        let mut style = ComputedStyle::default();
        assert_eq!(
            ViewTransitionName::from_style(&style),
            ViewTransitionName::None
        );
        style.properties.insert(
            "view-transition-name".to_owned(),
            PropertyValue::Keyword("hero".to_owned()),
        );
        assert_eq!(
            ViewTransitionName::from_style(&style),
            ViewTransitionName::Named("hero".to_owned())
        );
        // The cascade drops `auto`, so a computed style never really contains it; if an
        // embedder injects it anyway, the element does not participate.
        style.properties.insert(
            "view-transition-name".to_owned(),
            PropertyValue::Keyword("auto".to_owned()),
        );
        assert_eq!(
            ViewTransitionName::from_style(&style),
            ViewTransitionName::None
        );
    }

    #[test]
    fn capture_old_collects_named_styles_in_paint_order() {
        let hero = named_style("hero");
        let plain = ComputedStyle::default();
        let card = named_style("card");
        let mut capture = ViewTransitionCapture::new();
        let result = capture.capture_old([
            ViewTransitionStyle::from_style(&hero),
            ViewTransitionStyle::from_style(&plain),
            ViewTransitionStyle::from_style(&card),
        ]);
        assert!(result.is_ok());
        let names: Vec<&str> = capture
            .elements()
            .iter()
            .map(CapturedElement::name)
            .collect();
        assert_eq!(names, ["hero", "card"]);
        assert!(capture.elements()[0].has_old());
        assert!(!capture.elements()[0].has_new());
        assert!(capture.get("plain").is_none());
    }

    #[test]
    fn capture_new_pairs_old_and_appends_entry_names() {
        let hero_old = with_property(named_style("hero"), "opacity", PropertyValue::Number(0.5));
        let hero_new = with_property(named_style("hero"), "opacity", PropertyValue::Number(1.0));
        let dialog = named_style("dialog");

        let mut capture = ViewTransitionCapture::new();
        let old = capture.capture_old([ViewTransitionStyle::from_style(&hero_old)]);
        assert!(old.is_ok());
        let new = capture.capture_new([
            ViewTransitionStyle::from_style(&hero_new),
            ViewTransitionStyle::from_style(&dialog),
        ]);
        assert!(new.is_ok());

        let names: Vec<&str> = capture
            .elements()
            .iter()
            .map(CapturedElement::name)
            .collect();
        // New-only names are appended after old-state paint order (§7.3.2 step 7.7).
        assert_eq!(names, ["hero", "dialog"]);

        let hero = &capture.elements()[0];
        assert_eq!(hero.name(), "hero");
        assert_eq!(
            hero.old_state().map(|style| style.computed.get("opacity")),
            Some(Some(&PropertyValue::Number(0.5)))
        );
        assert_eq!(
            hero.new_state().map(|style| style.computed.get("opacity")),
            Some(Some(&PropertyValue::Number(1.0)))
        );
        assert!(!hero.old_is_only_child());
        assert!(!hero.new_is_only_child());

        let entry = &capture.elements()[1];
        assert_eq!(entry.name(), "dialog");
        assert!(!entry.has_old());
        assert!(entry.has_new());
        assert!(entry.new_is_only_child());
    }

    #[test]
    fn exit_only_name_keeps_old_snapshot_as_only_child() {
        let sidebar_old = named_style("sidebar");
        let mut capture = ViewTransitionCapture::new();
        let old = capture.capture_old([ViewTransitionStyle::from_style(&sidebar_old)]);
        assert!(old.is_ok());
        let new = capture.capture_new(std::iter::empty());
        assert!(new.is_ok());

        let sidebar = &capture.elements()[0];
        assert_eq!(sidebar.name(), "sidebar");
        assert!(sidebar.has_old());
        assert!(!sidebar.has_new());
        assert!(sidebar.old_is_only_child());
        assert!(!sidebar.new_is_only_child());
    }

    #[test]
    fn duplicate_names_abort_without_mutating_the_capture() {
        let hero_a = named_style("hero");
        let hero_b = named_style("hero");
        let mut capture = ViewTransitionCapture::new();
        let old = capture.capture_old([
            ViewTransitionStyle::from_style(&hero_a),
            ViewTransitionStyle::from_style(&hero_b),
        ]);
        assert_eq!(old, Err(CaptureError::DuplicateName("hero".to_owned())));
        assert!(capture.is_empty());

        // A duplicate in the new pass must not discard the already-captured old state.
        let hero_old = named_style("hero");
        let hero_new_a = named_style("hero");
        let hero_new_b = named_style("hero");
        let mut capture = ViewTransitionCapture::new();
        let old = capture.capture_old([ViewTransitionStyle::from_style(&hero_old)]);
        assert!(old.is_ok());
        let new = capture.capture_new([
            ViewTransitionStyle::from_style(&hero_new_a),
            ViewTransitionStyle::from_style(&hero_new_b),
        ]);
        assert_eq!(new, Err(CaptureError::DuplicateName("hero".to_owned())));
        let hero = &capture.elements()[0];
        assert_eq!(hero.name(), "hero");
        assert!(hero.has_old());
        assert!(!hero.has_new());
    }

    #[test]
    fn pseudo_tree_groups_captures_in_named_elements_order() {
        let hero_old = named_style("hero");
        let hero_new = named_style("hero");
        let dialog = named_style("dialog");
        let mut capture = ViewTransitionCapture::new();
        let old = capture.capture_old([ViewTransitionStyle::from_style(&hero_old)]);
        assert!(old.is_ok());
        let new = capture.capture_new([
            ViewTransitionStyle::from_style(&hero_new),
            ViewTransitionStyle::from_style(&dialog),
        ]);
        assert!(new.is_ok());

        let tree = capture.pseudo_tree();
        assert_eq!(tree.len(), 2);
        assert_eq!(tree.groups[0].name, "hero");
        assert_eq!(tree.groups[1].name, "dialog");
        assert!(tree.groups[0].has_old());
        assert!(tree.groups[0].has_new());
        assert!(tree.group("hero").is_some());
        assert!(tree.group("missing").is_none());

        let hero = &capture.elements()[0];
        assert_eq!(tree.groups[0].old, hero.old_state().cloned());
        assert_eq!(tree.groups[0].new, hero.new_state().cloned());
    }

    #[test]
    fn captured_style_exposes_spec_recorded_properties_with_initial_defaults() {
        let plain = CapturedStyle::new(&ComputedStyle::default());
        assert_eq!(plain.writing_mode(), "horizontal-tb");
        assert_eq!(plain.direction(), "ltr");
        assert_eq!(plain.text_orientation(), "mixed");
        assert_eq!(plain.mix_blend_mode(), "normal");
        assert_eq!(plain.backdrop_filter(), "none");
        assert_eq!(plain.color_scheme(), "normal");

        let mut style = ComputedStyle::default();
        style = with_property(
            style,
            "writing-mode",
            PropertyValue::Keyword("vertical-rl".to_owned()),
        );
        style = with_property(style, "direction", PropertyValue::Keyword("rtl".to_owned()));
        style = with_property(
            style,
            "text-orientation",
            PropertyValue::Keyword("upright".to_owned()),
        );
        style = with_property(
            style,
            "mix-blend-mode",
            PropertyValue::Keyword("multiply".to_owned()),
        );
        style = with_property(
            style,
            "backdrop-filter",
            PropertyValue::Tokens(parse_component_values_str("blur(2px)")),
        );
        style = with_property(
            style,
            "color-scheme",
            PropertyValue::Keyword("dark".to_owned()),
        );
        let captured = CapturedStyle::new(&style);
        assert_eq!(captured.writing_mode(), "vertical-rl");
        assert_eq!(captured.direction(), "rtl");
        assert_eq!(captured.text_orientation(), "upright");
        assert_eq!(captured.mix_blend_mode(), "multiply");
        assert_eq!(captured.backdrop_filter(), "blur(2px)");
        assert_eq!(captured.color_scheme(), "dark");
    }

    #[test]
    fn explicit_name_overrides_the_computed_property() {
        let style = ComputedStyle::default();
        let candidate = ViewTransitionStyle::named(ROOT_VIEW_TRANSITION_NAME, &style);
        assert_eq!(
            candidate.name,
            ViewTransitionName::Named(ROOT_VIEW_TRANSITION_NAME.to_owned())
        );
        let mut capture = ViewTransitionCapture::new();
        let old = capture.capture_old([candidate]);
        assert!(old.is_ok());
        assert!(capture.get(ROOT_VIEW_TRANSITION_NAME).is_some());
    }

    #[test]
    fn empty_capture_has_no_groups() {
        let capture = ViewTransitionCapture::new();
        assert!(capture.is_empty());
        let tree = capture.pseudo_tree();
        assert!(tree.is_empty());
        assert_eq!(tree.len(), 0);
    }
}
