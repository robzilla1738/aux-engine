//! CSS cascade sorting and shorthand expansion.
//!
//! Spec: CSS Cascading and Inheritance Level 5 §6 (cascade sorting), §6.4.3 (layers),
//! §6.4.1 (origins), CSS Cascade Level 6 §3.5.5 (scope proximity), and §4 (shorthands).

use ae_css::color::parse_color_from_values;
use ae_css::parser::{BlockKind, ComponentValue, RawDeclaration, parse_component_values_str};
use ae_css::selector::Specificity;
use ae_css::tokenizer::Token;

use crate::font_variant::{FONT_VARIANT_LONGHANDS, expand_font_variant};

/// Cascade origin of a declaration.
///
/// Spec: CSS Cascade Level 5 §6.4.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CascadeOrigin {
    /// User-agent stylesheet.
    UserAgent,
    /// User stylesheet.
    User,
    /// Author stylesheet.
    Author,
}

/// Declaration importance (`!important`).
///
/// Spec: CSS Cascade Level 5 §6.4.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Importance {
    /// Normal declaration.
    Normal,
    /// `!important` declaration.
    Important,
}

/// One declaration input to the cascade with full precedence metadata.
///
/// Spec: CSS Cascading and Inheritance Level 5 §6.1 — the criteria in descending order of
/// precedence are: origin/importance, context, element-attached styles, layers, specificity,
/// (Cascade 6: weak scope proximity), order of appearance.
#[derive(Debug, Clone)]
pub struct CascadeInput {
    /// Parsed declaration. Custom property names preserve case; standard property names are
    /// ASCII case-insensitive and normalized lowercase by the resolver.
    pub declaration: RawDeclaration,
    /// Cascade origin.
    pub origin: CascadeOrigin,
    /// Encapsulation order relative to the subject's own tree (zero).
    /// Reprojecting slots and hosted shadow trees add positive inward levels;
    /// shadow parts use negative outward levels. Normal declarations prefer the
    /// smaller (more outward) context and important declarations reverse that.
    pub context_depth: isize,
    /// Whether the declaration is element-attached (style attribute) rather than mapped
    /// through a style rule. Element-attached declarations beat rule-mapped declarations of
    /// the same origin and importance before layers are even consulted (§6.1 criterion 3).
    pub element_attached: bool,
    /// Positional layer segments including the trailing implicit-sub-layer marker
    /// ([`LAYER_IMPLICIT`]). Empty positions are impossible; unlayered declarations use
    /// `vec![LAYER_IMPLICIT]` (the implicit outer layer). Compared lexicographically:
    /// later positions win for normal declarations, earlier positions win for important
    /// ones (§6.4.3 reversal).
    pub layer_position: Vec<u32>,
    /// Selector specificity of the winning selector; zero for element-attached declarations
    /// because they win or lose on the element-attached criterion, never on specificity.
    pub specificity: Specificity,
    /// `@scope` proximity: number of element hops from the *innermost* scoping root to the
    /// element (CSS Cascade 6 §3.5.5). `None` for unscoped declarations, which compare as
    /// infinite proximity — a scoped declaration therefore wins specificity ties against
    /// unscoped ones regardless of source order.
    pub proximity: Option<u32>,
    /// Document order of appearance. Composite: sheet ordinal in the high 32 bits, order
    /// within the sheet in the low 32 bits, so independent sheets concatenate rather than
    /// compare per-sheet ordinals in isolation.
    pub order: u64,
    /// Position in the rule's declaration block. Deferred shorthands retain
    /// this position when substitution expands them after ordinary longhands.
    pub declaration_index: usize,
    /// Longhand expanded from the `all` shorthand. After `var()` substitution the value
    /// must be a CSS-wide keyword; anything else invalidates the longhand at computed-value
    /// time instead of being re-parsed against that longhand's grammar.
    ///
    /// Spec: CSS Cascade Level 5 §3.3.
    pub css_wide_only: bool,
    /// Shorthand whose shape depends on substituted `var()` tokens. The cascade keeps the
    /// original declaration and expands it only after custom properties are known.
    ///
    /// Spec: CSS Custom Properties Level 1 §3.2.
    pub deferred_shorthand: Option<DeferredShorthand>,
    /// Precomputed static value for grammar-validated, variable-free, keyword-free
    /// stylesheet declarations. Avoids per-element re-validation and re-computation.
    pub(crate) precomputed: Option<crate::computed::PropertyValue>,
}

/// Shorthand held until `var()` substitution can see the real value.
///
/// Spec: CSS Custom Properties Level 1 §3.2 — a shorthand is substituted and validated as
/// one value, then split into longhands. Splitting first copies an unresolved `var()` onto
/// every longhand and rejects values whose shape needs more than one component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeferredShorthand {
    /// Four-edge box (`margin`, `padding`, `inset`, border longhand groups).
    Edges([&'static str; 4]),
    /// Two-value shorthand (`gap`, `overflow`, `place-*`, logical insets).
    Pair([&'static str; 2]),
    /// Physical border shorthand, with image resets only for `border`.
    Border(&'static [&'static str]),
    /// `background`, expanded into every background longhand after substitution.
    Background,
    /// `font`, expanded into the font longhands it sets and the ones it resets.
    Font,
    /// `font-synthesis`, expanded into weight, style, small-caps, and position.
    ///
    /// Spec: CSS Fonts Level 4 §7.3.
    FontSynthesis,
    /// `font-variant`, expanded into its seven longhands (CSS Fonts 4 §6.11).
    FontVariant,
    /// `text-decoration`, expanded into the four text-decoration longhands.
    TextDecoration,
    /// `list-style`, expanded into type, position, and image.
    ListStyle,
    /// `transition`, expanded into property, duration, timing-function, and delay.
    Transition,
    /// `flex`, expanded into `flex-grow`, `flex-shrink`, and `flex-basis`.
    Flex,
    /// `flex-flow`, expanded into `flex-direction` and `flex-wrap`.
    FlexFlow,
    /// `container`, expanded into `container-name` and `container-type`.
    ///
    /// Spec: CSS Conditional Rules Level 5 §5.1.2.
    Container,
    /// `grid-template`, expanded into `grid-template-rows`, `grid-template-columns`,
    /// and `grid-template-areas`.
    ///
    /// Spec: CSS Grid Layout Level 2 §7.4.
    GridTemplate,
    /// `grid`, expanded into the six explicit-template and auto-placement longhands.
    ///
    /// Spec: CSS Grid Layout Level 2 §7.5.
    Grid,
    /// `grid-column`, expanded into `grid-column-start` and `grid-column-end`.
    ///
    /// Spec: CSS Grid Layout Level 1 §8.4.
    GridColumn,
    /// `grid-row`, expanded into `grid-row-start` and `grid-row-end`.
    ///
    /// Spec: CSS Grid Layout Level 1 §8.4.
    GridRow,
    /// `grid-area`, expanded into `grid-row-start`, `grid-column-start`,
    /// `grid-row-end`, and `grid-column-end`.
    ///
    /// Spec: CSS Grid Layout Level 1 §8.4.
    GridArea,
}

/// Longhands written by a supported `background` expansion, in reset order.
pub const BACKGROUND_LONGHANDS: [&str; 8] = [
    "background-image",
    "background-position",
    "background-size",
    "background-repeat",
    "background-attachment",
    "background-origin",
    "background-clip",
    "background-color",
];

const BACKGROUND_INITIAL: [&str; 8] = [
    "none",
    "0% 0%",
    "auto",
    "repeat",
    "scroll",
    "padding-box",
    "border-box",
    "transparent",
];

/// Shorthand form for `name`, when this engine expands it.
///
/// Names that are not pending-substitution shorthands return `None` (`all` is expanded
/// immediately because its grammar does not depend on the substituted shape).
#[must_use]
pub fn deferred_shorthand(name: &str) -> Option<DeferredShorthand> {
    match name {
        "margin" => Some(DeferredShorthand::Edges([
            "margin-top",
            "margin-right",
            "margin-bottom",
            "margin-left",
        ])),
        "padding" => Some(DeferredShorthand::Edges([
            "padding-top",
            "padding-right",
            "padding-bottom",
            "padding-left",
        ])),
        "inset" => Some(DeferredShorthand::Edges(["top", "right", "bottom", "left"])),
        "border" => Some(DeferredShorthand::Border(&BORDER_LONGHANDS)),
        "border-top" => Some(DeferredShorthand::Border(&BORDER_LONGHANDS[..3])),
        "border-right" => Some(DeferredShorthand::Border(&BORDER_LONGHANDS[3..6])),
        "border-bottom" => Some(DeferredShorthand::Border(&BORDER_LONGHANDS[6..9])),
        "border-left" => Some(DeferredShorthand::Border(&BORDER_LONGHANDS[9..12])),
        "border-width" => Some(DeferredShorthand::Edges([
            "border-top-width",
            "border-right-width",
            "border-bottom-width",
            "border-left-width",
        ])),
        "border-style" => Some(DeferredShorthand::Edges([
            "border-top-style",
            "border-right-style",
            "border-bottom-style",
            "border-left-style",
        ])),
        "border-color" => Some(DeferredShorthand::Edges([
            "border-top-color",
            "border-right-color",
            "border-bottom-color",
            "border-left-color",
        ])),
        "overflow" => Some(DeferredShorthand::Pair(["overflow-x", "overflow-y"])),
        "overscroll-behavior" => Some(DeferredShorthand::Pair([
            "overscroll-behavior-x",
            "overscroll-behavior-y",
        ])),
        "gap" => Some(DeferredShorthand::Pair(["row-gap", "column-gap"])),
        "margin-inline" => Some(DeferredShorthand::Pair([
            "margin-inline-start",
            "margin-inline-end",
        ])),
        "margin-block" => Some(DeferredShorthand::Pair([
            "margin-block-start",
            "margin-block-end",
        ])),
        "padding-inline" => Some(DeferredShorthand::Pair([
            "padding-inline-start",
            "padding-inline-end",
        ])),
        "padding-block" => Some(DeferredShorthand::Pair([
            "padding-block-start",
            "padding-block-end",
        ])),
        "inset-inline" => Some(DeferredShorthand::Pair([
            "inset-inline-start",
            "inset-inline-end",
        ])),
        "inset-block" => Some(DeferredShorthand::Pair([
            "inset-block-start",
            "inset-block-end",
        ])),
        "place-content" => Some(DeferredShorthand::Pair([
            "align-content",
            "justify-content",
        ])),
        "place-items" => Some(DeferredShorthand::Pair(["align-items", "justify-items"])),
        "place-self" => Some(DeferredShorthand::Pair(["align-self", "justify-self"])),
        "background" => Some(DeferredShorthand::Background),
        "font" => Some(DeferredShorthand::Font),
        "font-synthesis" => Some(DeferredShorthand::FontSynthesis),
        "font-variant" => Some(DeferredShorthand::FontVariant),
        "text-decoration" => Some(DeferredShorthand::TextDecoration),
        "list-style" => Some(DeferredShorthand::ListStyle),
        "transition" => Some(DeferredShorthand::Transition),
        "flex" => Some(DeferredShorthand::Flex),
        "flex-flow" => Some(DeferredShorthand::FlexFlow),
        "container" => Some(DeferredShorthand::Container),
        "grid-template" => Some(DeferredShorthand::GridTemplate),
        "grid" => Some(DeferredShorthand::Grid),
        "grid-column" => Some(DeferredShorthand::GridColumn),
        "grid-row" => Some(DeferredShorthand::GridRow),
        "grid-area" => Some(DeferredShorthand::GridArea),
        _ => None,
    }
}

impl DeferredShorthand {
    /// Longhands this shorthand writes, including resets for omitted components.
    #[must_use]
    pub fn longhands(self) -> Vec<&'static str> {
        match self {
            Self::Edges(names) => names.to_vec(),
            Self::Pair(names) => names.to_vec(),
            Self::Border(names) => names.to_vec(),
            Self::Background => BACKGROUND_LONGHANDS.to_vec(),
            Self::Font => FONT_LONGHANDS
                .into_iter()
                .chain(FONT_RESETS.into_iter().map(|(name, _)| name))
                .collect(),
            Self::FontSynthesis => FONT_SYNTHESIS_LONGHANDS.to_vec(),
            Self::FontVariant => FONT_VARIANT_LONGHANDS.to_vec(),
            Self::TextDecoration => TEXT_DECORATION_LONGHANDS.to_vec(),
            Self::ListStyle => LIST_STYLE_LONGHANDS.to_vec(),
            Self::Transition => TRANSITION_LONGHANDS.to_vec(),
            Self::Flex => FLEX_LONGHANDS.to_vec(),
            Self::FlexFlow => FLEX_FLOW_LONGHANDS.to_vec(),
            Self::Container => CONTAINER_LONGHANDS.to_vec(),
            Self::GridTemplate => GRID_TEMPLATE_LONGHANDS.to_vec(),
            Self::Grid => GRID_LONGHANDS.to_vec(),
            Self::GridColumn => GRID_COLUMN_LONGHANDS.to_vec(),
            Self::GridRow => GRID_ROW_LONGHANDS.to_vec(),
            Self::GridArea => GRID_AREA_LONGHANDS.to_vec(),
        }
    }
}

/// Layer-position sentinel sorting after every explicit nested layer at its level.
///
/// Spec: CSS Cascade Level 5 §6.4.3 — within each layer, nested layers sort in appearance
/// order and the layer's own unlayered rules form an implicit sub-layer *after* them; the
/// implicit outer layer sorts after all explicit outer layers.
pub const LAYER_IMPLICIT: u32 = u32::MAX;

impl CascadeInput {
    fn importance(&self) -> Importance {
        if self.declaration.important {
            Importance::Important
        } else {
            Importance::Normal
        }
    }

    /// Origin/importance rank: higher wins. Animations and transitions are not yet part of
    /// the cascade (they belong to the animation milestone), so the static ranks are:
    /// UA normal 0 < user normal 1 < author normal 2 < author important 3
    /// < user important 4 < UA important 5.
    ///
    /// Spec: CSS Cascade Level 5 §6.1 criterion 1.
    fn origin_rank(&self) -> u8 {
        match (self.origin, self.importance()) {
            (CascadeOrigin::UserAgent, Importance::Normal) => 0,
            (CascadeOrigin::User, Importance::Normal) => 1,
            (CascadeOrigin::Author, Importance::Normal) => 2,
            (CascadeOrigin::Author, Importance::Important) => 3,
            (CascadeOrigin::User, Importance::Important) => 4,
            (CascadeOrigin::UserAgent, Importance::Important) => 5,
        }
    }

    /// Compares cascade precedence exactly per CSS Cascade Level 5 §6.1 and Level 6 §3.5.5.
    /// Returns [`std::cmp::Ordering::Greater`] when `self` wins over `other`.
    ///
    /// Compare the layer slot first, then specificity, scope proximity and order.
    #[must_use]
    pub fn compare_precedence(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let ordering = self.compare_layer_slot(other);
        if ordering != Ordering::Equal {
            return ordering;
        }
        // 5. Specificity.
        let ordering = self.specificity.cmp(&other.specificity);
        if ordering != Ordering::Equal {
            return ordering;
        }
        // 6. Weak scope proximity (CSS Cascade 6 §3.5.5): fewer hops from the innermost
        // scoping root wins. Unscoped declarations have infinite proximity, so any scoped
        // declaration wins a specificity tie against an unscoped one even when the unscoped
        // rule is later in source order.
        let mine = self.proximity.unwrap_or(u32::MAX);
        let theirs = other.proximity.unwrap_or(u32::MAX);
        let ordering = theirs.cmp(&mine);
        if ordering != Ordering::Equal {
            return ordering;
        }
        // 7. Order of appearance: later wins.
        self.order
            .cmp(&other.order)
            .then_with(|| self.declaration_index.cmp(&other.declaration_index))
    }

    /// Origin, importance, context, element-attached, and layer position. Stops before specificity.
    ///
    /// Spec: CSS Cascade Level 5 §7.3.5 — important `revert-layer` filters the open interval
    /// between a layer's important slot and the same layer's normal slot.
    #[must_use]
    pub fn compare_layer_slot(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let ordering = self.origin_rank().cmp(&other.origin_rank());
        if ordering != Ordering::Equal {
            return ordering;
        }
        // CSS Cascade 5 §6.1 criterion 2. Normal declarations from the outer
        // tree win. Important declarations reverse this before inline style.
        let context = self.context_depth.cmp(&other.context_depth);
        if context != Ordering::Equal {
            return if self.declaration.important {
                context
            } else {
                context.reverse()
            };
        }
        let ordering = self.element_attached.cmp(&other.element_attached);
        if ordering != Ordering::Equal {
            return ordering;
        }
        let ordering = compare_layer_positions(&self.layer_position, &other.layer_position);
        if self.importance() == Importance::Important {
            ordering.reverse()
        } else {
            ordering
        }
    }
}

/// Whether `input` survives rolling back a `revert-rule` declaration at `winner`.
///
/// Spec: CSS Cascade Level 6 §5 (the `revert-rule` keyword) — the cascaded value is
/// recomputed "as if the current style rule had not been present": every declaration from
/// that declaration block is removed and the cascade runs again, so another rule in the same
/// layer, a rule in another layer, a lower origin, or defaulting supplies the value. A chain
/// of `revert-rule` winners therefore unwinds one rule at a time.
///
/// Rule identity is the cascade order key. [`CascadeInput::order`] is
/// `sheet ordinal << 32 | rule source order` and one style rule (one declaration block) has
/// one source order, so equal `(origin, order)` values mean "the same rule". Every
/// element-attached declaration of one element shares `u64::MAX`, which is exactly the single
/// `style` attribute rule that Cascade 6 §5 also reverts as a unit.
#[must_use]
pub(crate) fn keep_for_revert_rule(input: &CascadeInput, winner: &CascadeInput) -> bool {
    input.origin != winner.origin
        || input.context_depth != winner.context_depth
        || input.order != winner.order
}

/// Lexicographic comparison of layer positions, treating missing trailing segments as
/// implicitly smaller (a parent layer's own content always sits in its implicit sub-layer,
/// which sorts after nested layers — so positions are always fully terminated with
/// [`LAYER_IMPLICIT`] by construction and plain lexicographic order is exactly the flat
/// order of CSS Cascade 5 §6.4.3).
fn compare_layer_positions(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
    a.cmp(b)
}

/// Result of cascading one property: the winning input.
#[derive(Debug, Clone)]
pub struct CascadedProperty {
    /// Winning declaration.
    pub input: CascadeInput,
}

#[inline]
fn same_property_name(a: &str, b: &str) -> bool {
    if a.starts_with("--") || b.starts_with("--") {
        a == b
    } else {
        a.eq_ignore_ascii_case(b)
    }
}

/// Runs the cascade: for each property, selects the highest-precedence declaration.
///
/// Spec: CSS Cascade Level 5 §6.1 — "the cascade takes an unordered list of declared values
/// and outputs a single cascaded value per property."
///
/// Standard property names are matched ASCII case-insensitively; custom property names are
/// case-sensitive per CSS Custom Properties Level 1 §2.1 and are never folded.
#[must_use]
pub fn cascade_declarations(inputs: &[CascadeInput]) -> Vec<CascadedProperty> {
    let mut winners: Vec<(&str, usize)> = Vec::new();
    for (idx, input) in inputs.iter().enumerate() {
        let name = input.declaration.name.as_str();
        match winners
            .iter_mut()
            .find(|(n, _)| same_property_name(n, name))
        {
            Some((_, best_idx)) => {
                let best = &inputs[*best_idx];
                // `>=` semantics are encoded inside compare_precedence through order of
                // appearance: strictly winning candidates replace the incumbent, exact ties
                // are impossible because order is unique per declaration run.
                if input.compare_precedence(best) != std::cmp::Ordering::Less {
                    *best_idx = idx;
                }
            }
            None => winners.push((name, idx)),
        }
    }
    winners.sort_by_key(|(_, idx)| inputs[*idx].order);
    winners
        .into_iter()
        .map(|(_, idx)| CascadedProperty {
            input: inputs[idx].clone(),
        })
        .collect()
}

/// Spec: CSS Animations 1 §4.9 and CSS Cascade 5 §§4, 6.1. The animation
/// sampler retains the shorthand's token stream (including omitted components
/// and comma lists). Only higher-precedence longhands may override its values.
pub(crate) fn apply_animation_resets(winners: &mut Vec<CascadedProperty>) {
    let Some(shorthand) = winners.iter().find(|winner| {
        winner
            .input
            .declaration
            .name
            .eq_ignore_ascii_case("animation")
    }) else {
        return;
    };
    // Record at most eight positions instead of cloning a potentially large
    // shorthand token stream. Removing in reverse preserves the other winners.
    let mut reset = Vec::new();
    for (index, winner) in winners.iter().enumerate() {
        if is_animation_longhand(&winner.input.declaration.name)
            && shorthand.input.compare_precedence(&winner.input).is_gt()
        {
            reset.push(index);
        }
    }
    for index in reset.into_iter().rev() {
        winners.remove(index);
    }
}

fn is_animation_longhand(name: &str) -> bool {
    [
        "animation-name",
        "animation-duration",
        "animation-timing-function",
        "animation-iteration-count",
        "animation-direction",
        "animation-play-state",
        "animation-delay",
        "animation-fill-mode",
        "animation-timeline",
    ]
    .iter()
    .any(|longhand| name.eq_ignore_ascii_case(longhand))
}

/// Cascade map key for a property name: custom properties are case-sensitive, everything
/// else is ASCII-insensitive.
///
/// Spec: CSS Custom Properties Level 1 §2.1 — "custom property names are case-sensitive".
#[must_use]
pub fn cascade_property_key(name: &str) -> String {
    if name.starts_with("--") {
        name.to_owned()
    } else {
        name.to_ascii_lowercase()
    }
}

/// Expands the well-defined multi-longhand shorthands in a declaration list.
///
/// Spec: CSS Cascade Level 5 §4 — a shorthand is expanded to its longhands before the
/// cascade. If any component is unparseable, or a CSS-wide keyword is mixed with other
/// components, the whole declaration is dropped and never half-applied.
///
/// A shorthand whose value contains `var()` is left intact ([`deferred_shorthand`]). Its
/// shape is known only after substitution (CSS Custom Properties Level 1 §3.2). `all` is
/// still expanded immediately: its grammar is a CSS-wide keyword regardless of `var()`.
/// `background` expands when the value is a CSS-wide keyword, `none`, or a single color,
/// and resets every background longhand the value omits.
#[must_use]
pub fn expand_shorthands(declarations: &[RawDeclaration]) -> Vec<RawDeclaration> {
    let mut out = Vec::new();
    for declaration in declarations {
        let name = declaration.name.to_ascii_lowercase();
        if name == "all" {
            expand_all(declaration, &mut out);
            continue;
        }
        if let Some(kind) = deferred_shorthand(&name) {
            if crate::properties::contains_var_reference_pub(&declaration.value) {
                out.push(declaration.clone());
            } else {
                expand_resolved_shorthand(kind, declaration, &mut out);
            }
            continue;
        }
        out.push(declaration.clone());
    }
    out
}

fn expand_all(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    // CSS Cascade 5 §3.3: `all` resets every longhand except `direction`/`unicode-bidi`
    // and custom properties. Anything other than a CSS-wide keyword (or `var()`) drops.
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    let keyword_ok = crate::properties::is_cascade_wide_keyword(trimmed)
        || crate::properties::contains_var_reference_pub(trimmed);
    if !keyword_ok {
        return;
    }
    for longhand in crate::properties::all_longhand_names() {
        out.push(RawDeclaration {
            name: (*longhand).to_owned(),
            value: trimmed.to_vec(),
            important: declaration.important,
        });
    }
}

fn expand_resolved_shorthand(
    kind: DeferredShorthand,
    declaration: &RawDeclaration,
    out: &mut Vec<RawDeclaration>,
) {
    match kind {
        DeferredShorthand::Edges(longhands) => expand_box4(declaration, &longhands, out),
        DeferredShorthand::Pair(longhands) => expand_two(declaration, &longhands, out),
        DeferredShorthand::Border(names) => expand_border(declaration, names, out),
        DeferredShorthand::Background => expand_background(declaration, out),
        DeferredShorthand::Font => expand_font(declaration, out),
        DeferredShorthand::FontSynthesis => expand_font_synthesis(declaration, out),
        DeferredShorthand::FontVariant => expand_font_variant(declaration, out),
        DeferredShorthand::TextDecoration => expand_text_decoration(declaration, out),
        DeferredShorthand::ListStyle => expand_list_style(declaration, out),
        DeferredShorthand::Transition => expand_transition(declaration, out),
        DeferredShorthand::Flex => expand_flex(declaration, out),
        DeferredShorthand::FlexFlow => expand_flex_flow(declaration, out),
        DeferredShorthand::Container => expand_container(declaration, out),
        DeferredShorthand::GridTemplate => expand_grid_template(declaration, out),
        DeferredShorthand::Grid => expand_grid(declaration, out),
        DeferredShorthand::GridColumn => {
            expand_grid_line_pair(declaration, &GRID_COLUMN_LONGHANDS, out);
        }
        DeferredShorthand::GridRow => expand_grid_line_pair(declaration, &GRID_ROW_LONGHANDS, out),
        DeferredShorthand::GridArea => expand_grid_area(declaration, out),
    }
}

/// Longhands written by `grid-column` (CSS Grid Layout 1 §8.4).
const GRID_COLUMN_LONGHANDS: [&str; 2] = ["grid-column-start", "grid-column-end"];

/// Longhands written by `grid-row` (CSS Grid Layout 1 §8.4).
const GRID_ROW_LONGHANDS: [&str; 2] = ["grid-row-start", "grid-row-end"];

/// Longhands written by `grid-area`, in spec order (CSS Grid Layout 1 §8.4).
const GRID_AREA_LONGHANDS: [&str; 4] = [
    "grid-row-start",
    "grid-column-start",
    "grid-row-end",
    "grid-column-end",
];

/// Omitted grid-line mirror rule (CSS Grid Layout 1 §8.4): if the mirrored
/// component is a single bare `<custom-ident>` (not `auto`, `span`, or a
/// CSS-wide keyword), repeat it; otherwise default to `auto`.
fn omitted_grid_line_tokens(source: &[ComponentValue]) -> Vec<ComponentValue> {
    if let [ComponentValue::PreservedToken(Token::Ident(ident))] = source
        && !ident.eq_ignore_ascii_case("auto")
        && !ident.eq_ignore_ascii_case("span")
        && !crate::properties::is_cascade_wide_keyword(source)
    {
        return source.to_vec();
    }
    ident_tokens("auto")
}

/// Expands `grid-column` or `grid-row` (`<grid-line> [ / <grid-line> ]?`).
///
/// Spec: CSS Grid Layout Level 1 §8.4.
fn expand_grid_line_pair(
    declaration: &RawDeclaration,
    longhands: &[&str; 2],
    out: &mut Vec<RawDeclaration>,
) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in longhands {
            out.push(RawDeclaration {
                name: (*name).to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let Ok((start, end_opt)) = split_single_top_level_slash(trimmed) else {
        return;
    };
    if start.is_empty() {
        return;
    }
    let end = match end_opt {
        Some([]) => return,
        Some(rhs) => rhs.to_vec(),
        None => omitted_grid_line_tokens(start),
    };
    for (name, value) in [(longhands[0], start.to_vec()), (longhands[1], end)] {
        out.push(RawDeclaration {
            name: name.to_owned(),
            value,
            important: declaration.important,
        });
    }
}

/// Expands `grid-area` (`<grid-line> [ / <grid-line> ]{0,3}`).
///
/// Spec: CSS Grid Layout Level 1 §8.4.
fn expand_grid_area(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in GRID_AREA_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let mut parts: Vec<&[ComponentValue]> = Vec::new();
    let mut start = 0_usize;
    for (idx, item) in trimmed.iter().enumerate() {
        if matches!(item, ComponentValue::PreservedToken(Token::Delim('/'))) {
            let segment = ae_css::parser::trim_whitespace_slice(&trimmed[start..idx]);
            if segment.is_empty() || parts.len() == 3 {
                return;
            }
            parts.push(segment);
            start = idx + 1;
        }
    }
    let tail = ae_css::parser::trim_whitespace_slice(&trimmed[start..]);
    if tail.is_empty() {
        return;
    }
    parts.push(tail);
    let row_start = parts[0].to_vec();
    let col_start = parts
        .get(1)
        .map_or_else(|| omitted_grid_line_tokens(&row_start), |p| p.to_vec());
    let row_end = parts
        .get(2)
        .map_or_else(|| omitted_grid_line_tokens(&row_start), |p| p.to_vec());
    let col_end = parts
        .get(3)
        .map_or_else(|| omitted_grid_line_tokens(&col_start), |p| p.to_vec());
    for (name, value) in [
        (GRID_AREA_LONGHANDS[0], row_start),
        (GRID_AREA_LONGHANDS[1], col_start),
        (GRID_AREA_LONGHANDS[2], row_end),
        (GRID_AREA_LONGHANDS[3], col_end),
    ] {
        out.push(RawDeclaration {
            name: name.to_owned(),
            value,
            important: declaration.important,
        });
    }
}

/// Longhands written by `grid-template`, in reset order (CSS Grid Layout 2 §7.4).
const GRID_TEMPLATE_LONGHANDS: [&str; 3] = [
    "grid-template-rows",
    "grid-template-columns",
    "grid-template-areas",
];

/// Longhands written by `grid`, in reset order (CSS Grid Layout 2 §7.5).
const GRID_LONGHANDS: [&str; 6] = [
    "grid-template-rows",
    "grid-template-columns",
    "grid-template-areas",
    "grid-auto-rows",
    "grid-auto-columns",
    "grid-auto-flow",
];

fn ident_tokens(ident: &str) -> Vec<ComponentValue> {
    vec![ComponentValue::PreservedToken(Token::Ident(
        ident.to_owned(),
    ))]
}

fn split_single_top_level_slash(
    tokens: &[ComponentValue],
) -> Result<(&[ComponentValue], Option<&[ComponentValue]>), ()> {
    let mut slash_pos = None;
    for (idx, item) in tokens.iter().enumerate() {
        if matches!(item, ComponentValue::PreservedToken(Token::Delim('/'))) {
            if slash_pos.is_some() {
                return Err(());
            }
            slash_pos = Some(idx);
        }
    }
    match slash_pos {
        Some(pos) => Ok((
            ae_css::parser::trim_whitespace_slice(&tokens[..pos]),
            Some(ae_css::parser::trim_whitespace_slice(&tokens[pos + 1..])),
        )),
        None => Ok((tokens, None)),
    }
}

fn push_separated(target: &mut Vec<ComponentValue>, item: ComponentValue) {
    if !target.is_empty() {
        target.push(ComponentValue::PreservedToken(Token::Whitespace));
    }
    target.push(item);
}

fn contains_repeat_function(tokens: &[ComponentValue]) -> bool {
    tokens.iter().any(|item| {
        matches!(
            item,
            ComponentValue::Function { name, .. } if name.eq_ignore_ascii_case("repeat")
        )
    })
}

fn is_single_ident(tokens: &[ComponentValue], expected: &str) -> bool {
    matches!(
        tokens,
        [ComponentValue::PreservedToken(Token::Ident(kw))] if kw.eq_ignore_ascii_case(expected)
    )
}

/// Parses a `grid-template` value into `(rows, columns, areas)` longhand token lists.
///
/// Spec: CSS Grid Layout Level 2 §7.4 (`none | <'grid-template-rows'> / <'grid-template-columns'>
/// | [ <line-names>? <string> <track-size>? <line-names>? ]+ [ / <explicit-track-list> ]?`).
fn parse_grid_template_values(
    trimmed: &[ComponentValue],
) -> Option<(
    Vec<ComponentValue>,
    Vec<ComponentValue>,
    Vec<ComponentValue>,
)> {
    if trimmed.is_empty() {
        return None;
    }
    if is_single_ident(trimmed, "none") {
        return Some((
            ident_tokens("none"),
            ident_tokens("none"),
            ident_tokens("none"),
        ));
    }
    let (left, right_opt) = split_single_top_level_slash(trimmed).ok()?;
    if left.is_empty() {
        return None;
    }
    let has_string = left
        .iter()
        .any(|cv| matches!(cv, ComponentValue::PreservedToken(Token::String(_))));
    if !has_string {
        let right = right_opt?;
        if right.is_empty()
            || !crate::properties::validate_declaration_value("grid-template-rows", left)
            || !crate::properties::validate_declaration_value("grid-template-columns", right)
        {
            return None;
        }
        return Some((left.to_vec(), right.to_vec(), ident_tokens("none")));
    }
    parse_grid_template_areas_form(left, right_opt)
}

fn merge_line_names(pending: &mut Option<Vec<ComponentValue>>, extra: &[ComponentValue]) {
    match pending {
        Some(existing) => {
            if !existing.is_empty() && !extra.is_empty() {
                existing.push(ComponentValue::PreservedToken(Token::Whitespace));
            }
            existing.extend(extra.iter().cloned());
        }
        None => *pending = Some(extra.to_vec()),
    }
}

fn push_line_names(rows_tokens: &mut Vec<ComponentValue>, names: Vec<ComponentValue>) {
    push_separated(
        rows_tokens,
        ComponentValue::SimpleBlock {
            kind: BlockKind::Square,
            value: names,
        },
    );
}

/// Parses the ASCII-art `<string>` form of `grid-template` (CSS Grid 2 §7.4).
fn parse_grid_template_areas_form(
    left: &[ComponentValue],
    right_opt: Option<&[ComponentValue]>,
) -> Option<(
    Vec<ComponentValue>,
    Vec<ComponentValue>,
    Vec<ComponentValue>,
)> {
    let items: Vec<&ComponentValue> = left
        .iter()
        .filter(|cv| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let mut rows_tokens = Vec::new();
    let mut areas_tokens = Vec::new();
    let mut pending_names: Option<Vec<ComponentValue>> = None;
    let mut i = 0usize;
    while i < items.len() {
        if let ComponentValue::SimpleBlock {
            kind: BlockKind::Square,
            value,
        } = items[i]
        {
            merge_line_names(&mut pending_names, value);
            i += 1;
        }
        let Some(row_string @ ComponentValue::PreservedToken(Token::String(_))) = items.get(i)
        else {
            return None;
        };
        if let Some(names) = pending_names.take() {
            push_line_names(&mut rows_tokens, names);
        }
        push_separated(&mut areas_tokens, (*row_string).clone());
        i += 1;

        if let Some(&next) = items.get(i)
            && !matches!(
                next,
                ComponentValue::PreservedToken(Token::String(_))
                    | ComponentValue::SimpleBlock {
                        kind: BlockKind::Square,
                        ..
                    }
            )
        {
            if contains_repeat_function(std::slice::from_ref(next))
                || !crate::properties::validate_declaration_value(
                    "grid-auto-rows",
                    std::slice::from_ref(next),
                )
            {
                return None;
            }
            push_separated(&mut rows_tokens, next.clone());
            i += 1;
        } else {
            push_separated(
                &mut rows_tokens,
                ComponentValue::PreservedToken(Token::Ident("auto".to_owned())),
            );
        }

        if let Some(ComponentValue::SimpleBlock {
            kind: BlockKind::Square,
            value,
        }) = items.get(i)
        {
            pending_names = Some(value.clone());
            i += 1;
        }
    }
    if let Some(names) = pending_names {
        push_line_names(&mut rows_tokens, names);
    }
    if areas_tokens.is_empty()
        || !crate::properties::validate_declaration_value("grid-template-areas", &areas_tokens)
    {
        return None;
    }

    let columns_tokens = match right_opt {
        None => ident_tokens("none"),
        Some(right) => {
            if right.is_empty()
                || is_single_ident(right, "none")
                || is_single_ident(right, "subgrid")
                || is_single_ident(right, "masonry")
                || contains_repeat_function(right)
                || !crate::properties::validate_declaration_value("grid-template-columns", right)
            {
                return None;
            }
            right.to_vec()
        }
    };
    Some((rows_tokens, columns_tokens, areas_tokens))
}

fn starts_with_auto_flow_or_dense(tokens: &[ComponentValue]) -> bool {
    matches!(
        tokens.first(),
        Some(ComponentValue::PreservedToken(Token::Ident(kw)))
            if kw.eq_ignore_ascii_case("auto-flow") || kw.eq_ignore_ascii_case("dense")
    )
}

/// Parses `[ auto-flow && dense? ] <'grid-auto-*'>?`, returning `(dense, auto_tracks)`.
fn parse_auto_flow_side(tokens: &[ComponentValue]) -> Option<(bool, Vec<ComponentValue>)> {
    let non_ws: Vec<(usize, &ComponentValue)> = tokens
        .iter()
        .enumerate()
        .filter(|(_, cv)| !matches!(cv, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    if non_ws.is_empty() {
        return None;
    }
    let is_ident = |cv: &ComponentValue, expected: &str| {
        matches!(
            cv,
            ComponentValue::PreservedToken(Token::Ident(kw)) if kw.eq_ignore_ascii_case(expected)
        )
    };
    let (dense, consumed) = if is_ident(non_ws[0].1, "auto-flow") {
        if non_ws.len() >= 2 && is_ident(non_ws[1].1, "dense") {
            (true, 2usize)
        } else {
            (false, 1usize)
        }
    } else if is_ident(non_ws[0].1, "dense") {
        if non_ws.len() >= 2 && is_ident(non_ws[1].1, "auto-flow") {
            (true, 2usize)
        } else {
            return None;
        }
    } else {
        return None;
    };

    let auto_tracks = if consumed == non_ws.len() {
        ident_tokens("auto")
    } else {
        let rest_start = non_ws[consumed - 1].0 + 1;
        let rest = ae_css::parser::trim_whitespace_slice(&tokens[rest_start..]);
        if rest.is_empty() || !crate::properties::validate_declaration_value("grid-auto-rows", rest)
        {
            return None;
        }
        rest.to_vec()
    };
    Some((dense, auto_tracks))
}

fn auto_flow_tokens(axis: &str, dense: bool) -> Vec<ComponentValue> {
    if dense {
        vec![
            ComponentValue::PreservedToken(Token::Ident(axis.to_owned())),
            ComponentValue::PreservedToken(Token::Whitespace),
            ComponentValue::PreservedToken(Token::Ident("dense".to_owned())),
        ]
    } else {
        ident_tokens(axis)
    }
}

/// Expands `grid-template` into `grid-template-rows`, `grid-template-columns`,
/// and `grid-template-areas`.
///
/// Spec: CSS Grid Layout Level 2 §7.4.
fn expand_grid_template(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in GRID_TEMPLATE_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let Some((rows, columns, areas)) = parse_grid_template_values(trimmed) else {
        return;
    };
    for (name, value) in [
        ("grid-template-rows", rows),
        ("grid-template-columns", columns),
        ("grid-template-areas", areas),
    ] {
        out.push(RawDeclaration {
            name: name.to_owned(),
            value,
            important: declaration.important,
        });
    }
}

/// Expands `grid` into `grid-template-rows`, `grid-template-columns`,
/// `grid-template-areas`, `grid-auto-rows`, `grid-auto-columns`, and
/// `grid-auto-flow`.
///
/// Spec: CSS Grid Layout Level 2 §7.5.
fn expand_grid(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in GRID_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let Ok((left, right_opt)) = split_single_top_level_slash(trimmed) else {
        return;
    };
    let expanded = if let Some(right) = right_opt
        && starts_with_auto_flow_or_dense(left)
    {
        let Some((dense, auto_rows)) = parse_auto_flow_side(left) else {
            return;
        };
        if right.is_empty()
            || !crate::properties::validate_declaration_value("grid-template-columns", right)
        {
            return;
        }
        [
            ("grid-template-rows", ident_tokens("none")),
            ("grid-template-columns", right.to_vec()),
            ("grid-template-areas", ident_tokens("none")),
            ("grid-auto-rows", auto_rows),
            ("grid-auto-columns", ident_tokens("auto")),
            ("grid-auto-flow", auto_flow_tokens("row", dense)),
        ]
    } else if let Some(right) = right_opt
        && starts_with_auto_flow_or_dense(right)
    {
        let Some((dense, auto_columns)) = parse_auto_flow_side(right) else {
            return;
        };
        if left.is_empty()
            || !crate::properties::validate_declaration_value("grid-template-rows", left)
        {
            return;
        }
        [
            ("grid-template-rows", left.to_vec()),
            ("grid-template-columns", ident_tokens("none")),
            ("grid-template-areas", ident_tokens("none")),
            ("grid-auto-rows", ident_tokens("auto")),
            ("grid-auto-columns", auto_columns),
            ("grid-auto-flow", auto_flow_tokens("column", dense)),
        ]
    } else {
        let Some((rows, columns, areas)) = parse_grid_template_values(trimmed) else {
            return;
        };
        [
            ("grid-template-rows", rows),
            ("grid-template-columns", columns),
            ("grid-template-areas", areas),
            ("grid-auto-rows", ident_tokens("auto")),
            ("grid-auto-columns", ident_tokens("auto")),
            ("grid-auto-flow", ident_tokens("row")),
        ]
    };
    for (name, value) in expanded {
        out.push(RawDeclaration {
            name: name.to_owned(),
            value,
            important: declaration.important,
        });
    }
}

/// Longhands written by `container`, in reset order (CSS Conditional Rules 5 §5.1.2).
const CONTAINER_LONGHANDS: [&str; 2] = ["container-name", "container-type"];

/// Expands `container: <'container-name'> [ / <'container-type'> ]?`.
///
/// Spec: CSS Conditional Rules Level 5 §5.1.2 — an omitted `<'container-type'>`
/// resets `container-type` to its initial value `normal`.
fn expand_container(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in CONTAINER_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let mut slash_pos = None;
    for (idx, item) in trimmed.iter().enumerate() {
        if matches!(item, ComponentValue::PreservedToken(Token::Delim('/'))) {
            if slash_pos.is_some() {
                return;
            }
            slash_pos = Some(idx);
        }
    }
    let (name_slice, type_slice) = match slash_pos {
        Some(pos) => (
            ae_css::parser::trim_whitespace_slice(&trimmed[..pos]),
            Some(ae_css::parser::trim_whitespace_slice(&trimmed[pos + 1..])),
        ),
        None => (trimmed, None),
    };
    if name_slice.is_empty()
        || !crate::properties::validate_declaration_value("container-name", name_slice)
    {
        return;
    }
    let type_tokens = match type_slice {
        Some(tokens) => {
            if tokens.is_empty()
                || !crate::properties::validate_declaration_value("container-type", tokens)
            {
                return;
            }
            tokens.to_vec()
        }
        None => vec![ComponentValue::PreservedToken(Token::Ident(
            "normal".to_owned(),
        ))],
    };
    out.push(RawDeclaration {
        name: "container-name".to_owned(),
        value: name_slice.to_vec(),
        important: declaration.important,
    });
    out.push(RawDeclaration {
        name: "container-type".to_owned(),
        value: type_tokens,
        important: declaration.important,
    });
}

/// Longhands written by `flex`, in reset order (CSS Flexbox Level 1 §7.1).
const FLEX_LONGHANDS: [&str; 3] = ["flex-grow", "flex-shrink", "flex-basis"];

/// Longhands written by `flex-flow`, in reset order (CSS Flexbox Level 1 §5.3).
const FLEX_FLOW_LONGHANDS: [&str; 2] = ["flex-direction", "flex-wrap"];

fn push_longhand_keywords(
    declaration: &RawDeclaration,
    names: &[&str],
    keywords: &[&str],
    out: &mut Vec<RawDeclaration>,
) {
    for (name, raw) in names.iter().zip(keywords) {
        out.push(RawDeclaration {
            name: (*name).to_owned(),
            value: parse_component_values_str(raw),
            important: declaration.important,
        });
    }
}

/// Expands `flex: none | [ <'flex-grow'> <'flex-shrink'>? || <'flex-basis'> ]`.
///
/// Spec: CSS Flexbox Level 1 §7.1 — `none` expands to `0 0 auto`, single `auto`
/// expands to `1 1 auto`, an omitted `<'flex-grow'>` or `<'flex-shrink'>` defaults
/// to `1`, and an omitted `<'flex-basis'>` defaults to `0%`. Leading unitless `0`
/// binds to `<'flex-grow'>`/`<'flex-shrink'>` before `<'flex-basis'>`.
fn expand_flex(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in FLEX_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let groups = whitespace_groups(&declaration.value);
    if groups.is_empty() || groups.len() > 3 {
        return;
    }
    if groups
        .iter()
        .any(|g| crate::properties::is_cascade_wide_keyword(g))
    {
        return;
    }
    if groups.len() == 1
        && let [ComponentValue::PreservedToken(Token::Ident(kw))] = groups[0]
    {
        if kw.eq_ignore_ascii_case("none") {
            push_longhand_keywords(declaration, &FLEX_LONGHANDS, &["0", "0", "auto"], out);
            return;
        }
        if kw.eq_ignore_ascii_case("auto") {
            push_longhand_keywords(declaration, &FLEX_LONGHANDS, &["1", "1", "auto"], out);
            return;
        }
    }

    let is_num =
        |g: &[ComponentValue]| crate::properties::validate_declaration_value("flex-grow", g);
    let is_basis =
        |g: &[ComponentValue]| crate::properties::validate_declaration_value("flex-basis", g);

    let (grow, shrink, basis) = match groups.as_slice() {
        [a] if is_num(a) => (Some(*a), None, None),
        [a] if is_basis(a) => (None, None, Some(*a)),
        [a, b] if is_num(a) && is_num(b) => (Some(*a), Some(*b), None),
        [a, b] if is_num(a) && is_basis(b) => (Some(*a), None, Some(*b)),
        [a, b] if is_basis(a) && is_num(b) => (Some(*b), None, Some(*a)),
        [a, b, c] if is_num(a) && is_num(b) && is_basis(c) => (Some(*a), Some(*b), Some(*c)),
        [a, b, c] if is_basis(a) && is_num(b) && is_num(c) => (Some(*b), Some(*c), Some(*a)),
        _ => return,
    };

    let mut values = [
        grow.map_or_else(|| parse_component_values_str("1"), ToOwned::to_owned),
        shrink.map_or_else(|| parse_component_values_str("1"), ToOwned::to_owned),
        basis.map_or_else(|| parse_component_values_str("0%"), ToOwned::to_owned),
    ];
    for (name, val) in FLEX_LONGHANDS.iter().zip(values.iter_mut()) {
        out.push(RawDeclaration {
            name: (*name).to_owned(),
            value: std::mem::take(val),
            important: declaration.important,
        });
    }
}

/// Expands `flex-flow: <'flex-direction'> || <'flex-wrap'>`.
///
/// Spec: CSS Flexbox Level 1 §5.3.
fn expand_flex_flow(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in FLEX_FLOW_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let groups = whitespace_groups(&declaration.value);
    if groups.is_empty() || groups.len() > 2 {
        return;
    }
    let mut direction: Option<&[ComponentValue]> = None;
    let mut wrap: Option<&[ComponentValue]> = None;
    for group in groups {
        if crate::properties::is_cascade_wide_keyword(group) {
            return;
        }
        if crate::properties::validate_declaration_value("flex-direction", group) {
            if direction.replace(group).is_some() {
                return;
            }
        } else if crate::properties::validate_declaration_value("flex-wrap", group) {
            if wrap.replace(group).is_some() {
                return;
            }
        } else {
            return;
        }
    }
    let values = [
        direction.map_or_else(|| parse_component_values_str("row"), ToOwned::to_owned),
        wrap.map_or_else(|| parse_component_values_str("nowrap"), ToOwned::to_owned),
    ];
    for (name, value) in FLEX_FLOW_LONGHANDS.iter().zip(values) {
        out.push(RawDeclaration {
            name: (*name).to_owned(),
            value,
            important: declaration.important,
        });
    }
}

/// Longhands written by `text-decoration`, in reset order.
///
/// Spec: CSS Text Decoration 4 §2.9. Line, style, color, and thickness are
/// independent `||` components; omitted components reset to their initials.
const TEXT_DECORATION_LONGHANDS: [&str; 4] = [
    "text-decoration-line",
    "text-decoration-style",
    "text-decoration-color",
    "text-decoration-thickness",
];

const TEXT_DECORATION_INITIAL: [&str; 4] = ["none", "solid", "currentcolor", "auto"];

/// Longhands written by `list-style`, in reset order.
///
/// Spec: CSS Lists 3 §3.9. Type, position, and image are independent `||`
/// components; omitted components reset to their initial values.
const LIST_STYLE_LONGHANDS: [&str; 3] =
    ["list-style-type", "list-style-position", "list-style-image"];

const LIST_STYLE_INITIAL: [&str; 3] = ["disc", "outside", "none"];

/// Longhands written by `transition`, in declaration order.
///
/// Spec: CSS Transitions Level 2 §2.1 — the shorthand sets `transition-property`,
/// `transition-duration`, `transition-timing-function`, and `transition-delay`.
/// `transition-behavior` (§3.2) is a separate longhand the shorthand does not reset.
const TRANSITION_LONGHANDS: [&str; 4] = [
    "transition-property",
    "transition-duration",
    "transition-timing-function",
    "transition-delay",
];

/// Expands `transition` atomically from its comma-separated single transitions.
///
/// Spec: CSS Transitions Level 2 §2.1. Each `<single-transition>` contributes one
/// entry to every longhand list (by index); omitted components take their initial
/// values. A CSS-wide keyword fills every longhand. Any malformed component
/// invalidates the whole shorthand.
fn expand_transition(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in TRANSITION_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let Ok(items) = ae_css::transition::parse_transition_shorthand(&declaration.value) else {
        return;
    };
    let joined = |parts: Vec<String>| ae_css::parser::parse_component_values_str(&parts.join(", "));
    let expanded = vec![
        RawDeclaration {
            name: "transition-property".to_owned(),
            value: joined(
                items
                    .iter()
                    .map(|item| ae_css::transition::serialize_transition_property(&item.property))
                    .collect(),
            ),
            important: declaration.important,
        },
        RawDeclaration {
            name: "transition-duration".to_owned(),
            value: joined(
                items
                    .iter()
                    .map(|item| ae_css::transition::serialize_time(item.duration))
                    .collect(),
            ),
            important: declaration.important,
        },
        RawDeclaration {
            name: "transition-timing-function".to_owned(),
            value: joined(
                items
                    .iter()
                    .map(|item| {
                        ae_css::transition::serialize_easing_function(&item.timing_function)
                    })
                    .collect(),
            ),
            important: declaration.important,
        },
        RawDeclaration {
            name: "transition-delay".to_owned(),
            value: joined(
                items
                    .iter()
                    .map(|item| ae_css::transition::serialize_time(item.delay))
                    .collect(),
            ),
            important: declaration.important,
        },
    ];
    if expanded
        .iter()
        .all(|decl| crate::properties::validate_declaration_value(&decl.name, &decl.value))
    {
        out.extend(expanded);
    }
}

/// Whether `values` is one grammatically valid `list-style-type` component.
///
/// Counter-style names are idents (predefined names and author-defined names
/// share this grammar), strings name a fixed marker, and `symbols()` is the
/// inline counter-style form. `none` is deliberately handled by the shorthand
/// because it is ambiguous with `list-style-image: none`.
fn is_list_style_type_value(values: &[ComponentValue]) -> bool {
    let [value] = ae_css::parser::trim_whitespace_slice(values) else {
        return false;
    };
    match value {
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            !ident.eq_ignore_ascii_case("inside")
                && !ident.eq_ignore_ascii_case("outside")
                && !ident.eq_ignore_ascii_case("none")
                && !crate::properties::is_cascade_wide_keyword(std::slice::from_ref(value))
        }
        ComponentValue::PreservedToken(Token::String(_)) => true,
        ComponentValue::Function { name, .. } => name.eq_ignore_ascii_case("symbols"),
        _ => false,
    }
}

/// Expands `list-style` atomically.
///
/// CSS Lists 3 §3.9 makes one bare `none` fill whichever of type and image is
/// not otherwise specified; when both are absent it suppresses both. Two bare
/// `none` components are only meaningful when they can fill type and image
/// separately. Duplicate or unclassified components invalidate the shorthand.
/// Longhands written by `font-synthesis` (CSS Fonts 4 §7.3).
const FONT_SYNTHESIS_LONGHANDS: [&str; 4] = [
    "font-synthesis-weight",
    "font-synthesis-style",
    "font-synthesis-small-caps",
    "font-synthesis-position",
];

fn expand_font_synthesis(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in FONT_SYNTHESIS_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }
    let mut saw_none = false;
    let mut flags = [false; 4];
    let mut count = 0_usize;
    for group in whitespace_groups(trimmed) {
        let [ComponentValue::PreservedToken(Token::Ident(ident))] =
            ae_css::parser::trim_whitespace_slice(group)
        else {
            return;
        };
        count += 1;
        let slot = if ident.eq_ignore_ascii_case("none") {
            saw_none = true;
            continue;
        } else if ident.eq_ignore_ascii_case("weight") {
            0
        } else if ident.eq_ignore_ascii_case("style") {
            1
        } else if ident.eq_ignore_ascii_case("small-caps") {
            2
        } else if ident.eq_ignore_ascii_case("position") {
            3
        } else {
            return;
        };
        if flags[slot] {
            return;
        }
        flags[slot] = true;
    }
    if count == 0 || (saw_none && count > 1) {
        return;
    }
    let auto_val = parse_component_values_str("auto");
    let none_val = parse_component_values_str("none");
    for (idx, name) in FONT_SYNTHESIS_LONGHANDS.iter().enumerate() {
        out.push(RawDeclaration {
            name: (*name).to_owned(),
            value: if flags[idx] {
                auto_val.clone()
            } else {
                none_val.clone()
            },
            important: declaration.important,
        });
    }
}

fn expand_list_style(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in LIST_STYLE_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }

    let mut list_type: Option<Vec<ComponentValue>> = None;
    let mut position: Option<Vec<ComponentValue>> = None;
    let mut image: Option<Vec<ComponentValue>> = None;
    let mut none_count = 0_usize;
    for group in whitespace_groups(&declaration.value) {
        if crate::properties::is_cascade_wide_keyword(group) {
            return;
        }
        if crate::properties::validate_declaration_value("list-style-position", group) {
            if position.is_some() {
                return;
            }
            position = Some(group.to_vec());
            continue;
        }
        let [single] = ae_css::parser::trim_whitespace_slice(group) else {
            return;
        };
        if matches!(single, ComponentValue::PreservedToken(Token::Ident(ident)) if ident.eq_ignore_ascii_case("none"))
        {
            none_count = none_count.saturating_add(1);
            if none_count > 2 {
                return;
            }
            continue;
        }
        if ae_css::property::list_style_image(group, false).is_some() {
            if image.is_some() {
                return;
            }
            image = Some(group.to_vec());
            continue;
        }
        if is_list_style_type_value(group) {
            if list_type.is_some() {
                return;
            }
            list_type = Some(group.to_vec());
            continue;
        }
        return;
    }

    if none_count != 0 {
        let none_value = parse_component_values_str("none");
        match (list_type.is_some(), image.is_some(), none_count) {
            (false, false, 1 | 2) => {
                list_type = Some(none_value.clone());
                image = Some(none_value);
            }
            (false, true, 1) => list_type = Some(none_value),
            (true, false, 1) => image = Some(none_value),
            // Every remaining combination duplicates a slot: two `none`
            // components beside one explicit component fill the missing slot
            // and then duplicate it, and a `none` beside both explicit
            // components duplicates a filled slot. The shorthand is invalid.
            _ => return,
        }
    }

    for (index, name) in LIST_STYLE_LONGHANDS.iter().enumerate() {
        let value = match index {
            0 => list_type.clone(),
            1 => position.clone(),
            _ => image.clone(),
        }
        .unwrap_or_else(|| parse_component_values_str(LIST_STYLE_INITIAL[index]));
        out.push(RawDeclaration {
            name: (*name).to_owned(),
            value,
            important: declaration.important,
        });
    }
}

/// Expands `text-decoration` atomically.
///
/// Every non-line component may occur once and in any order. Line keywords are
/// the exception: `underline`, `overline`, `line-through`, and `blink` combine,
/// while `none` is validated by the line longhand as exclusive. A duplicate or
/// unclassified component invalidates the whole shorthand.
fn expand_text_decoration(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if trimmed.is_empty() {
        return;
    }
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        for name in TEXT_DECORATION_LONGHANDS {
            out.push(RawDeclaration {
                name: name.to_owned(),
                value: trimmed.to_vec(),
                important: declaration.important,
            });
        }
        return;
    }

    let mut line_groups: Vec<Vec<ComponentValue>> = Vec::new();
    let mut assigned: [Option<Vec<ComponentValue>>; 3] = [None, None, None];
    for group in whitespace_groups(&declaration.value) {
        if crate::properties::is_cascade_wide_keyword(group) {
            return;
        }
        if crate::properties::validate_declaration_value("text-decoration-line", group) {
            line_groups.push(group.to_vec());
            continue;
        }
        let slot = if crate::properties::validate_declaration_value("text-decoration-style", group)
        {
            0
        } else if crate::properties::validate_declaration_value("text-decoration-color", group) {
            1
        } else if crate::properties::validate_declaration_value("text-decoration-thickness", group)
        {
            2
        } else {
            return;
        };
        if assigned[slot].replace(group.to_vec()).is_some() {
            return;
        }
    }
    if line_groups.is_empty() {
        line_groups.push(parse_component_values_str(TEXT_DECORATION_INITIAL[0]));
    }
    let mut line = Vec::new();
    for (index, group) in line_groups.iter().enumerate() {
        if index != 0 {
            line.push(ComponentValue::PreservedToken(Token::Whitespace));
        }
        line.extend(group.iter().cloned());
    }
    let mut expanded = Vec::with_capacity(TEXT_DECORATION_LONGHANDS.len());
    for (index, name) in TEXT_DECORATION_LONGHANDS.iter().enumerate() {
        let value = match index {
            0 => line.clone(),
            1 => assigned[0]
                .clone()
                .unwrap_or_else(|| parse_component_values_str(TEXT_DECORATION_INITIAL[1])),
            2 => assigned[1]
                .clone()
                .unwrap_or_else(|| parse_component_values_str(TEXT_DECORATION_INITIAL[2])),
            _ => assigned[2]
                .clone()
                .unwrap_or_else(|| parse_component_values_str(TEXT_DECORATION_INITIAL[3])),
        };
        expanded.push(RawDeclaration {
            name: (*name).to_owned(),
            value,
            important: declaration.important,
        });
    }
    if expanded
        .iter()
        .all(|decl| crate::properties::validate_declaration_value(&decl.name, &decl.value))
    {
        out.extend(expanded);
    }
}

/// Each side is a width/style/color triple. Only the complete shorthand
/// resets the five border image properties (CSS Backgrounds 3 §4.6).
const BORDER_LONGHANDS: [&str; 17] = [
    "border-top-width",
    "border-top-style",
    "border-top-color",
    "border-right-width",
    "border-right-style",
    "border-right-color",
    "border-bottom-width",
    "border-bottom-style",
    "border-bottom-color",
    "border-left-width",
    "border-left-style",
    "border-left-color",
    "border-image-source",
    "border-image-slice",
    "border-image-width",
    "border-image-outset",
    "border-image-repeat",
];

/// Spec: CSS Backgrounds 3 §4.6. Width, style, and color can occur in
/// any order. A duplicate or invalid component invalidates the entire value.
fn expand_border(declaration: &RawDeclaration, names: &[&str], out: &mut Vec<RawDeclaration>) {
    let values = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if values.is_empty() {
        return;
    }
    let wide = crate::properties::is_cascade_wide_keyword(values);
    let mut parts = [None; 3];
    if !wide {
        for value in values {
            if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
                continue;
            }
            let value = std::slice::from_ref(value);
            if crate::properties::is_cascade_wide_keyword(value) {
                return;
            }
            let Some(index) = names[..3]
                .iter()
                .position(|name| crate::properties::validate_declaration_value(name, value))
            else {
                return;
            };
            if parts[index].replace(value).is_some() {
                return;
            }
        }
    }
    let initial = ["medium", "none", "currentcolor"];
    for (index, &name) in names.iter().enumerate() {
        let value = if wide {
            values.to_vec()
        } else if index < 12 {
            let part = index % 3;
            parts[part].map_or_else(|| parse_component_values_str(initial[part]), <[_]>::to_vec)
        } else {
            parse_component_values_str("initial")
        };
        out.push(RawDeclaration {
            name: name.to_owned(),
            value,
            important: declaration.important,
        });
    }
}

fn expand_background(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        emit_background(declaration, &BackgroundPaint::Wide(trimmed), out);
        return;
    }
    if is_ident(trimmed, "none") {
        emit_background(declaration, &BackgroundPaint::Reset, out);
        return;
    }
    if parse_color_from_values(trimmed).is_ok() {
        emit_background(declaration, &BackgroundPaint::Color(trimmed), out);
        return;
    }
    if is_background_position(trimmed) {
        emit_background(declaration, &BackgroundPaint::Position(trimmed), out);
        return;
    }
    if is_single_background_image(trimmed) {
        emit_background(declaration, &BackgroundPaint::Image(trimmed), out);
        return;
    }
    if let Some(layers) = parse_background_layers(trimmed) {
        emit_background_layers(declaration, &layers, out);
        return;
    }
    // Unparsed exotic background shorthands stay intact when not deferred.
    out.push(declaration.clone());
}

struct ParsedBackgroundLayer {
    image: Vec<ComponentValue>,
    position: Vec<ComponentValue>,
    size: Vec<ComponentValue>,
    repeat: Vec<ComponentValue>,
    attachment: Vec<ComponentValue>,
    origin: Vec<ComponentValue>,
    clip: Vec<ComponentValue>,
    color: Option<Vec<ComponentValue>>,
}

/// Parses a CSS Backgrounds 3 §3.10 multi-layer `background` shorthand.
///
/// Spec: CSS Backgrounds 3 §3.10 — `<bg-layer># , <final-bg-layer>`.
/// `<'background-color'>` is permitted only on the final layer.
fn parse_background_layers(trimmed: &[ComponentValue]) -> Option<Vec<ParsedBackgroundLayer>> {
    let raw_layers = ae_css::parser::split_top_level_commas(trimmed);
    if raw_layers.is_empty() {
        return None;
    }
    let last_idx = raw_layers.len() - 1;
    let mut parsed = Vec::with_capacity(raw_layers.len());
    for (idx, raw_layer) in raw_layers.iter().enumerate() {
        parsed.push(parse_single_background_layer(raw_layer, idx == last_idx)?);
    }
    Some(parsed)
}

fn is_bg_image_component(cv: &ComponentValue) -> bool {
    match cv {
        ComponentValue::PreservedToken(Token::Url(_)) => true,
        ComponentValue::PreservedToken(Token::Ident(ident)) => ident.eq_ignore_ascii_case("none"),
        ComponentValue::Function { name, .. } => {
            let lower = name.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "url" | "image" | "image-set" | "cross-fade" | "-webkit-cross-fade" | "element"
            ) || lower.ends_with("gradient")
        }
        _ => false,
    }
}

fn is_bg_position_token(cv: &ComponentValue) -> bool {
    if matches!(
        cv,
        ComponentValue::PreservedToken(Token::Ident(kw))
            if kw.eq_ignore_ascii_case("left")
                || kw.eq_ignore_ascii_case("right")
                || kw.eq_ignore_ascii_case("top")
                || kw.eq_ignore_ascii_case("bottom")
                || kw.eq_ignore_ascii_case("center")
    ) {
        return true;
    }
    ae_css::values::LengthPercentage::parse(std::slice::from_ref(cv)).is_ok()
}

fn is_bg_size_length_or_auto(cv: &ComponentValue) -> bool {
    is_ident(std::slice::from_ref(cv), "auto")
        || ae_css::values::LengthPercentage::parse(std::slice::from_ref(cv)).is_ok()
}

fn is_bg_repeat_word(cv: &ComponentValue) -> bool {
    matches!(
        cv,
        ComponentValue::PreservedToken(Token::Ident(kw))
            if kw.eq_ignore_ascii_case("repeat")
                || kw.eq_ignore_ascii_case("space")
                || kw.eq_ignore_ascii_case("round")
                || kw.eq_ignore_ascii_case("no-repeat")
    )
}

fn push_spaced(out: &mut Vec<ComponentValue>, item: &ComponentValue) {
    if !out.is_empty() {
        out.push(ComponentValue::PreservedToken(Token::Whitespace));
    }
    out.push(item.clone());
}

fn parse_bg_position_and_size(
    items: &[&ComponentValue],
    i: &mut usize,
) -> Option<(Vec<ComponentValue>, Option<Vec<ComponentValue>>)> {
    let mut pos = Vec::new();
    let mut count = 0_usize;
    while *i < items.len() && count < 4 && is_bg_position_token(items[*i]) {
        push_spaced(&mut pos, items[*i]);
        *i += 1;
        count += 1;
    }
    let mut size = None;
    if matches!(
        items.get(*i),
        Some(ComponentValue::PreservedToken(Token::Delim('/')))
    ) {
        *i += 1;
        let first_sz = *items.get(*i)?;
        let mut sz = Vec::new();
        if matches!(
            first_sz,
            ComponentValue::PreservedToken(Token::Ident(kw))
                if kw.eq_ignore_ascii_case("cover") || kw.eq_ignore_ascii_case("contain")
        ) {
            sz.push(first_sz.clone());
            *i += 1;
        } else if is_bg_size_length_or_auto(first_sz) {
            sz.push(first_sz.clone());
            *i += 1;
            if let Some(&second_sz) = items.get(*i)
                && is_bg_size_length_or_auto(second_sz)
            {
                push_spaced(&mut sz, second_sz);
                *i += 1;
            }
        } else {
            return None;
        }
        size = Some(sz);
    }
    Some((pos, size))
}

fn resolve_bg_origin_clip(
    boxes: &[ComponentValue],
) -> Option<(Vec<ComponentValue>, Vec<ComponentValue>)> {
    match boxes {
        [] => Some((
            parse_component_values_str("padding-box"),
            parse_component_values_str("border-box"),
        )),
        [one] => {
            if is_ident(std::slice::from_ref(one), "text") {
                Some((parse_component_values_str("padding-box"), vec![one.clone()]))
            } else {
                Some((vec![one.clone()], vec![one.clone()]))
            }
        }
        [first, second] => {
            if is_ident(std::slice::from_ref(first), "text") {
                return None;
            }
            Some((vec![first.clone()], vec![second.clone()]))
        }
        _ => None,
    }
}

fn parse_single_background_layer(
    layer: &[ComponentValue],
    is_final: bool,
) -> Option<ParsedBackgroundLayer> {
    let items: Vec<&ComponentValue> = layer
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    if items.is_empty() {
        return None;
    }

    let mut image: Option<Vec<ComponentValue>> = None;
    let mut position: Option<Vec<ComponentValue>> = None;
    let mut size: Option<Vec<ComponentValue>> = None;
    let mut repeat: Option<Vec<ComponentValue>> = None;
    let mut attachment: Option<Vec<ComponentValue>> = None;
    let mut boxes: Vec<ComponentValue> = Vec::new();
    let mut color: Option<Vec<ComponentValue>> = None;

    let mut i = 0_usize;
    while i < items.len() {
        let cur = items[i];
        if is_bg_image_component(cur) {
            if image.is_some() {
                return None;
            }
            image = Some(vec![cur.clone()]);
            i += 1;
        } else if matches!(
            cur,
            ComponentValue::PreservedToken(Token::Ident(kw))
                if kw.eq_ignore_ascii_case("scroll")
                    || kw.eq_ignore_ascii_case("fixed")
                    || kw.eq_ignore_ascii_case("local")
        ) {
            if attachment.is_some() {
                return None;
            }
            attachment = Some(vec![cur.clone()]);
            i += 1;
        } else if matches!(
            cur,
            ComponentValue::PreservedToken(Token::Ident(kw))
                if kw.eq_ignore_ascii_case("repeat-x") || kw.eq_ignore_ascii_case("repeat-y")
        ) {
            if repeat.is_some() {
                return None;
            }
            repeat = Some(vec![cur.clone()]);
            i += 1;
        } else if is_bg_repeat_word(cur) {
            if repeat.is_some() {
                return None;
            }
            let mut rep = vec![cur.clone()];
            i += 1;
            if i < items.len() && is_bg_repeat_word(items[i]) {
                push_spaced(&mut rep, items[i]);
                i += 1;
            }
            repeat = Some(rep);
        } else if matches!(
            cur,
            ComponentValue::PreservedToken(Token::Ident(kw))
                if kw.eq_ignore_ascii_case("border-box")
                    || kw.eq_ignore_ascii_case("padding-box")
                    || kw.eq_ignore_ascii_case("content-box")
                    || kw.eq_ignore_ascii_case("text")
        ) {
            if boxes.len() >= 2 {
                return None;
            }
            boxes.push(cur.clone());
            i += 1;
        } else if is_bg_position_token(cur) {
            if position.is_some() {
                return None;
            }
            let (pos, sz) = parse_bg_position_and_size(&items, &mut i)?;
            position = Some(pos);
            if let Some(sz) = sz {
                size = Some(sz);
            }
        } else if is_final
            && color.is_none()
            && parse_color_from_values(std::slice::from_ref(cur)).is_ok()
        {
            color = Some(vec![cur.clone()]);
            i += 1;
        } else {
            return None;
        }
    }

    let (origin, clip) = resolve_bg_origin_clip(&boxes)?;
    Some(ParsedBackgroundLayer {
        image: image.unwrap_or_else(|| parse_component_values_str("none")),
        position: position.unwrap_or_else(|| parse_component_values_str("0% 0%")),
        size: size.unwrap_or_else(|| parse_component_values_str("auto")),
        repeat: repeat.unwrap_or_else(|| parse_component_values_str("repeat")),
        attachment: attachment.unwrap_or_else(|| parse_component_values_str("scroll")),
        origin,
        clip,
        color,
    })
}

fn join_layer_tokens<'a>(
    layers: &'a [ParsedBackgroundLayer],
    pick: impl Fn(&'a ParsedBackgroundLayer) -> &'a [ComponentValue],
) -> Vec<ComponentValue> {
    let mut out = Vec::new();
    for (idx, layer) in layers.iter().enumerate() {
        if idx > 0 {
            out.push(ComponentValue::PreservedToken(Token::Comma));
            out.push(ComponentValue::PreservedToken(Token::Whitespace));
        }
        out.extend_from_slice(pick(layer));
    }
    out
}

fn emit_background_layers(
    declaration: &RawDeclaration,
    layers: &[ParsedBackgroundLayer],
    out: &mut Vec<RawDeclaration>,
) {
    let color = layers
        .last()
        .and_then(|l| l.color.clone())
        .unwrap_or_else(|| parse_component_values_str("transparent"));
    let pairs: [(&str, Vec<ComponentValue>); 8] = [
        ("background-image", join_layer_tokens(layers, |l| &l.image)),
        (
            "background-position",
            join_layer_tokens(layers, |l| &l.position),
        ),
        ("background-size", join_layer_tokens(layers, |l| &l.size)),
        (
            "background-repeat",
            join_layer_tokens(layers, |l| &l.repeat),
        ),
        (
            "background-attachment",
            join_layer_tokens(layers, |l| &l.attachment),
        ),
        (
            "background-origin",
            join_layer_tokens(layers, |l| &l.origin),
        ),
        ("background-clip", join_layer_tokens(layers, |l| &l.clip)),
        ("background-color", color),
    ];
    let expanded: Vec<RawDeclaration> = pairs
        .into_iter()
        .map(|(name, value)| RawDeclaration {
            name: name.to_owned(),
            value,
            important: declaration.important,
        })
        .collect();
    if expanded
        .iter()
        .all(|decl| crate::properties::validate_declaration_value(&decl.name, &decl.value))
    {
        out.extend(expanded);
    }
}

/// Spec: CSS Backgrounds 3 §3.10 & CSS Values 4 §4.3 (`<position>`). Recognizes
/// standalone position-only `background` shorthands such as minified `background: 0 0`
/// so omitted sub-properties (notably `background-color: transparent`) still reset.
fn is_background_position(trimmed: &[ComponentValue]) -> bool {
    let items: Vec<&ComponentValue> = trimmed
        .iter()
        .filter(|v| !matches!(v, ComponentValue::PreservedToken(Token::Whitespace)))
        .collect();
    let is_lp = |v: &ComponentValue| {
        ae_css::values::LengthPercentage::parse(std::slice::from_ref(v)).is_ok()
    };
    let is_x = |v: &ComponentValue| {
        matches!(
            v,
            ComponentValue::PreservedToken(Token::Ident(kw))
                if kw.eq_ignore_ascii_case("left") || kw.eq_ignore_ascii_case("right")
        )
    };
    let is_y = |v: &ComponentValue| {
        matches!(
            v,
            ComponentValue::PreservedToken(Token::Ident(kw))
                if kw.eq_ignore_ascii_case("top") || kw.eq_ignore_ascii_case("bottom")
        )
    };
    let is_center = |v: &ComponentValue| is_ident(std::slice::from_ref(v), "center");
    match items.as_slice() {
        [a] => is_x(a) || is_y(a) || is_center(a) || is_lp(a),
        [a, b] => {
            ((is_x(a) || is_center(a) || is_lp(a)) && (is_y(b) || is_center(b) || is_lp(b)))
                || ((is_x(a) || is_y(a) || is_center(a)) && (is_x(b) || is_y(b) || is_center(b)))
                    && !(is_x(a) && is_x(b))
                    && !(is_y(a) && is_y(b))
        }
        _ => false,
    }
}

fn is_single_background_image(trimmed: &[ComponentValue]) -> bool {
    match trimmed {
        [ComponentValue::PreservedToken(Token::Url(_))] => true,
        [ComponentValue::Function { name, .. }] => {
            let lower = name.to_ascii_lowercase();
            lower == "url" || lower.ends_with("gradient")
        }
        _ => false,
    }
}

enum BackgroundPaint<'a> {
    Wide(&'a [ComponentValue]),
    Reset,
    Color(&'a [ComponentValue]),
    Position(&'a [ComponentValue]),
    Image(&'a [ComponentValue]),
}

fn emit_background(
    declaration: &RawDeclaration,
    paint: &BackgroundPaint<'_>,
    out: &mut Vec<RawDeclaration>,
) {
    let mut expanded = Vec::with_capacity(BACKGROUND_LONGHANDS.len());
    for (index, name) in BACKGROUND_LONGHANDS.iter().enumerate() {
        let value = background_value(paint, name, BACKGROUND_INITIAL[index]);
        expanded.push(RawDeclaration {
            name: (*name).to_owned(),
            value,
            important: declaration.important,
        });
    }
    if expanded
        .iter()
        .all(|decl| crate::properties::validate_declaration_value(&decl.name, &decl.value))
    {
        out.extend(expanded);
    }
}

fn background_value(paint: &BackgroundPaint<'_>, name: &str, initial: &str) -> Vec<ComponentValue> {
    match paint {
        BackgroundPaint::Wide(tokens) => tokens.to_vec(),
        BackgroundPaint::Color(tokens) if name == "background-color" => tokens.to_vec(),
        BackgroundPaint::Position(tokens) if name == "background-position" => tokens.to_vec(),
        BackgroundPaint::Image(tokens) if name == "background-image" => tokens.to_vec(),
        BackgroundPaint::Reset
        | BackgroundPaint::Color(_)
        | BackgroundPaint::Position(_)
        | BackgroundPaint::Image(_) => parse_component_values_str(initial),
    }
}

fn is_ident(values: &[ComponentValue], expected: &str) -> bool {
    matches!(
        values,
        [ComponentValue::PreservedToken(Token::Ident(ident))]
            if ident.eq_ignore_ascii_case(expected)
    )
}

/// Longhands the `font` shorthand writes, including the ones it resets.
///
/// Spec: CSS Fonts Level 4 §2.1. System font keywords stay unexpanded: this
/// engine has no system font metrics, and inventing a size would be a lie.
const FONT_LONGHANDS: [&str; 7] = [
    "font-style",
    "font-variant-caps",
    "font-weight",
    "font-stretch",
    "font-size",
    "line-height",
    "font-family",
];

/// Longhands the `font` shorthand can only reset, with their initial values.
///
/// Spec: CSS Fonts Level 4 §2.7.
const FONT_RESETS: [(&str, &str); 12] = [
    ("font-size-adjust", "none"),
    ("font-kerning", "auto"),
    ("font-variant-ligatures", "normal"),
    ("font-variant-alternates", "normal"),
    ("font-variant-numeric", "normal"),
    ("font-variant-east-asian", "normal"),
    ("font-variant-position", "normal"),
    ("font-variant-emoji", "normal"),
    ("font-feature-settings", "normal"),
    ("font-language-override", "normal"),
    ("font-optical-sizing", "auto"),
    ("font-variation-settings", "normal"),
];

const FONT_SIZE_KEYWORDS: [&str; 10] = [
    "xx-small",
    "x-small",
    "small",
    "medium",
    "large",
    "x-large",
    "xx-large",
    "xxx-large",
    "smaller",
    "larger",
];

const FONT_STRETCH_KEYWORDS: [&str; 8] = [
    "ultra-condensed",
    "extra-condensed",
    "condensed",
    "semi-condensed",
    "semi-expanded",
    "expanded",
    "extra-expanded",
    "ultra-expanded",
];

const SYSTEM_FONT_KEYWORDS: [&str; 6] = [
    "caption",
    "icon",
    "menu",
    "message-box",
    "small-caption",
    "status-bar",
];

/// One parsed `font` value, ready to emit as longhands.
struct ParsedFont {
    style: Vec<ComponentValue>,
    variant: Vec<ComponentValue>,
    weight: Vec<ComponentValue>,
    stretch: Vec<ComponentValue>,
    size: Vec<ComponentValue>,
    line_height: Vec<ComponentValue>,
    family: Vec<ComponentValue>,
    /// The CSS-wide keyword every reset longhand takes instead of its initial.
    wide: Option<Vec<ComponentValue>>,
}

/// Expands `font` into its longhands, or drops the declaration when the value is invalid.
///
/// Spec: CSS Fonts Level 4 §2.1. A system-font keyword is kept as the shorthand
/// because there is no face to expand it into. A CSS-wide keyword resets every
/// longhand. Anything else that is not `[style || variant || weight || stretch]?
/// size [/ line-height]? family` is dropped whole.
fn expand_font(declaration: &RawDeclaration, out: &mut Vec<RawDeclaration>) {
    let trimmed = ae_css::parser::trim_whitespace_slice(&declaration.value);
    if crate::properties::is_cascade_wide_keyword(trimmed) {
        emit_font_longhands(declaration, &cascade_wide_font(trimmed), out);
        return;
    }
    if is_system_font(trimmed) {
        out.push(declaration.clone());
        return;
    }
    let Some(parsed) = parse_font(trimmed) else {
        return;
    };
    emit_font_longhands(declaration, &parsed, out);
}

fn cascade_wide_font(keyword: &[ComponentValue]) -> ParsedFont {
    let value = keyword.to_vec();
    ParsedFont {
        style: value.clone(),
        variant: value.clone(),
        weight: value.clone(),
        stretch: value.clone(),
        size: value.clone(),
        line_height: value.clone(),
        family: value.clone(),
        wide: Some(value),
    }
}

fn is_system_font(values: &[ComponentValue]) -> bool {
    let [ComponentValue::PreservedToken(Token::Ident(ident))] = values else {
        return false;
    };
    SYSTEM_FONT_KEYWORDS
        .iter()
        .any(|keyword| ident.eq_ignore_ascii_case(keyword))
}

fn parse_font(values: &[ComponentValue]) -> Option<ParsedFont> {
    let mut index = 0;
    let mut style = None;
    let mut variant = None;
    let mut weight = None;
    let mut stretch = None;
    loop {
        skip_whitespace(values, &mut index);
        let token = values.get(index)?;
        if is_font_size(token) {
            break;
        }
        match prefix_kind(token)? {
            FontPrefix::Normal => {
                assign_normal(&mut style, &mut variant, &mut weight, &mut stretch)?;
            }
            FontPrefix::Style => assign_one(&mut style, token)?,
            FontPrefix::Variant => assign_one(&mut variant, token)?,
            FontPrefix::Weight => assign_one(&mut weight, token)?,
            FontPrefix::Stretch => assign_one(&mut stretch, token)?,
        }
        index += 1;
    }
    let size = one_token(values.get(index)?);
    index += 1;
    skip_whitespace(values, &mut index);
    let line_height = if is_slash(values.get(index)?) {
        index += 1;
        skip_whitespace(values, &mut index);
        let token = values.get(index)?;
        if !is_line_height(token) {
            return None;
        }
        index += 1;
        one_token(token)
    } else {
        ident_value("normal")
    };
    skip_whitespace(values, &mut index);
    if index >= values.len() || !family_is_present(&values[index..]) {
        return None;
    }
    Some(ParsedFont {
        style: style.unwrap_or_else(|| ident_value("normal")),
        variant: variant.unwrap_or_else(|| ident_value("normal")),
        weight: weight.unwrap_or_else(|| ident_value("normal")),
        stretch: stretch.unwrap_or_else(|| ident_value("normal")),
        size,
        line_height,
        family: trim_trailing_whitespace(&values[index..]),
        wide: None,
    })
}

enum FontPrefix {
    Normal,
    Style,
    Variant,
    Weight,
    Stretch,
}

fn prefix_kind(token: &ComponentValue) -> Option<FontPrefix> {
    match token {
        ComponentValue::PreservedToken(Token::Ident(ident)) => {
            if ident.eq_ignore_ascii_case("normal") {
                Some(FontPrefix::Normal)
            } else if ident.eq_ignore_ascii_case("italic") || ident.eq_ignore_ascii_case("oblique")
            {
                Some(FontPrefix::Style)
            } else if ident.eq_ignore_ascii_case("small-caps") {
                Some(FontPrefix::Variant)
            } else if matches!(
                ident.to_ascii_lowercase().as_str(),
                "bold" | "bolder" | "lighter"
            ) {
                Some(FontPrefix::Weight)
            } else if FONT_STRETCH_KEYWORDS
                .iter()
                .any(|keyword| ident.eq_ignore_ascii_case(keyword))
            {
                Some(FontPrefix::Stretch)
            } else {
                None
            }
        }
        ComponentValue::PreservedToken(Token::Number { value, .. })
            if (1.0..=1000.0).contains(value) =>
        {
            Some(FontPrefix::Weight)
        }
        _ => None,
    }
}

/// `normal` fills the first unset optional font property. A fifth `normal` is invalid.
fn assign_normal(
    style: &mut Option<Vec<ComponentValue>>,
    variant: &mut Option<Vec<ComponentValue>>,
    weight: &mut Option<Vec<ComponentValue>>,
    stretch: &mut Option<Vec<ComponentValue>>,
) -> Option<()> {
    let normal = ident_value("normal");
    if style.is_none() {
        *style = Some(normal);
    } else if variant.is_none() {
        *variant = Some(normal);
    } else if weight.is_none() {
        *weight = Some(normal);
    } else if stretch.is_none() {
        *stretch = Some(normal);
    } else {
        return None;
    }
    Some(())
}

fn assign_one(slot: &mut Option<Vec<ComponentValue>>, token: &ComponentValue) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(one_token(token));
    Some(())
}

fn is_font_size(token: &ComponentValue) -> bool {
    match token {
        ComponentValue::PreservedToken(Token::Ident(ident)) => FONT_SIZE_KEYWORDS
            .iter()
            .any(|keyword| ident.eq_ignore_ascii_case(keyword)),
        ComponentValue::PreservedToken(
            Token::Dimension { value, .. } | Token::Percentage { value, .. },
        ) => *value >= 0.0,
        _ => false,
    }
}

fn is_line_height(token: &ComponentValue) -> bool {
    match token {
        ComponentValue::PreservedToken(Token::Ident(ident)) => ident.eq_ignore_ascii_case("normal"),
        ComponentValue::PreservedToken(
            Token::Number { value, .. }
            | Token::Dimension { value, .. }
            | Token::Percentage { value, .. },
        ) => *value >= 0.0,
        _ => false,
    }
}

fn is_slash(token: &ComponentValue) -> bool {
    matches!(token, ComponentValue::PreservedToken(Token::Delim('/')))
}

fn family_is_present(values: &[ComponentValue]) -> bool {
    values.iter().any(|value| {
        matches!(
            value,
            ComponentValue::PreservedToken(Token::Ident(_) | Token::String(_))
        )
    })
}

fn skip_whitespace(values: &[ComponentValue], index: &mut usize) {
    while matches!(
        values.get(*index),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        *index += 1;
    }
}

fn one_token(token: &ComponentValue) -> Vec<ComponentValue> {
    vec![token.clone()]
}

fn ident_value(ident: &str) -> Vec<ComponentValue> {
    vec![ComponentValue::PreservedToken(Token::Ident(
        ident.to_owned(),
    ))]
}

fn trim_trailing_whitespace(values: &[ComponentValue]) -> Vec<ComponentValue> {
    let mut end = values.len();
    while matches!(
        values.get(end.wrapping_sub(1)),
        Some(ComponentValue::PreservedToken(Token::Whitespace))
    ) {
        end -= 1;
    }
    values[..end].to_vec()
}

fn emit_font_longhands(
    declaration: &RawDeclaration,
    parsed: &ParsedFont,
    out: &mut Vec<RawDeclaration>,
) {
    let values = [
        &parsed.style,
        &parsed.variant,
        &parsed.weight,
        &parsed.stretch,
        &parsed.size,
        &parsed.line_height,
        &parsed.family,
    ];
    if !FONT_LONGHANDS
        .iter()
        .zip(values.iter())
        .all(|(name, value)| crate::properties::validate_declaration_value(name, value))
    {
        return;
    }
    for (name, value) in FONT_LONGHANDS.iter().zip(values) {
        out.push(RawDeclaration {
            name: (*name).to_owned(),
            value: (*value).clone(),
            important: declaration.important,
        });
    }
    for (name, initial) in FONT_RESETS {
        out.push(RawDeclaration {
            name: name.to_owned(),
            value: parsed.wide.clone().unwrap_or_else(|| ident_value(initial)),
            important: declaration.important,
        });
    }
}

/// Splits a declaration value into 1–4 top-level whitespace-separated component groups and
/// applies the CSS box replication rules.
///
/// Spec: CSS Box Model Level 3 §4.1 — one value: all sides; two: vertical/horizontal;
/// three: top/horizontal/bottom; four: top/right/bottom/left.
fn expand_box4(declaration: &RawDeclaration, longhands: &[&str; 4], out: &mut Vec<RawDeclaration>) {
    let groups = whitespace_groups(&declaration.value);
    // CSS Values 4 §1.4.2/CSS Cascade 4 §4.1: shorthand grammars accept at most four
    // components; anything longer — or any component invalid for its target longhand —
    // invalidates the *entire* shorthand declaration atomically. The shorthand never
    // cascades as itself.
    if groups.is_empty() || groups.len() > 4 {
        return;
    }
    if groups.len() > 1
        && groups
            .iter()
            .any(|g| crate::properties::is_cascade_wide_keyword(g))
    {
        return;
    }
    // var()-deferred values cannot be validated yet; everything else must satisfy the
    // longhand grammar of every position it replicates into.
    let replicated: Vec<&[ComponentValue]> = match groups.len() {
        1 => vec![groups[0], groups[0], groups[0], groups[0]],
        2 => vec![groups[0], groups[1], groups[0], groups[1]],
        3 => vec![groups[0], groups[1], groups[2], groups[1]],
        _ => vec![groups[0], groups[1], groups[2], groups[3]],
    };
    for (idx, longhand) in longhands.iter().enumerate() {
        let group = replicated[idx];
        if !crate::properties::contains_var_reference_pub(group)
            && !crate::properties::validate_declaration_value(longhand, group)
        {
            return;
        }
    }
    for (idx, longhand) in longhands.iter().enumerate() {
        out.push(RawDeclaration {
            name: (*longhand).to_owned(),
            value: replicated[idx].to_vec(),
            important: declaration.important,
        });
    }
}

/// Expands a two-component shorthand (`first second`); a single value replicates.
///
/// Spec: CSS Cascade Level 4 §4.1 — shorthand expansion is strictly atomic: if there are
/// more than 2 components, CSS-wide keywords are mixed with other tokens, or any target
/// longhand rejects its component, the entire shorthand declaration is discarded.
fn expand_two(declaration: &RawDeclaration, longhands: &[&str; 2], out: &mut Vec<RawDeclaration>) {
    let groups = whitespace_groups(&declaration.value);
    if groups.is_empty() || groups.len() > 2 {
        return;
    }
    if groups.len() > 1
        && groups
            .iter()
            .any(|g| crate::properties::is_cascade_wide_keyword(g))
    {
        return;
    }
    let pair = [
        groups[0],
        if groups.len() == 2 {
            groups[1]
        } else {
            groups[0]
        },
    ];
    for (idx, longhand) in longhands.iter().enumerate() {
        let group = pair[idx];
        if !crate::properties::contains_var_reference_pub(group)
            && !crate::properties::validate_declaration_value(longhand, group)
        {
            return;
        }
    }
    for (idx, longhand) in longhands.iter().enumerate() {
        out.push(RawDeclaration {
            name: (*longhand).to_owned(),
            value: pair[idx].to_vec(),
            important: declaration.important,
        });
    }
}

/// Splits component values into top-level whitespace-separated groups.
pub(crate) fn whitespace_groups(values: &[ComponentValue]) -> Vec<&[ComponentValue]> {
    let mut groups = Vec::new();
    let mut start = 0_usize;
    let mut in_group = false;
    for (idx, value) in values.iter().enumerate() {
        if matches!(value, ComponentValue::PreservedToken(Token::Whitespace)) {
            if in_group {
                groups.push(&values[start..idx]);
                in_group = false;
            }
        } else if !in_group {
            start = idx;
            in_group = true;
        }
    }
    if in_group {
        groups.push(&values[start..]);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_css::parser::parse_component_values_str;

    fn decl(name: &str, value: &str, important: bool) -> RawDeclaration {
        RawDeclaration {
            name: name.to_owned(),
            value: parse_component_values_str(value),
            important,
        }
    }

    fn input(
        name: &str,
        value: &str,
        important: bool,
        origin: CascadeOrigin,
        order: u64,
    ) -> CascadeInput {
        CascadeInput {
            declaration: decl(name, value, important),
            origin,
            context_depth: 0,
            declaration_index: 0,
            element_attached: false,
            layer_position: vec![LAYER_IMPLICIT],
            specificity: Specificity::ZERO,
            proximity: None,
            order,
            css_wide_only: false,
            deferred_shorthand: None,
            precomputed: None,
        }
    }

    #[test]
    fn transition_expands_into_longhands() {
        let expanded = expand_shorthands(&[decl("transition", "opacity 50ms step-start", true)]);
        assert_eq!(expanded.len(), 4);
        assert!(expanded.iter().all(|part| part.important));
        let names: Vec<&str> = expanded.iter().map(|part| part.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "transition-property",
                "transition-duration",
                "transition-timing-function",
                "transition-delay"
            ]
        );
        assert_eq!(expanded[0].value, parse_component_values_str("opacity"));
        assert_eq!(expanded[1].value, parse_component_values_str("0.05s"));
        assert_eq!(expanded[2].value, parse_component_values_str("step-start"));
        assert_eq!(expanded[3].value, parse_component_values_str("0s"));
    }

    #[test]
    fn transition_lists_align_by_single_transition_index() {
        let expanded = expand_shorthands(&[decl(
            "transition",
            "opacity 1s, color 2s ease-out 0.5s",
            false,
        )]);
        assert_eq!(expanded.len(), 4);
        assert_eq!(
            expanded[0].value,
            parse_component_values_str("opacity, color")
        );
        assert_eq!(expanded[1].value, parse_component_values_str("1s, 2s"));
        assert_eq!(
            expanded[2].value,
            parse_component_values_str("ease, ease-out")
        );
        assert_eq!(expanded[3].value, parse_component_values_str("0s, 0.5s"));
    }

    #[test]
    fn transition_none_css_wide_and_invalid_forms() {
        let none = expand_shorthands(&[decl("transition", "none", false)]);
        assert_eq!(none.len(), 4);
        assert_eq!(none[0].value, parse_component_values_str("none"));
        let wide = expand_shorthands(&[decl("transition", "inherit", false)]);
        assert_eq!(wide.len(), 4);
        assert!(
            wide.iter()
                .all(|part| part.value == parse_component_values_str("inherit"))
        );
        for invalid in ["opacity 1s 2s 3s", "opacity -1s", "opacity"] {
            // `opacity` alone is valid (initial duration); the first two are not.
            if invalid == "opacity" {
                assert_eq!(
                    expand_shorthands(&[decl("transition", invalid, false)]).len(),
                    4
                );
            } else {
                assert_eq!(
                    expand_shorthands(&[decl("transition", invalid, false)]).len(),
                    0,
                    "transition: {invalid} must drop atomically"
                );
            }
        }
    }

    #[test]
    fn transition_with_var_stays_deferred() {
        let kept = expand_shorthands(&[decl("transition", "var(--t)", false)]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name, "transition");
        assert_eq!(
            deferred_shorthand("transition"),
            Some(DeferredShorthand::Transition)
        );
        assert_eq!(
            DeferredShorthand::Transition.longhands(),
            vec![
                "transition-property",
                "transition-duration",
                "transition-timing-function",
                "transition-delay"
            ]
        );
    }

    #[test]
    fn border_expands_atomically_and_resets_omitted_parts() {
        let full = expand_shorthands(&[decl("border", "solid green 25px", true)]);
        assert_eq!(full.len(), 17);
        assert!(full.iter().all(|part| part.important));
        assert_eq!(full[0].value, parse_component_values_str("25px"));
        assert_eq!(full[4].value, parse_component_values_str("solid"));
        assert_eq!(full[8].value, parse_component_values_str("green"));
        assert_eq!(full[12].value, parse_component_values_str("initial"));
        let left = expand_shorthands(&[decl("border-left", "dashed", false)]);
        assert_eq!(left.len(), 3);
        assert_eq!(left[0].name, "border-left-width");
        assert_eq!(left[0].value, parse_component_values_str("medium"));
        assert_eq!(left[2].value, parse_component_values_str("currentcolor"));
        for invalid in [
            "red blue",
            "inherit solid",
            "thin 2px",
            "solid 5%",
            "-1px solid",
        ] {
            assert_eq!(
                expand_shorthands(&[decl("border", invalid, false)]).len(),
                0
            );
        }
    }

    #[test]
    fn list_style_expands_atomically_and_resets_omitted_parts() {
        let square = expand_shorthands(&[decl("list-style", "square", false)]);
        assert_eq!(square.len(), 3);
        assert_eq!(square[0].name, "list-style-type");
        assert_eq!(square[0].value, parse_component_values_str("square"));
        assert_eq!(square[1].value, parse_component_values_str("outside"));
        assert_eq!(square[2].value, parse_component_values_str("none"));

        let reordered =
            expand_shorthands(&[decl("list-style", "inside url(marker.png) square", true)]);
        assert_eq!(reordered.len(), 3);
        assert!(reordered.iter().all(|part| part.important));
        assert_eq!(reordered[0].value, parse_component_values_str("square"));
        assert_eq!(reordered[1].value, parse_component_values_str("inside"));
        assert_eq!(
            reordered[2].value,
            parse_component_values_str("url(marker.png)")
        );

        let none = expand_shorthands(&[decl("list-style", "none", false)]);
        assert_eq!(none[0].value, parse_component_values_str("none"));
        assert_eq!(none[2].value, parse_component_values_str("none"));
        let explicit_type = expand_shorthands(&[decl("list-style", "none square", false)]);
        assert_eq!(explicit_type[0].value, parse_component_values_str("square"));
        assert_eq!(explicit_type[2].value, parse_component_values_str("none"));

        for invalid in [
            "inside outside",
            "square decimal",
            "inherit square",
            "none none square",
        ] {
            assert_eq!(
                expand_shorthands(&[decl("list-style", invalid, false)]).len(),
                0
            );
        }
    }

    fn winner_value<'a>(out: &'a [CascadedProperty], property: &str) -> &'a [ComponentValue] {
        out.iter()
            .find(|c| cascade_property_key(&c.input.declaration.name) == property)
            .map_or(&[][..], |c| c.input.declaration.value.as_slice())
    }

    fn has_ident(values: &[ComponentValue], needle: &str) -> bool {
        values
            .iter()
            .any(|v| matches!(v, ComponentValue::PreservedToken(Token::Ident(i)) if i == needle))
    }

    #[test]
    fn animation_resets_only_earlier_components_in_its_declaration_block() {
        let mut inputs = [
            ("animation-name", "earlier"),
            ("animation-duration", "4s"),
            ("animation-timing-function", "linear"),
            ("animation-iteration-count", "3"),
            ("animation-direction", "reverse"),
            ("animation-play-state", "paused"),
            ("animation-delay", "-2s"),
            ("animation-fill-mode", "forwards"),
            ("--animation-delay", "-8s"),
            ("aNimation", "later"),
            ("ANIMATION-DELAY", "-1s"),
        ]
        .map(|(name, value)| input(name, value, false, CascadeOrigin::Author, 5));
        for (index, item) in inputs.iter_mut().enumerate() {
            item.declaration_index = index;
        }
        let mut winners = cascade_declarations(&inputs);
        apply_animation_resets(&mut winners);
        assert_eq!(winners.len(), 3);
        assert!(has_ident(winner_value(&winners, "animation"), "later"));
        assert_eq!(
            winner_value(&winners, "animation-delay"),
            parse_component_values_str("-1s")
        );
        assert_eq!(
            winner_value(&winners, "--animation-delay"),
            parse_component_values_str("-8s")
        );
    }

    #[test]
    fn animation_uses_origin_importance_context_and_layers_before_source_order() {
        use CascadeOrigin::{Author, User};

        let mut shorthand = input("animation", "mark paused", true, Author, 4);
        shorthand.layer_position = vec![1, LAYER_IMPLICIT];
        let mut inner = input("animation-name", "inner", true, Author, 2);
        inner.context_depth = 1;
        let mut earlier_layer = input("animation-delay", "-1s", true, Author, 1);
        earlier_layer.layer_position = vec![0, LAYER_IMPLICIT];
        let mut winners = cascade_declarations(&[
            shorthand,
            inner,
            earlier_layer,
            input("animation-direction", "reverse", true, User, 3),
            input("animation-duration", "2s", true, Author, 5),
            input("animation-play-state", "running", false, Author, 6),
        ]);
        apply_animation_resets(&mut winners);
        assert_eq!(winners.len(), 4);
        assert!(has_ident(winner_value(&winners, "animation-name"), "inner"));
        assert!(has_ident(
            winner_value(&winners, "animation-direction"),
            "reverse"
        ));
        assert_eq!(
            winner_value(&winners, "animation-delay"),
            parse_component_values_str("-1s")
        );
        assert!(has_ident(winner_value(&winners, "animation"), "paused"));
    }

    #[test]
    fn revert_rule_identity_is_the_whole_declaration_block() {
        // Two declarations from one rule share the cascade order key, so rolling back either
        // one removes both. A declaration from another rule at the same specificity is kept:
        // the cascade re-runs rather than trusting source order.
        let same_rule_red = input("color", "red", false, CascadeOrigin::Author, 5);
        let same_rule_blue = input("color", "blue", false, CascadeOrigin::Author, 5);
        let other_rule = input("color", "green", false, CascadeOrigin::Author, 4);
        assert!(!keep_for_revert_rule(&same_rule_red, &same_rule_blue));
        assert!(!keep_for_revert_rule(&same_rule_blue, &same_rule_red));
        assert!(keep_for_revert_rule(&other_rule, &same_rule_red));
        // Cascade order keys are unique per origin: the same number in another origin is a
        // different rule.
        let user_rule = input("color", "green", false, CascadeOrigin::User, 5);
        assert!(keep_for_revert_rule(&user_rule, &same_rule_red));
        // The style attribute is one rule: every inline declaration shares its order key.
        let mut inline_red = input("color", "red", false, CascadeOrigin::Author, u64::MAX);
        inline_red.element_attached = true;
        let mut inline_blue = input("color", "blue", false, CascadeOrigin::Author, u64::MAX);
        inline_blue.element_attached = true;
        assert!(!keep_for_revert_rule(&inline_red, &inline_blue));
    }

    #[test]
    fn importance_beats_normal_and_ua_important_beats_author_important() {
        let inputs = vec![
            input("color", "red", true, CascadeOrigin::Author, 0),
            input("color", "blue", false, CascadeOrigin::Author, 1),
            input("color", "green", true, CascadeOrigin::UserAgent, 0),
        ];
        let out = cascade_declarations(&inputs);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].input.origin, CascadeOrigin::UserAgent);
    }

    #[test]
    fn element_attached_beats_rule_mapped_before_layers() {
        // Probe regression: inline important must beat layered author important.
        let mut layered_important = input("color", "red", true, CascadeOrigin::Author, 0);
        layered_important.layer_position = vec![0, LAYER_IMPLICIT];
        let mut inline_important = input("color", "blue", true, CascadeOrigin::Author, 1);
        inline_important.element_attached = true;
        let out = cascade_declarations(&[layered_important, inline_important]);
        assert!(has_ident(winner_value(&out, "color"), "blue"));

        // Normal element-attached beats layered normal as well.
        let mut layered = input("color", "red", false, CascadeOrigin::Author, 0);
        layered.layer_position = vec![0, LAYER_IMPLICIT];
        let mut inline_normal = input("color", "blue", false, CascadeOrigin::Author, 1);
        inline_normal.element_attached = true;
        let out = cascade_declarations(&[layered, inline_normal]);
        assert!(has_ident(winner_value(&out, "color"), "blue"));

        // But element-attached normal still loses to rule-mapped important (importance first).
        let rule_important = input("color", "red", true, CascadeOrigin::Author, 0);
        let mut inline_normal = input("color", "blue", false, CascadeOrigin::Author, 1);
        inline_normal.element_attached = true;
        let out = cascade_declarations(&[rule_important, inline_normal]);
        assert!(has_ident(winner_value(&out, "color"), "red"));
    }

    #[test]
    fn specificity_precedes_weak_scope_proximity() {
        // Probe regression: unscoped high-specificity must beat scoped lower-specificity.
        // #x (1,0,0) unscoped vs scoped div (0,0,1) with proximity 0.
        let mut unscoped = input("color", "red", false, CascadeOrigin::Author, 0);
        unscoped.specificity = Specificity::new(1, 0, 0);
        let mut scoped = input("color", "blue", false, CascadeOrigin::Author, 1);
        scoped.specificity = Specificity::new(0, 0, 1);
        scoped.proximity = Some(0);
        let out = cascade_declarations(&[scoped, unscoped]);
        assert!(has_ident(winner_value(&out, "color"), "red"));
    }

    #[test]
    fn proximity_breaks_specificity_ties_with_finite_beating_infinite() {
        let mut near = input("color", "red", false, CascadeOrigin::Author, 0);
        near.proximity = Some(0);
        let mut far = input("color", "blue", false, CascadeOrigin::Author, 1);
        far.proximity = Some(2);
        // Equal specificity: nearer scope wins even though it is earlier in source order.
        let out = cascade_declarations(&[near.clone(), far]);
        assert!(has_ident(winner_value(&out, "color"), "red"));

        // CSS Cascade 6 §3.5.5: unscoped declarations have infinite proximity, so the
        // scoped declaration wins the tie even though the unscoped one is later.
        let unscoped = input("color", "green", false, CascadeOrigin::Author, 2);
        let out = cascade_declarations(&[near.clone(), unscoped]);
        assert!(has_ident(winner_value(&out, "color"), "red"));
    }

    #[test]
    fn nested_layer_tree_positions_compare_correctly() {
        // Spec example ordering: direct rules in @layer a sort AFTER nested a.b rules
        // (implicit sub-layer after nested layers), so for normal declarations direct-in-a wins.
        let mut in_nested = input("color", "red", false, CascadeOrigin::Author, 0);
        in_nested.layer_position = vec![0, 0, LAYER_IMPLICIT]; // a.b implicit sublayer
        let mut direct_in_a = input("color", "blue", false, CascadeOrigin::Author, 1);
        direct_in_a.layer_position = vec![0, LAYER_IMPLICIT]; // a implicit sublayer
        let out = cascade_declarations(&[in_nested, direct_in_a]);
        assert!(has_ident(winner_value(&out, "color"), "blue"));

        // Important reverses: nested a.b important beats direct-in-a important.
        let mut in_nested = input("color", "red", true, CascadeOrigin::Author, 0);
        in_nested.layer_position = vec![0, 0, LAYER_IMPLICIT];
        let mut direct_in_a = input("color", "blue", true, CascadeOrigin::Author, 1);
        direct_in_a.layer_position = vec![0, LAYER_IMPLICIT];
        let out = cascade_declarations(&[in_nested, direct_in_a]);
        assert!(has_ident(winner_value(&out, "color"), "red"));

        // Unlayered beats all layered normal.
        let unlayered = input("color", "green", false, CascadeOrigin::Author, 2);
        let mut in_nested = input("color", "red", false, CascadeOrigin::Author, 0);
        in_nested.layer_position = vec![0, 0, LAYER_IMPLICIT];
        let out = cascade_declarations(&[in_nested, unlayered]);
        assert!(has_ident(winner_value(&out, "color"), "green"));
    }

    #[test]
    fn custom_property_names_are_case_sensitive() {
        let upper = input("--A", "red", false, CascadeOrigin::Author, 0);
        let lower = input("--a", "blue", false, CascadeOrigin::Author, 1);
        let out = cascade_declarations(&[upper, lower]);
        // Both survive as distinct properties.
        assert_eq!(out.len(), 2);
        // Standard properties fold case.
        let upper = input("COLOR", "red", false, CascadeOrigin::Author, 0);
        let lower = input("color", "blue", false, CascadeOrigin::Author, 1);
        let out = cascade_declarations(&[upper, lower]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn margin_expands_with_box_replication() {
        let expanded = expand_shorthands(&[decl("margin", "1px 2px 3px", false)]);
        assert_eq!(expanded.len(), 4);
        assert_eq!(expanded[0].name, "margin-top");
        assert_eq!(expanded[3].name, "margin-left");
        assert!(expanded[3].value.iter().any(|v| {
            matches!(v, ComponentValue::PreservedToken(Token::Dimension { unit, .. }) if unit == "px")
        }));
    }

    #[test]
    fn two_component_and_all_shorthands_are_strictly_atomic() {
        // Invalid `all: red` drops completely.
        assert_eq!(expand_shorthands(&[decl("all", "red", false)]).len(), 0);
        assert_ne!(expand_shorthands(&[decl("all", "initial", false)]).len(), 0);

        // Invalid second component drops entire shorthand atomically.
        assert_eq!(
            expand_shorthands(&[decl("overflow", "hidden bogus", false)]).len(),
            0
        );
        // Overlong two-component shorthand drops completely (never pushed raw).
        assert_eq!(
            expand_shorthands(&[decl("overflow", "hidden auto scroll", false)]).len(),
            0
        );

        // Valid `gap` and `overscroll-behavior` expand cleanly.
        let gap = expand_shorthands(&[decl("gap", "10px 20px", false)]);
        assert_eq!(gap.len(), 2);
        assert_eq!(gap[0].name, "row-gap");
        assert_eq!(gap[1].name, "column-gap");

        let overscroll = expand_shorthands(&[decl("overscroll-behavior", "contain", false)]);
        assert_eq!(overscroll.len(), 2);
        assert_eq!(overscroll[0].name, "overscroll-behavior-x");
        assert_eq!(overscroll[1].name, "overscroll-behavior-y");
    }

    #[test]
    fn font_shorthand_sets_size_line_height_and_family_and_resets_the_rest() {
        let expanded = expand_shorthands(&[decl("font", "italic bold 100px/1 Ahem", false)]);
        assert_eq!(
            expanded.len(),
            FONT_LONGHANDS.len() + FONT_RESETS.len(),
            "the shorthand must not survive as `font`"
        );
        let has_named = |name: &str, ident: &str| {
            expanded
                .iter()
                .any(|declaration| declaration.name == name && has_ident(&declaration.value, ident))
        };
        assert!(has_named("font-style", "italic"));
        assert!(has_named("font-variant-caps", "normal"));
        assert!(has_named("font-size-adjust", "none"));
        assert!(has_named("font-variation-settings", "normal"));
        assert!(has_named("font-weight", "bold"));
        assert!(has_named("font-stretch", "normal"));
        assert!(expanded.iter().any(|declaration| {
            declaration.name == "font-size"
                && matches!(
                    declaration.value.as_slice(),
                    [ComponentValue::PreservedToken(Token::Dimension { value, unit, .. })]
                        if value.to_bits() == 100.0_f64.to_bits() && unit == "px"
                )
        }));
        assert!(expanded.iter().any(|declaration| {
            declaration.name == "line-height"
                && matches!(
                    declaration.value.as_slice(),
                    [ComponentValue::PreservedToken(Token::Number { value, .. })]
                        if value.to_bits() == 1.0_f64.to_bits()
                )
        }));
        assert!(has_named("font-family", "Ahem"));
        assert!(has_named("font-kerning", "auto"));
        assert!(has_named("font-feature-settings", "normal"));
        assert!(has_named("font-variant-position", "normal"));
        assert!(has_named("font-language-override", "normal"));
        assert!(has_named("font-size-adjust", "none"));

        assert!(
            expand_shorthands(&[decl("font", "16px", false)]).is_empty(),
            "a font without a family is invalid"
        );
        let system = expand_shorthands(&[decl("font", "caption", false)]);
        assert_eq!(system.len(), 1);
        assert_eq!(system[0].name, "font");
        let inherited = expand_shorthands(&[decl("font", "inherit", false)]);
        // Spec: CSS Fonts 4 §2.7 — seven longhands written, twelve reset.
        assert_eq!(inherited.len(), 19);
        assert!(
            inherited
                .iter()
                .all(|declaration| has_ident(&declaration.value, "inherit"))
        );

        let none = expand_shorthands(&[decl("font-synthesis", "none", false)]);
        assert_eq!(none.len(), 4);
        assert!(none.iter().all(|d| has_ident(&d.value, "none")));

        let weight_only = expand_shorthands(&[decl("font-synthesis", "weight", false)]);
        assert_eq!(weight_only.len(), 4);
        assert!(
            weight_only
                .iter()
                .any(|d| d.name == "font-synthesis-weight" && has_ident(&d.value, "auto"))
        );
        assert!(
            weight_only
                .iter()
                .any(|d| d.name == "font-synthesis-style" && has_ident(&d.value, "none"))
        );

        let override_after = expand_shorthands(&[
            decl("font-synthesis", "none", false),
            decl("font-synthesis-weight", "auto", false),
        ]);
        let last_weight = override_after
            .iter()
            .rev()
            .find(|d| d.name == "font-synthesis-weight");
        assert!(last_weight.is_some_and(|d| has_ident(&d.value, "auto")));

        let shorthand_after = expand_shorthands(&[
            decl("font-synthesis-weight", "auto", false),
            decl("font-synthesis", "style", false),
        ]);
        let last_weight_after = shorthand_after
            .iter()
            .rev()
            .find(|d| d.name == "font-synthesis-weight");
        assert!(last_weight_after.is_some_and(|d| has_ident(&d.value, "none")));

        assert_eq!(
            expand_shorthands(&[decl("font-synthesis", "none weight", false)]).len(),
            0
        );
        assert_eq!(
            expand_shorthands(&[decl("font-synthesis", "weight weight", false)]).len(),
            0
        );
        assert_eq!(
            expand_shorthands(&[decl("font-synthesis", "bogus", false)]).len(),
            0
        );
    }

    #[test]
    fn flex_and_flex_flow_shorthands_expand_to_longhands() {
        let one = expand_shorthands(&[decl("flex", "1", true)]);
        assert_eq!(one.len(), 3);
        assert!(one.iter().all(|d| d.important));
        assert_eq!(one[0].name, "flex-grow");
        assert_eq!(one[0].value, parse_component_values_str("1"));
        assert_eq!(one[1].name, "flex-shrink");
        assert_eq!(one[1].value, parse_component_values_str("1"));
        assert_eq!(one[2].name, "flex-basis");
        assert_eq!(one[2].value, parse_component_values_str("0%"));

        let none = expand_shorthands(&[decl("flex", "none", false)]);
        assert_eq!(none[0].value, parse_component_values_str("0"));
        assert_eq!(none[1].value, parse_component_values_str("0"));
        assert_eq!(none[2].value, parse_component_values_str("auto"));

        let auto = expand_shorthands(&[decl("flex", "auto", false)]);
        assert_eq!(auto[0].value, parse_component_values_str("1"));
        assert_eq!(auto[1].value, parse_component_values_str("1"));
        assert_eq!(auto[2].value, parse_component_values_str("auto"));

        let two_nums = expand_shorthands(&[decl("flex", "2 0", false)]);
        assert_eq!(two_nums[0].value, parse_component_values_str("2"));
        assert_eq!(two_nums[1].value, parse_component_values_str("0"));
        assert_eq!(two_nums[2].value, parse_component_values_str("0%"));

        let reordered = expand_shorthands(&[decl("flex", "50px 3 2", false)]);
        assert_eq!(reordered[0].value, parse_component_values_str("3"));
        assert_eq!(reordered[1].value, parse_component_values_str("2"));
        assert_eq!(reordered[2].value, parse_component_values_str("50px"));

        assert_eq!(expand_shorthands(&[decl("flex", "-1", false)]), []);
        assert_eq!(expand_shorthands(&[decl("flex", "1 10px 2", false)]), []);
        assert_eq!(expand_shorthands(&[decl("flex", "none 1", false)]), []);

        let flow = expand_shorthands(&[decl("flex-flow", "wrap column-reverse", false)]);
        assert_eq!(flow.len(), 2);
        assert_eq!(flow[0].name, "flex-direction");
        assert_eq!(flow[0].value, parse_component_values_str("column-reverse"));
        assert_eq!(flow[1].name, "flex-wrap");
        assert_eq!(flow[1].value, parse_component_values_str("wrap"));
        assert_eq!(
            expand_shorthands(&[decl("flex-flow", "row column", false)]),
            []
        );
    }

    #[test]
    fn background_position_and_image_shorthands_reset_background_color() {
        let zero_pos = expand_shorthands(&[decl("background", "0 0", false)]);
        assert_eq!(zero_pos.len(), BACKGROUND_LONGHANDS.len());
        let bg_color = zero_pos
            .iter()
            .find(|d| d.name == "background-color")
            .map(|d| &d.value);
        assert_eq!(bg_color, Some(&parse_component_values_str("transparent")));
        let bg_pos = zero_pos
            .iter()
            .find(|d| d.name == "background-position")
            .map(|d| &d.value);
        assert_eq!(bg_pos, Some(&parse_component_values_str("0 0")));

        let grad = expand_shorthands(&[decl("background", "linear-gradient(red, blue)", false)]);
        assert_eq!(grad.len(), BACKGROUND_LONGHANDS.len());
        let grad_color = grad
            .iter()
            .find(|d| d.name == "background-color")
            .map(|d| &d.value);
        assert_eq!(grad_color, Some(&parse_component_values_str("transparent")));
    }

    #[test]
    fn container_shorthand_expands_name_and_type() {
        // Spec: CSS Conditional Rules Level 5 §5.1.2 — `container: <name> [ / <type> ]?`.
        let both = expand_shorthands(&[decl("container", "ci-hero / inline-size", false)]);
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].name, "container-name");
        assert_eq!(both[0].value, parse_component_values_str("ci-hero"));
        assert_eq!(both[1].name, "container-type");
        assert_eq!(both[1].value, parse_component_values_str("inline-size"));

        // Omitted type resets `container-type` to initial `normal`.
        let name_only = expand_shorthands(&[decl("container", "sidebar card", true)]);
        assert_eq!(name_only.len(), 2);
        assert_eq!(name_only[0].name, "container-name");
        assert!(name_only[0].important);
        assert_eq!(name_only[1].name, "container-type");
        assert_eq!(name_only[1].value, parse_component_values_str("normal"));
        assert!(name_only[1].important);

        // Invalid container-type drops the entire shorthand.
        assert_eq!(
            expand_shorthands(&[decl("container", "sidebar / bogus", false)]).len(),
            0
        );
        assert_eq!(
            expand_shorthands(&[decl("container", "a / size / inline-size", false)]).len(),
            0
        );

        // Variable reference defers expansion.
        let deferred = expand_shorthands(&[decl("container", "var(--c)", false)]);
        assert_eq!(deferred.len(), 1);
        assert_eq!(deferred[0].name, "container");
    }

    #[test]
    fn multi_layer_background_shorthand_expands_into_all_longhands() {
        // Spec: CSS Backgrounds 3 §3.10 — multi-layer `background` shorthand expands
        // cleanly into all 8 longhands (including after `var()` substitution).
        let multi = expand_shorthands(&[decl(
            "background",
            "radial-gradient(80% 60% at 100% 0%, #ffffff1f 0%, transparent 70%), linear-gradient(150deg, #f46a25 0%, #b33200 100%)",
            false,
        )]);
        assert_eq!(multi.len(), BACKGROUND_LONGHANDS.len());
        let by_name = |n: &str| {
            multi
                .iter()
                .find(|d| d.name == n)
                .map(|d| ae_css::parser::serialize_component_values(&d.value))
        };
        assert!(
            by_name("background-image")
                .is_some_and(|v| v.contains("radial-gradient") && v.contains("linear-gradient"))
        );
        assert_eq!(by_name("background-color").as_deref(), Some("transparent"));
        assert_eq!(
            by_name("background-repeat").as_deref(),
            Some("repeat, repeat")
        );

        let full = expand_shorthands(&[decl(
            "background",
            "url(hero.png) no-repeat center / cover padding-box border-box #112233",
            false,
        )]);
        assert_eq!(full.len(), BACKGROUND_LONGHANDS.len());
        let full_by = |n: &str| {
            full.iter()
                .find(|d| d.name == n)
                .map(|d| ae_css::parser::serialize_component_values(&d.value))
        };
        assert_eq!(full_by("background-repeat").as_deref(), Some("no-repeat"));
        assert_eq!(full_by("background-position").as_deref(), Some("center"));
        assert_eq!(full_by("background-size").as_deref(), Some("cover"));
        assert_eq!(full_by("background-origin").as_deref(), Some("padding-box"));
        assert_eq!(full_by("background-clip").as_deref(), Some("border-box"));
        assert_eq!(full_by("background-color").as_deref(), Some("#112233"));

        // Color on a non-final layer is invalid per CSS Backgrounds 3 §3.10 and must not expand.
        let bad = expand_shorthands(&[decl(
            "background",
            "red, linear-gradient(blue, green)",
            false,
        )]);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].name, "background");
    }

    #[test]
    fn grid_template_shorthand_expands_all_forms() {
        // Spec: CSS Grid Layout Level 2 §7.4 (`grid-template`).
        let by = |decls: &[RawDeclaration], name: &str| {
            decls
                .iter()
                .find(|d| d.name == name)
                .map(|d| ae_css::parser::serialize_component_values(&d.value))
        };

        let none = expand_shorthands(&[decl("grid-template", "none", false)]);
        assert_eq!(none.len(), GRID_TEMPLATE_LONGHANDS.len());
        assert_eq!(by(&none, "grid-template-rows").as_deref(), Some("none"));
        assert_eq!(by(&none, "grid-template-columns").as_deref(), Some("none"));
        assert_eq!(by(&none, "grid-template-areas").as_deref(), Some("none"));

        let tracks =
            expand_shorthands(&[decl("grid-template", "100px 1fr / repeat(3, 1fr)", true)]);
        assert_eq!(tracks.len(), 3);
        assert!(tracks.iter().all(|d| d.important));
        assert_eq!(
            by(&tracks, "grid-template-rows").as_deref(),
            Some("100px 1fr")
        );
        assert_eq!(
            by(&tracks, "grid-template-columns").as_deref(),
            Some("repeat(3, 1fr)")
        );
        assert_eq!(by(&tracks, "grid-template-areas").as_deref(), Some("none"));

        let areas = expand_shorthands(&[decl(
            "grid-template",
            r#"[header-top] "a a" 50px [header-bottom] [main-top] "b c" / 1fr 2fr"#,
            false,
        )]);
        assert_eq!(areas.len(), 3);
        assert_eq!(
            by(&areas, "grid-template-rows").as_deref(),
            Some("[header-top] 50px [header-bottom main-top] auto")
        );
        assert_eq!(
            by(&areas, "grid-template-columns").as_deref(),
            Some("1fr 2fr")
        );
        assert_eq!(
            by(&areas, "grid-template-areas").as_deref(),
            Some(r#""a a" "b c""#)
        );

        let inherit = expand_shorthands(&[decl("grid-template", "inherit", false)]);
        assert_eq!(inherit.len(), 3);
        assert!(
            inherit
                .iter()
                .all(|d| { ae_css::parser::serialize_component_values(&d.value) == "inherit" })
        );

        // Invalid forms: `repeat()` in areas columns, ragged rows, extra slash, unknown ident.
        assert_eq!(
            expand_shorthands(&[decl("grid-template", r#""a b" / repeat(2, 1fr)"#, false)]),
            []
        );
        assert_eq!(
            expand_shorthands(&[decl("grid-template", r#""a b" "c""#, false)]),
            []
        );
        assert_eq!(
            expand_shorthands(&[decl("grid-template", "1fr / 1fr / 1fr", false)]),
            []
        );
        assert_eq!(
            expand_shorthands(&[decl("grid-template", "auto-flow / 1fr", false)]),
            []
        );
    }

    #[test]
    fn grid_shorthand_expands_auto_flow_and_template_forms() {
        // Spec: CSS Grid Layout Level 2 §7.5 (`grid`).
        let by = |decls: &[RawDeclaration], name: &str| {
            decls
                .iter()
                .find(|d| d.name == name)
                .map(|d| ae_css::parser::serialize_component_values(&d.value))
        };

        // Row auto-flow shorthand (e.g. `grid: auto-flow / 1fr 1fr 1fr`).
        let row_flow = expand_shorthands(&[decl("grid", "auto-flow / 1fr 1fr 1fr", false)]);
        assert_eq!(row_flow.len(), GRID_LONGHANDS.len());
        assert_eq!(by(&row_flow, "grid-template-rows").as_deref(), Some("none"));
        assert_eq!(
            by(&row_flow, "grid-template-columns").as_deref(),
            Some("1fr 1fr 1fr")
        );
        assert_eq!(
            by(&row_flow, "grid-template-areas").as_deref(),
            Some("none")
        );
        assert_eq!(by(&row_flow, "grid-auto-rows").as_deref(), Some("auto"));
        assert_eq!(by(&row_flow, "grid-auto-columns").as_deref(), Some("auto"));
        assert_eq!(by(&row_flow, "grid-auto-flow").as_deref(), Some("row"));

        // Dense row auto-flow with explicit auto-rows track size.
        let dense_row =
            expand_shorthands(&[decl("grid", "dense auto-flow 80px / repeat(2, 1fr)", true)]);
        assert_eq!(dense_row.len(), 6);
        assert!(dense_row.iter().all(|d| d.important));
        assert_eq!(by(&dense_row, "grid-auto-rows").as_deref(), Some("80px"));
        assert_eq!(
            by(&dense_row, "grid-auto-flow").as_deref(),
            Some("row dense")
        );
        assert_eq!(
            by(&dense_row, "grid-template-columns").as_deref(),
            Some("repeat(2, 1fr)")
        );

        // Column auto-flow with explicit auto-columns track size.
        let col_flow =
            expand_shorthands(&[decl("grid", "100px 200px / auto-flow dense 50px", false)]);
        assert_eq!(col_flow.len(), 6);
        assert_eq!(
            by(&col_flow, "grid-template-rows").as_deref(),
            Some("100px 200px")
        );
        assert_eq!(
            by(&col_flow, "grid-template-columns").as_deref(),
            Some("none")
        );
        assert_eq!(by(&col_flow, "grid-auto-rows").as_deref(), Some("auto"));
        assert_eq!(by(&col_flow, "grid-auto-columns").as_deref(), Some("50px"));
        assert_eq!(
            by(&col_flow, "grid-auto-flow").as_deref(),
            Some("column dense")
        );

        // Template form resets all auto longhands to initial values.
        let tmpl = expand_shorthands(&[decl("grid", "1fr / 1fr 2fr", false)]);
        assert_eq!(tmpl.len(), 6);
        assert_eq!(by(&tmpl, "grid-template-rows").as_deref(), Some("1fr"));
        assert_eq!(
            by(&tmpl, "grid-template-columns").as_deref(),
            Some("1fr 2fr")
        );
        assert_eq!(by(&tmpl, "grid-auto-flow").as_deref(), Some("row"));

        // Invalid forms are rejected (both expansion and `@supports` validation).
        assert_eq!(
            expand_shorthands(&[decl("grid", "auto-flow / auto-flow", false)]),
            []
        );
        assert_eq!(expand_shorthands(&[decl("grid", "dense / 1fr", false)]), []);
        assert_eq!(expand_shorthands(&[decl("grid", "bogus", false)]), []);

        // `var()` defers expansion until substitution time.
        let deferred = expand_shorthands(&[decl("grid", "auto-flow / var(--cols)", false)]);
        assert_eq!(deferred.len(), 1);
        assert_eq!(deferred[0].name, "grid");
        assert_eq!(deferred_shorthand("grid"), Some(DeferredShorthand::Grid));
        assert_eq!(
            deferred_shorthand("grid-template"),
            Some(DeferredShorthand::GridTemplate)
        );
    }

    #[test]
    fn grid_placement_shorthands_expand_to_longhands_and_allow_later_overrides() {
        // Spec: CSS Grid Layout Level 1 §8.4 — `grid-column`, `grid-row`, and
        // `grid-area` expand into longhands so a later `grid-column-end` overrides
        // only the end line (e.g. `grid-column: content` + `grid-column-end: extended-full-end`).
        let by = |list: &[RawDeclaration], name: &str| -> Option<String> {
            list.iter()
                .find(|d| d.name == name)
                .map(|d| ae_css::parser::serialize_component_values(&d.value))
        };

        let col_named = expand_shorthands(&[decl("grid-column", "content", false)]);
        assert_eq!(col_named.len(), 2);
        assert_eq!(
            by(&col_named, "grid-column-start").as_deref(),
            Some("content")
        );
        assert_eq!(
            by(&col_named, "grid-column-end").as_deref(),
            Some("content")
        );

        let col_num = expand_shorthands(&[decl("grid-column", "2", false)]);
        assert_eq!(by(&col_num, "grid-column-start").as_deref(), Some("2"));
        assert_eq!(by(&col_num, "grid-column-end").as_deref(), Some("auto"));

        let col_pair = expand_shorthands(&[decl("grid-column", "1 / -1", true)]);
        assert_eq!(by(&col_pair, "grid-column-start").as_deref(), Some("1"));
        assert_eq!(by(&col_pair, "grid-column-end").as_deref(), Some("-1"));
        assert!(col_pair.iter().all(|d| d.important));

        let row_span = expand_shorthands(&[decl("grid-row", "span 2 / 5", false)]);
        assert_eq!(by(&row_span, "grid-row-start").as_deref(), Some("span 2"));
        assert_eq!(by(&row_span, "grid-row-end").as_deref(), Some("5"));

        let area_one = expand_shorthands(&[decl("grid-area", "hero", false)]);
        assert_eq!(area_one.len(), 4);
        for lh in GRID_AREA_LONGHANDS {
            assert_eq!(by(&area_one, lh).as_deref(), Some("hero"));
        }

        let area_two = expand_shorthands(&[decl("grid-area", "1 / main", false)]);
        assert_eq!(by(&area_two, "grid-row-start").as_deref(), Some("1"));
        assert_eq!(by(&area_two, "grid-column-start").as_deref(), Some("main"));
        assert_eq!(by(&area_two, "grid-row-end").as_deref(), Some("auto"));
        assert_eq!(by(&area_two, "grid-column-end").as_deref(), Some("main"));

        let area_four = expand_shorthands(&[decl("grid-area", "1 / 2 / 3 / 4", false)]);
        assert_eq!(by(&area_four, "grid-row-start").as_deref(), Some("1"));
        assert_eq!(by(&area_four, "grid-column-start").as_deref(), Some("2"));
        assert_eq!(by(&area_four, "grid-row-end").as_deref(), Some("3"));
        assert_eq!(by(&area_four, "grid-column-end").as_deref(), Some("4"));

        // Invalid slash forms drop cleanly.
        assert_eq!(
            expand_shorthands(&[decl("grid-column", "1 / 2 / 3", false)]),
            []
        );
        assert_eq!(
            expand_shorthands(&[decl("grid-area", "1 / 2 / 3 / 4 / 5", false)]),
            []
        );
        assert_eq!(expand_shorthands(&[decl("grid-column", "/ 2", false)]), []);

        // `var()` defers expansion until substitution.
        let deferred = expand_shorthands(&[decl("grid-column", "var(--col)", false)]);
        assert_eq!(deferred.len(), 1);
        assert_eq!(deferred[0].name, "grid-column");
    }
}
