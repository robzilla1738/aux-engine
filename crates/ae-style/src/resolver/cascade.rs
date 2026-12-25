use super::AncestorStyles;
use super::CascadeBoundary;
use super::FIRST_LETTER;
use super::FIRST_LINE;
use super::PartStyle;
use super::PreExpandedInput;
use super::RegisteredProperty;
use super::SlotStyle;
use super::StyleResolver;
use super::conditions::canonicalize_registered_tokens;
use super::conditions::registered_inherits_of;
use super::conditions::registered_initial_of;
use super::conditions::trim_keyword;
use super::conditions::validate_registered_syntax;
use super::markers;
use super::matching::RULE_MASK_AFTER;
use super::matching::RULE_MASK_BEFORE;
use super::matching::RULE_MASK_ELEMENT;
use super::matching::RULE_MASK_FIRST_LETTER;
use super::matching::RULE_MASK_FIRST_LINE;
use super::matching::RULE_MASK_OTHER_PSEUDO;
use super::matching::ScopeCacheEntry;
use super::matching::rule_match_cached;
use super::presentational;
use super::share::ShareKey;
use super::share::SharedStyle;
use super::share::first_letter_longhand;
use super::share::first_line_longhand;
use super::share::pseudo_share_salt;
use crate::bloom::StyleBloom;
use crate::cascade::CascadeInput;
use crate::cascade::CascadeOrigin;
use crate::cascade::CascadedProperty;
use crate::cascade::LAYER_IMPLICIT;
use crate::cascade::cascade_declarations;
use crate::cascade::cascade_property_key;
use crate::cascade::deferred_shorthand;
use crate::cascade::expand_shorthands;
use crate::computed::ComputedStyle;
use crate::computed::CustomProperties;
use crate::computed::CustomPropertyLookup;
use crate::computed::PropertyMap;
use crate::computed::compute_value;
use crate::computed::cyclic_custom_properties;
use crate::computed::initial_value;
use crate::computed::is_inherited_property;
use crate::computed::property_id;
use crate::computed::substitute_var;
use crate::computed::tokens_contain_tree_counting;
use crate::container::ResolvedContainers;
use crate::element::Element;
use crate::matcher::MatchingContext;
use crate::properties::validate_declaration_value;
use crate::rule_tree::RuleStep;
use ae_css::PseudoElement;
use ae_css::parser::ComponentValue;
use ae_css::parser::RawDeclaration;
use ae_css::parser::parse_declaration_list;
use ae_css::stylesheet::LayerSegment;
use ae_css::tokenizer::Token;
use std::collections::HashMap;
use std::sync::Arc;
impl StyleResolver {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn cascade_at_with_bloom<E: Element>(
        &mut self,
        element: &E,
        pseudo: Option<&PseudoElement>,
        pseudo_chain: &[PseudoElement],
        ancestors: &AncestorStyles<'_, E>,
        host: Option<&E>,
        shadow: Option<&Self>,
        assignments: &[SlotStyle<'_, E>],
        parts: &[PartStyle<'_, E>],
        shared_bloom: Option<&StyleBloom>,
    ) -> Arc<ComputedStyle> {
        let parent = ancestors.parent;
        let parent_style = parent.cloned();
        let containers = ResolvedContainers {
            lookup: ancestors.lookup,
            originating: pseudo.and(parent).map(|style| (element, style)),
        };
        // Inline declarations: element-attached, author origin. The sharing key keeps the
        // original attribute text; serialization would erase comments inside idents.
        // A pseudo-element does not take the originating element's inline style.
        let inline_text = if pseudo.is_some() {
            String::new()
        } else {
            element.style_attribute().unwrap_or_default()
        };
        let mut inline = if inline_text.is_empty() {
            Vec::new()
        } else {
            parse_declaration_list(&inline_text)
        };

        // CSS Cascade 5 §6.1. The animation sample wins over all normal rules
        // (including the last inline declaration) and loses to every !important.
        // Feed only value tokens into a fixed longhand, never declaration text.
        let sampled = pseudo
            .is_none()
            .then(|| element.animated_list_image())
            .flatten()
            .map(str::to_owned);
        if let Some(image) = sampled.as_deref() {
            inline.push(RawDeclaration {
                name: "list-style-image".to_owned(),
                value: ae_css::parser::parse_component_values_str(image),
                important: false,
            });
        }
        let sampled_display = pseudo
            .is_none()
            .then(|| element.animated_display())
            .flatten()
            .map(str::to_owned);
        if let Some(display) = sampled_display.as_deref() {
            inline.push(RawDeclaration {
                name: "display".to_owned(),
                value: ae_css::parser::parse_component_values_str(display),
                important: false,
            });
        }

        let owned_bloom;
        let bloom = if let Some(bloom) = shared_bloom {
            bloom
        } else {
            owned_bloom = StyleBloom::from_bits(element.ancestor_bloom_bits());
            &owned_bloom
        };

        let can_share =
            sampled.is_none() && shadow.is_none() && assignments.is_empty() && parts.is_empty();
        let mut inputs: Vec<CascadeInput> = Vec::new();
        let mut matched_own: Vec<(
            usize,
            usize,
            ae_css::selector::Specificity,
            Option<u32>,
            u64,
        )> = Vec::new();
        let mut has_rule_tree_counting = false;
        let mut steps: Vec<RuleStep> = Vec::new();
        let mut profile_parts: Vec<u8> = Vec::new();
        // Layer order and namespaces stay local to each tree. Only author
        // rules cross an encapsulation boundary: inward through `::slotted()`,
        // outward through `::part()`, and into a hosted shadow tree.
        let mut contexts = Vec::new();
        for (sheet_idx, entry) in self.indices.iter().enumerate() {
            contexts.push((
                &*self,
                Some(sheet_idx),
                entry,
                host,
                element,
                CascadeBoundary::Own,
                0_isize,
            ));
        }
        // CSS Shadow 1 §5.4. Inside a shadow tree, `:host::part()` is not an
        // outward cascade crossing: the declaration's tree context is still the
        // shadow tree itself. The selector merely round-trips through the host
        // to name a part exposed by that host, so the tree's own resolver needs
        // a second matching interpretation at context depth zero.
        if let Some(originating_host) = host
            && let Some(exposure) = parts.iter().find(|part| {
                part.originating_host == *originating_host && !part.requires_host_selector
            })
        {
            for (sheet_idx, entry) in self.indices.iter().enumerate() {
                contexts.push((
                    &*self,
                    Some(sheet_idx),
                    entry,
                    host,
                    originating_host,
                    CascadeBoundary::Part {
                        element,
                        names: exposure.names,
                        requires_host_selector: true,
                    },
                    0_isize,
                ));
            }
        }
        let mut inner_depth = 0_usize;
        for assigned in assignments {
            inner_depth += 1;
            let depth = isize::try_from(inner_depth).unwrap_or(isize::MAX);
            for entry in assigned
                .resolver
                .indices
                .iter()
                .filter(|entry| entry.origin == CascadeOrigin::Author)
            {
                contexts.push((
                    assigned.resolver,
                    None,
                    entry,
                    Some(&assigned.host),
                    &assigned.slot,
                    CascadeBoundary::Slotted(element),
                    depth,
                ));
            }
        }
        if let Some(tree) = shadow {
            inner_depth += 1;
            let depth = isize::try_from(inner_depth).unwrap_or(isize::MAX);
            for entry in tree
                .indices
                .iter()
                .filter(|entry| entry.origin == CascadeOrigin::Author)
            {
                contexts.push((
                    tree,
                    None,
                    entry,
                    Some(element),
                    element,
                    CascadeBoundary::Own,
                    depth,
                ));
            }
        }
        for part in parts {
            let depth = -isize::try_from(part.depth).unwrap_or(isize::MAX);
            for entry in part
                .resolver
                .indices
                .iter()
                .filter(|entry| entry.origin == CascadeOrigin::Author)
            {
                contexts.push((
                    part.resolver,
                    None,
                    entry,
                    part.boundary_host.as_ref(),
                    &part.originating_host,
                    CascadeBoundary::Part {
                        element,
                        names: part.names,
                        requires_host_selector: part.requires_host_selector,
                    },
                    depth,
                ));
            }
        }
        let wanted_pseudo_mask = match pseudo {
            None => RULE_MASK_ELEMENT,
            Some(PseudoElement::Before) => RULE_MASK_BEFORE,
            Some(PseudoElement::After) => RULE_MASK_AFTER,
            Some(PseudoElement::FirstLine) => RULE_MASK_FIRST_LINE,
            Some(PseudoElement::FirstLetter) => RULE_MASK_FIRST_LETTER,
            Some(_) => RULE_MASK_OTHER_PSEUDO,
        };
        if can_share
            && pseudo_chain.is_empty()
            && pseudo.is_some_and(|p| {
                !matches!(
                    p,
                    PseudoElement::DetailsContent
                        | PseudoElement::Placeholder
                        | PseudoElement::FileSelectorButton
                )
            })
            && !self
                .indices
                .iter()
                .any(|entry| (entry.sheet_pseudo_mask & wanted_pseudo_mask) != 0)
        {
            return Arc::new(ComputedStyle::default());
        }
        let mut candidate_buf = Vec::new();
        for (tree, own_sheet_idx, sheet_entry, matching_host, subject, boundary, context_depth) in
            contexts
        {
            let sheet_ord = sheet_entry.sheet_ord;
            let filter_own_pseudo =
                matches!(boundary, CascadeBoundary::Own) && pseudo_chain.is_empty();
            if filter_own_pseudo && (sheet_entry.sheet_pseudo_mask & wanted_pseudo_mask) == 0 {
                continue;
            }
            let active_index = if filter_own_pseudo {
                match pseudo {
                    None => &sheet_entry.element_index,
                    Some(PseudoElement::Before) => &sheet_entry.pseudo_indices[0],
                    Some(PseudoElement::After) => &sheet_entry.pseudo_indices[1],
                    Some(PseudoElement::FirstLine) => &sheet_entry.pseudo_indices[2],
                    Some(PseudoElement::FirstLetter) => &sheet_entry.pseudo_indices[3],
                    Some(_) => &sheet_entry.pseudo_indices[4],
                }
            } else {
                &sheet_entry.index
            };
            let base_ctx: MatchingContext<'_, E> = MatchingContext {
                scope: None,
                pseudo,
                pseudo_chain,
                namespaces: &sheet_entry.namespaces,
                // Quirks mode folds the case of ids and classes, the filter does not.
                bloom: (matches!(boundary, CascadeBoundary::Own) && !subject.in_quirks_mode())
                    .then_some(bloom),
                host: matching_host,
                default_namespace: sheet_entry.default_namespace.as_deref(),
            };
            active_index.candidates_into(subject, &mut candidate_buf);
            let mut scope_cache: Option<Vec<Option<ScopeCacheEntry<E>>>> = None;
            for &rule_idx in &candidate_buf {
                if filter_own_pseudo
                    && (sheet_entry.rule_pseudo_mask[rule_idx] & wanted_pseudo_mask) == 0
                {
                    continue;
                }
                let Some(rule) = sheet_entry.sheet.style_rules.get(rule_idx) else {
                    continue;
                };
                if !tree.conditions_match(element, rule, &containers) {
                    continue;
                }
                // Try every eligible scope root. Specificity wins, then the closest root
                // whose selector actually matches (CSS Cascade 6 §3.5).
                let Some((specificity, proximity)) = rule_match_cached(
                    rule,
                    sheet_entry,
                    rule_idx,
                    subject,
                    &base_ctx,
                    &boundary,
                    &mut scope_cache,
                ) else {
                    continue;
                };
                steps.push(RuleStep {
                    sheet: u32::try_from(sheet_ord).unwrap_or(u32::MAX),
                    rule: u32::try_from(rule_idx).unwrap_or(u32::MAX),
                });
                // Share-profile: cascade-relevant per-rule inputs (specificity + proximity)
                // must participate in the sharing key — identical matched-rule paths with
                // different specificities or proximities cascade differently.
                profile_parts.extend_from_slice(&specificity.ids.to_le_bytes());
                profile_parts.extend_from_slice(&specificity.classes.to_le_bytes());
                profile_parts.extend_from_slice(&specificity.types.to_le_bytes());
                profile_parts.extend_from_slice(&proximity.unwrap_or(u32::MAX).to_le_bytes());
                let order = (sheet_ord << 32) | u64::from(rule.source_order);
                has_rule_tree_counting |= sheet_entry.rule_has_tree_counting[rule_idx];
                if can_share && let Some(sheet_idx) = own_sheet_idx {
                    matched_own.push((sheet_idx, rule_idx, specificity, proximity, order));
                } else {
                    let layer_position = &sheet_entry.rule_layers[rule_idx];
                    // Declarations are already expanded and grammar-validated per rule on `SheetIndex`.
                    for pre in &sheet_entry.rule_inputs[rule_idx] {
                        inputs.push(CascadeInput {
                            declaration: pre.declaration.clone(),
                            origin: sheet_entry.origin,
                            context_depth,
                            element_attached: false,
                            layer_position: layer_position.clone(),
                            specificity,
                            proximity,
                            order,
                            declaration_index: pre.declaration_index,
                            css_wide_only: pre.css_wide_only,
                            deferred_shorthand: pre.deferred_shorthand,
                            precomputed: pre.static_value.clone(),
                        });
                    }
                }
            }
        }
        // HTML presentational hints: author origin, pre-layer, specificity 0, order 0
        // (WHATWG HTML §15.2 & CSS Cascade 5 §6.1). Loses to every author rule.
        let hints = if pseudo.is_none() {
            presentational::collect_hints(element)
        } else {
            Vec::new()
        };
        let svg_viewbox_auto =
            pseudo.is_none() && presentational::svg_needs_default_viewbox_width(element);
        if svg_viewbox_auto {
            profile_parts.extend_from_slice(b"SV");
        }
        if !hints.is_empty() {
            profile_parts.push(b'H');
            for hint in &hints {
                profile_parts.extend_from_slice(hint.name.as_bytes());
                profile_parts.push(b'=');
                profile_parts.extend_from_slice(
                    ae_css::parser::serialize_component_values(&hint.value).as_bytes(),
                );
                profile_parts.push(b';');
            }
        }
        if pseudo.is_some_and(|p| {
            !matches!(
                p,
                PseudoElement::DetailsContent
                    | PseudoElement::Placeholder
                    | PseudoElement::FileSelectorButton
            )
        }) && pseudo_chain.is_empty()
            && steps.is_empty()
            && inputs.is_empty()
            && hints.is_empty()
        {
            return Arc::new(ComputedStyle::default());
        }

        let has_tree_counting = has_rule_tree_counting
            || hints
                .iter()
                .any(|decl| tokens_contain_tree_counting(&decl.value))
            || inline
                .iter()
                .any(|decl| tokens_contain_tree_counting(&decl.value))
            || parent_style
                .as_ref()
                .is_some_and(|p| p.custom_properties.has_tree_counting());
        let tree_counts = has_tree_counting.then(|| element_sibling_counts(element));
        if let Some((si, sc)) = tree_counts {
            profile_parts.extend_from_slice(&si.to_le_bytes());
            profile_parts.extend_from_slice(&sc.to_le_bytes());
        }

        // A second rule tree has its own sheet ordinals. Its
        // matched path cannot be interned in the outer tree's cache.
        if !can_share {
            if !hints.is_empty() {
                let hint_layer = vec![0];
                append_expanded_inputs(
                    &mut inputs,
                    &hints,
                    &CascadeSlot {
                        origin: CascadeOrigin::Author,
                        context_depth: 0,
                        element_attached: false,
                        layer_position: &hint_layer,
                        specificity: ae_css::selector::Specificity::ZERO,
                        proximity: None,
                        order: 0,
                    },
                );
            }
            if pseudo.is_none() && !inline.is_empty() {
                let inline_layer = vec![LAYER_IMPLICIT];
                append_expanded_inputs(
                    &mut inputs,
                    &inline,
                    &CascadeSlot {
                        origin: CascadeOrigin::Author,
                        context_depth: 0,
                        element_attached: true,
                        layer_position: &inline_layer,
                        specificity: ae_css::selector::Specificity::ZERO,
                        proximity: None,
                        order: u64::MAX,
                    },
                );
            }
            let inner: Vec<_> = assignments
                .iter()
                .map(|slot| slot.resolver.markers.as_ref())
                .chain(shadow.map(|tree| tree.markers.as_ref()))
                .collect();
            let outer = Self::outward_marker_scopes(parts);
            let winners = cascade_declarations(&inputs);
            let mut style = self.compute_style(
                &inputs,
                winners,
                parent,
                &self.property_registry,
                pseudo,
                &inner,
                &outer,
                tree_counts.unwrap_or((1, 1)),
            );
            if svg_viewbox_auto {
                presentational::apply_svg_viewbox_default_width(&mut style);
            }
            return style;
        }

        // Style sharing: intern the matched-rule path and consult the cache before paying
        // for input materialization, cascade, and computation. Equality confirms the original
        // text and profile.
        let path = self.rule_tree.path(&steps);
        let mut inline_hash = if inline_text.is_empty() {
            0
        } else {
            Self::fnv(inline_text.as_bytes())
        };
        // The pseudo is a cascade input. An empty rule path must not share with
        // the originating element's own style.
        if let Some(pseudo) = pseudo {
            inline_hash ^= pseudo_share_salt(pseudo);
        }
        if !pseudo_chain.is_empty() {
            inline_hash ^= Self::fnv(format!("{pseudo_chain:?}").as_bytes());
        }
        let parent_id = parent_style
            .as_ref()
            .map_or(0, |arc| Arc::as_ptr(arc).addr());
        let proximity_hash = Self::fnv(&profile_parts);
        let samples_hash = match (&sampled, &sampled_display) {
            (None, None) => 0,
            (image, display) => Self::fnv(
                format!(
                    "{}\0{}",
                    image.as_deref().unwrap_or(""),
                    display.as_deref().unwrap_or("")
                )
                .as_bytes(),
            ),
        };
        let share_key = ShareKey {
            path_id: std::rc::Rc::as_ptr(&path).addr(),
            inline_hash,
            parent_id,
            proximity_hash,
            samples_hash,
        };
        let pass = self.pass;
        if let Some(hit) = self.sharing_cache.get_mut(&share_key).and_then(|bucket| {
            bucket
                .iter_mut()
                .find(|record| {
                    record.inline == inline_text
                        && record.profile == profile_parts
                        && record.sample_image == sampled
                        && record.sample_display == sampled_display
                        && record
                            .parent
                            .as_ref()
                            .map_or(0, |arc| Arc::as_ptr(arc).addr())
                            == parent_id
                })
                .map(|record| {
                    record.last_pass = pass;
                    Arc::clone(&record.style)
                })
        }) {
            return hit;
        }

        // Cache miss: materialize CascadeInputs from matched own-tree rules, hints, and inline.
        for (sheet_idx, rule_idx, specificity, proximity, order) in matched_own {
            let sheet_entry = &self.indices[sheet_idx];
            let layer_position = &sheet_entry.rule_layers[rule_idx];
            for pre in &sheet_entry.rule_inputs[rule_idx] {
                inputs.push(CascadeInput {
                    declaration: pre.declaration.clone(),
                    origin: sheet_entry.origin,
                    context_depth: 0,
                    element_attached: false,
                    layer_position: layer_position.clone(),
                    specificity,
                    proximity,
                    order,
                    declaration_index: pre.declaration_index,
                    css_wide_only: pre.css_wide_only,
                    deferred_shorthand: pre.deferred_shorthand,
                    precomputed: pre.static_value.clone(),
                });
            }
        }
        if !hints.is_empty() {
            let hint_layer = vec![0];
            append_expanded_inputs(
                &mut inputs,
                &hints,
                &CascadeSlot {
                    origin: CascadeOrigin::Author,
                    context_depth: 0,
                    element_attached: false,
                    layer_position: &hint_layer,
                    specificity: ae_css::selector::Specificity::ZERO,
                    proximity: None,
                    order: 0,
                },
            );
        }
        if pseudo.is_none() && !inline.is_empty() {
            let inline_layer = vec![LAYER_IMPLICIT];
            append_expanded_inputs(
                &mut inputs,
                &inline,
                &CascadeSlot {
                    origin: CascadeOrigin::Author,
                    context_depth: 0,
                    element_attached: true,
                    layer_position: &inline_layer,
                    specificity: ae_css::selector::Specificity::ZERO,
                    proximity: None,
                    order: u64::MAX,
                },
            );
        }

        let winners = cascade_declarations(&inputs);
        let mut style = self.compute_style(
            &inputs,
            winners,
            parent_style.as_ref(),
            &self.property_registry,
            pseudo,
            &[],
            &[],
            tree_counts.unwrap_or((1, 1)),
        );
        if svg_viewbox_auto {
            presentational::apply_svg_viewbox_default_width(&mut style);
        }

        self.sharing_cache
            .entry(share_key)
            .or_default()
            .push(SharedStyle {
                inline: inline_text,
                profile: profile_parts,
                sample_image: sampled,
                sample_display: sampled_display,
                style: Arc::clone(&style),
                parent: parent_style,
                last_pass: pass,
            });
        style
    }

    /// Computes the final style from cascaded winners: custom properties (with substitution
    /// and cyclic handling), cascade-wide keywords, rollback keywords, typed computation,
    /// and inheritance.
    #[allow(clippy::too_many_arguments)]
    fn compute_style(
        &self,
        inputs: &[CascadeInput],
        mut cascaded: Vec<crate::cascade::CascadedProperty>,
        parent_style: Option<&Arc<ComputedStyle>>,
        registry: &HashMap<String, RegisteredProperty>,
        pseudo: Option<&PseudoElement>,
        inner: &[&markers::MarkerScope],
        outer: &[Option<&markers::MarkerScope>],
        tree_counts: (i64, i64),
    ) -> Arc<ComputedStyle> {
        // Pass 1: custom properties. CSS-wide keywords are interpreted at cascaded-value
        // time (CSS Cascade 5 §7.3): they never survive as literal tokens in the computed
        // custom property map.
        let mut own_custom: HashMap<String, Vec<ComponentValue>> = HashMap::new();
        let mut invalidated_custom: Vec<String> = Vec::new();
        let empty_custom = CustomProperties::new();
        let inherited_custom: &CustomProperties =
            parent_style.map_or(&empty_custom, |parent| &parent.custom_properties);
        for winner in &cascaded {
            let name = &winner.input.declaration.name;
            if !name.starts_with("--") {
                continue;
            }
            match resolve_custom_property_with_rollback(
                &winner.input,
                inputs,
                name,
                inherited_custom,
                registry,
            ) {
                CustomPropertyOutcome::Value(tokens) => {
                    own_custom.insert(name.clone(), tokens);
                }
                CustomPropertyOutcome::GuaranteedInvalid => {
                    invalidated_custom.push(name.clone());
                }
            }
        }
        let custom = compute_custom_properties_registered(
            inherited_custom,
            &own_custom,
            &invalidated_custom,
            registry,
        );
        let mut had_invalid_var = false;
        overlay_deferred_shorthands(&mut cascaded, &custom, &mut had_invalid_var);
        crate::cascade::apply_animation_resets(&mut cascaded);
        // Custom properties already ran from the unfiltered winners. Drop longhands
        // `::first-line` does not apply (CSS 2.1 §5.12.1) after shorthand expansion
        // so a deferred `font` or `background` is not discarded by its shorthand name.
        if pseudo == Some(&FIRST_LINE) {
            cascaded.retain(|winner| first_line_longhand(&winner.input.declaration.name));
        } else if pseudo == Some(&FIRST_LETTER) {
            cascaded.retain(|winner| first_letter_longhand(&winner.input.declaration.name));
        }

        // Pass 2: regular longhands. Deferred shorthands have already been expanded
        // against the substituted value, or replaced with `unset` when that value is invalid.
        let mut style = ComputedStyle {
            box_pseudo: match pseudo {
                Some(PseudoElement::Before) => Some(crate::computed::BoxPseudo::Before),
                Some(PseudoElement::After) => Some(crate::computed::BoxPseudo::After),
                Some(PseudoElement::FirstLetter) => Some(crate::computed::BoxPseudo::FirstLetter),
                Some(PseudoElement::DetailsContent) => {
                    Some(crate::computed::BoxPseudo::DetailsContent)
                }
                Some(PseudoElement::Placeholder) => Some(crate::computed::BoxPseudo::Placeholder),
                Some(PseudoElement::FileSelectorButton) => {
                    Some(crate::computed::BoxPseudo::FileSelectorButton)
                }
                _ => None,
            },
            properties: PropertyMap::default(),
            custom_properties: custom,
            had_invalid_var: false,
            ..ComputedStyle::default()
        };
        let mut effective_winners: Vec<(String, CascadeInput)> = Vec::new();
        for winner in &cascaded {
            if winner.input.declaration.name.starts_with("--") {
                continue;
            }
            let name = winner.input.declaration.name.to_ascii_lowercase();
            let Some(prop_id) = property_id(&name) else {
                continue;
            };
            if let Some(effective) = Self::resolve_property_with_rollback(
                &mut style,
                &name,
                prop_id,
                inputs,
                &winner.input,
                parent_style,
                &mut had_invalid_var,
                (&self.markers, inner, outer),
                tree_counts,
            ) {
                effective_winners.push((name, effective));
            }
        }

        // Spec: CSS Color Level 4 §4.4 — `color: currentcolor` behaves as `color: inherit`.
        let color_id = property_id("color");
        if let Some(cid) = color_id
            && matches!(
                style.properties.get_id(cid),
                Some(crate::computed::PropertyValue::Keyword(k)) if k == "currentcolor"
            )
        {
            style.properties.remove_id(cid);
            Self::inherit_or_initial(&mut style, "color", cid, parent_style, true);
            if style.specified.contains_id(cid) {
                style.color_from_inherit = true;
            }
        }

        // Pass 3: inheritance for inherited properties never declared.
        if let Some(parent) = parent_style {
            if let Some(list_id) = property_id("list-style-type")
                && !style.properties.contains_id(list_id)
                && parent.properties.contains_id(list_id)
            {
                style.marker_binding.clone_from(&parent.marker_binding);
            }
            if !parent.cssom_color_tokens.is_empty() {
                for (id, tokens) in parent.cssom_color_tokens.iter_ids() {
                    if crate::computed::is_inherited_id(id)
                        && !style.properties.contains_id(id)
                        && parent.properties.contains_id(id)
                    {
                        style.cssom_color_tokens.insert_id(id, tokens.clone());
                    }
                }
            }
            style.properties.inherit_from(&parent.properties);
        }
        self.markers
            .animate(&mut style, &cascaded, inner, outer, self.animation_time_ms);
        if !effective_winners.is_empty() {
            project_logical_box_properties(&mut style, &effective_winners);
        }
        // CSS Color 5 §7 and CSS Color Adjustment 1 §3.1. Select the
        // image before inheritance by descendants. Honor the user's
        // preference if the element supports both schemes.
        let dark = if style.specified.contains("color-scheme") {
            style.get("color-scheme").is_some_and(|value| {
                let scheme = value.serialize().to_ascii_lowercase();
                scheme.split_ascii_whitespace().any(|s| s == "dark")
                    && (self.media.prefers_color_scheme.eq_ignore_ascii_case("dark")
                        || !scheme.split_ascii_whitespace().any(|s| s == "light"))
            })
        } else {
            parent_style.is_some_and(|parent| parent.dark_color_scheme)
        };
        style.dark_color_scheme = dark;
        if let Some(list_image_id) = property_id("list-style-image")
            && let Some(crate::computed::PropertyValue::Tokens(values)) =
                style.get_id(list_image_id)
            && let Some(image) = ae_css::property::list_style_image(values, dark)
        {
            style.properties.insert_id(
                list_image_id,
                crate::computed::PropertyValue::Tokens(vec![image]),
            );
        }
        for (prop, allow_comma_list) in [
            ("background-image", true),
            ("border-image-source", false),
            ("content", false),
        ] {
            if let Some(prop_id) = property_id(prop)
                && let Some(crate::computed::PropertyValue::Tokens(values)) = style.get_id(prop_id)
                && ae_css::property::contains_light_dark_function(values)
                && let Some(resolved) =
                    ae_css::property::resolve_image_light_dark_list(values, dark, allow_comma_list)
            {
                style
                    .properties
                    .insert_id(prop_id, crate::computed::PropertyValue::Tokens(resolved));
            }
        }
        // Pass 4: `currentcolor` and `light-dark()` resolution. CSS Color 4 §4.4 + Color 5 §3–§5:
        // `currentcolor` (bare or nested in `color-mix()`, `color-layers()`,
        // `light-dark()`, `contrast-color()`, or relative syntax) resolves against the
        // element's own used `color` at used-value time. Only the `color`
        // property itself (and `light-dark()` expressions without `currentcolor`)
        // freeze here; every `currentcolor`-dependent property stays live so that
        // `inherit` and property inheritance re-resolve it against the inheriting
        // element's own color (WPT `*-currentcolor-*` reftests).
        let inherited = parent_style
            .and_then(|parent| color_id.and_then(|cid| parent.properties.get_id(cid)))
            .and_then(|value| match value {
                crate::computed::PropertyValue::Color(color) => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| ae_css::color::Rgba::from_u8(0, 0, 0, 255));
        if let Some(cid) = color_id {
            if let Some(value) = style.properties.get_mut_id(cid)
                && let crate::computed::PropertyValue::DynamicColor(dynamic) = value
            {
                let resolved = dynamic.resolve(inherited, dark);
                *value = crate::computed::PropertyValue::Color(resolved);
            }
            if let Some(tokens) = style.cssom_color_tokens.get_id(cid) {
                if let [ComponentValue::PreservedToken(Token::Ident(ident))] =
                    ae_css::parser::trim_whitespace_slice(tokens)
                    && let Some(sys) = ae_css::color::lookup_system_color_for_scheme(
                        &ident.to_ascii_lowercase(),
                        dark,
                    )
                {
                    style
                        .properties
                        .insert_id(cid, crate::computed::PropertyValue::Color(sys));
                    style.cssom_color_tokens.remove_id(cid);
                } else if ae_css::color::parse_color_from_values(tokens)
                    .is_ok_and(|c| c.uses_currentcolor() || c.uses_light_dark())
                {
                    let parent_color_tokens = parent_style
                        .and_then(|p| p.cssom_color_tokens.get_id(cid).map(Vec::as_slice));
                    if let Some(frozen) = ae_css::color::serialize_cssom_color(
                        tokens,
                        inherited,
                        parent_color_tokens,
                        dark,
                    ) {
                        style
                            .cssom_color_tokens
                            .insert_id(cid, ae_css::parser::parse_component_values_str(&frozen));
                    }
                }
            }
        }
        let own_current = style.current_color();
        let box_shadow_id = property_id("box-shadow");
        let text_shadow_id = property_id("text-shadow");
        let mut resolved_sys_props = Vec::new();
        let mut frozen_light_dark_props = Vec::new();
        let color_tokens = &style.cssom_color_tokens;
        style.properties.for_each_mut_id(|id, value| {
            if color_id == Some(id) {
                return;
            }
            if matches!(value, crate::computed::PropertyValue::Keyword(keyword) if keyword == "currentcolor")
            {
                *value = crate::computed::PropertyValue::DynamicColor(
                    ae_css::color::CssColor::CurrentColor,
                );
            } else if let crate::computed::PropertyValue::DynamicColor(dynamic) = value
                && !dynamic.uses_currentcolor()
            {
                if dynamic.uses_light_dark()
                    && let Some(tokens) = color_tokens.get_id(id)
                    && let Some(frozen) =
                        ae_css::color::serialize_cssom_color(tokens, own_current, None, dark)
                {
                    frozen_light_dark_props
                        .push((id, ae_css::parser::parse_component_values_str(&frozen)));
                }
                *value = crate::computed::PropertyValue::Color(dynamic.resolve(own_current, dark));
            } else if !color_tokens.is_empty()
                && let Some(tokens) = color_tokens.get_id(id)
                && let [ComponentValue::PreservedToken(Token::Ident(ident))] =
                    ae_css::parser::trim_whitespace_slice(tokens)
                && let Some(sys) =
                    ae_css::color::lookup_system_color_for_scheme(&ident.to_ascii_lowercase(), dark)
            {
                *value = crate::computed::PropertyValue::Color(sys);
                resolved_sys_props.push(id);
            } else if (box_shadow_id == Some(id) || text_shadow_id == Some(id))
                && let crate::computed::PropertyValue::Tokens(tokens) = value
                && tokens.iter().any(|cv| {
                    matches!(cv, ComponentValue::PreservedToken(Token::Ident(ident))
                        if ae_css::color::lookup_system_color_for_scheme(
                            &ident.to_ascii_lowercase(),
                            dark,
                        )
                        .is_some())
                })
            {
                let mut rewritten = Vec::with_capacity(tokens.len());
                for cv in tokens.iter() {
                    if let ComponentValue::PreservedToken(Token::Ident(ident)) = cv
                        && let Some(sys) = ae_css::color::lookup_system_color_for_scheme(
                            &ident.to_ascii_lowercase(),
                            dark,
                        )
                    {
                        rewritten.extend(ae_css::parser::parse_component_values_str(
                            &ae_css::color::serialize_cssom_rgba(sys),
                        ));
                    } else {
                        rewritten.push(cv.clone());
                    }
                }
                *tokens = rewritten;
            }
        });
        for prop_id in resolved_sys_props {
            style.cssom_color_tokens.remove_id(prop_id);
        }
        for (prop_id, tokens) in frozen_light_dark_props {
            style.cssom_color_tokens.insert_id(prop_id, tokens);
        }
        style.registered_colors =
            crate::computed::RegisteredColors::compute(&style, registry, dark);
        style.had_invalid_var = had_invalid_var;
        if self.media.width > 0.0 && self.media.height > 0.0 {
            style.viewport_width = Some(self.media.width);
            style.viewport_height = Some(self.media.height);
        }
        self.absolutize_font_size(&mut style, parent_style);
        style.intern();
        Arc::new(style)
    }

    /// Computes the element's `math-depth` integer from its cascaded value and
    /// its parent's computed depth.
    ///
    /// Spec: `MathML` Core §2.1.1 (`math-depth`): `auto-add` adds one when the
    /// element's computed `math-style` is `compact`; `add(<integer>)` adds its
    /// argument; a plain integer is absolute. The computed value is inherited.
    #[allow(clippy::cast_possible_truncation)]
    fn resolve_math_depth(
        style: &mut ComputedStyle,
        parent_style: Option<&Arc<ComputedStyle>>,
    ) -> i32 {
        use crate::computed::PropertyValue;
        let computed_depth = |s: &ComputedStyle| match s.get("math-depth") {
            Some(PropertyValue::Number(n)) if n.is_finite() => Some(n.round() as i32),
            _ => None,
        };
        let parent_depth = parent_style.and_then(|p| computed_depth(p)).unwrap_or(0);
        let depth = match style.properties.get("math-depth").cloned() {
            Some(PropertyValue::Number(n)) if n.is_finite() => n.round() as i32,
            Some(PropertyValue::Keyword(keyword)) if keyword == "auto-add" => {
                let compact = matches!(
                    style.properties.get("math-style"),
                    Some(PropertyValue::Keyword(style_math)) if style_math == "compact"
                );
                parent_depth.saturating_add(i32::from(compact))
            }
            Some(PropertyValue::Tokens(tokens)) => match tokens.as_slice() {
                [ComponentValue::Function { name, value }] if name.eq_ignore_ascii_case("add") => {
                    match crate::computed::math_depth_integer_argument(value) {
                        Some(delta) => parent_depth.saturating_add(delta),
                        None => parent_depth,
                    }
                }
                _ => parent_depth,
            },
            _ => parent_depth,
        };
        if let Some(math_depth_id) = property_id("math-depth") {
            style
                .properties
                .insert_id(math_depth_id, PropertyValue::Number(f64::from(depth)));
        }
        depth
    }

    /// Spec: CSS Fonts 4 §5 and CSS Values 4 §5.1.2, §6.1.1. Relative and
    /// viewport-percentage font sizes compute once before inheritance. On the
    /// root, rem and rlh refer to initial metrics to avoid a circular dependency.
    #[allow(clippy::cast_possible_truncation)]
    fn absolutize_font_size(
        &self,
        style: &mut ComputedStyle,
        parent_style: Option<&Arc<ComputedStyle>>,
    ) {
        use crate::computed::PropertyValue;
        use ae_css::values::{LengthPercentage, LengthUnit};
        let depth = Self::resolve_math_depth(style, parent_style);
        let parent_depth = parent_style
            .and_then(|parent| match parent.get("math-depth") {
                Some(PropertyValue::Number(n)) if n.is_finite() => Some(n.round() as i32),
                _ => None,
            })
            .unwrap_or(0);
        let parent_px = parent_style
            .and_then(|parent| parent.font_size_px())
            .unwrap_or(16.0);
        let mut context = Self::font_value_context(parent_px, self.media.width, self.media.height);
        style.root_metrics.clone_from(&self.root_metrics);
        if let Some(parent) = parent_style {
            style.root_font_size_px = parent.root_font_size_px;
            style.root_line_height_px = parent.root_line_height_px;
            context.root_font_size = parent.root_font_size_px.unwrap_or(16.0);
            context.root_line_height = parent.root_line_height_px.unwrap_or(19.2);
            context.root_metrics = self.root_metrics.as_deref().copied().unwrap_or_default();
            if let Some(provider) = self.font_metrics.as_deref() {
                context.element_metrics = provider.metrics(parent, parent_px);
            }
        }
        let resolved = match style.properties.get("font-size") {
            Some(PropertyValue::Number(number)) if number.abs() <= f64::EPSILON => Some(0.0),
            Some(PropertyValue::Percentage(percent)) => Some(parent_px * percent / 100.0),
            Some(PropertyValue::LengthPercentage(length)) => match length {
                LengthPercentage::Length(value, unit)
                    if unit.is_element_font_relative()
                        || unit.is_root_font_relative()
                        || unit.is_viewport_relative()
                        || *unit == LengthUnit::Rlh
                        || (*unit == LengthUnit::Rem && parent_style.is_none()) =>
                {
                    Some(unit.resolve_px(*value, &context))
                }
                LengthPercentage::Calc(_) => length.resolve(&context),
                _ => None,
            },
            Some(PropertyValue::Keyword(keyword)) if keyword == "smaller" => Some(parent_px / 1.2),
            Some(PropertyValue::Keyword(keyword)) if keyword == "larger" => Some(parent_px * 1.2),
            // Spec: MathML Core §2.1.1 and §3 — `font-size: math` scales the
            // parent's used size by the script script-level factor for each
            // step between the parent's depth and this element's. Faces without
            // a `MATH` table use the default factor 0.71 per step.
            Some(PropertyValue::Keyword(keyword)) if keyword == "math" => {
                let delta = depth.saturating_sub(parent_depth).clamp(-1000, 1000);
                let factor = 0.71_f64.powi(delta);
                let size = parent_px * factor;
                size.is_finite().then_some(size.max(0.0))
            }
            _ => None,
        };
        if let Some(px) = resolved
            && let Some(font_size_id) = property_id("font-size")
        {
            style.properties.insert_id(
                font_size_id,
                PropertyValue::LengthPercentage(LengthPercentage::Length(
                    px.max(0.0),
                    LengthUnit::Px,
                )),
            );
        }
        if parent_style.is_none() {
            let root = style.font_size_px().unwrap_or(16.0);
            style.root_font_size_px = Some(root);
            context.font_size = root;
            context.root_font_size = root;
            context.percentage_basis = Some(root);
            style.root_line_height_px = Some(match style.get("line-height") {
                Some(PropertyValue::Number(n)) => root * n,
                Some(PropertyValue::Percentage(p)) => root * p / 100.0,
                Some(PropertyValue::LengthPercentage(length)) => {
                    length.resolve(&context).unwrap_or(root * 1.2)
                }
                _ => root * 1.2,
            });
        }
    }

    /// Value context for font-relative, root-relative, and viewport-relative
    /// `font-size` resolution (CSS Values 4 §5.1.1–§5.1.2).
    fn font_value_context(
        parent_px: f64,
        viewport_width: f64,
        viewport_height: f64,
    ) -> ae_css::values::ValueContext {
        ae_css::values::ValueContext {
            viewport_width,
            viewport_height,
            small_viewport_width: viewport_width,
            small_viewport_height: viewport_height,
            large_viewport_width: viewport_width,
            large_viewport_height: viewport_height,
            dynamic_viewport_width: viewport_width,
            dynamic_viewport_height: viewport_height,
            font_size: parent_px,
            root_font_size: 16.0,
            line_height: parent_px * 1.2,
            root_line_height: 19.2,
            percentage_basis: Some(parent_px),
            container_width: None,
            container_height: None,
            is_vertical_writing_mode: false,
            root_metrics: ae_css::values::RootFontMetrics::default(),
            element_metrics: ae_css::values::RootFontMetrics::default(),
        }
    }

    /// Resolves one standard property from its winning cascaded declaration, looping through
    /// arbitrary chains of `revert` and `revert-layer` (including those produced via `var()`).
    ///
    /// Spec: CSS Cascade Level 5 §7.3.4 (`revert`) and §7.3.5 (`revert-layer`).
    #[allow(clippy::too_many_arguments)]
    fn resolve_property_with_rollback(
        style: &mut ComputedStyle,
        name: &str,
        prop_id: crate::generated_properties::PropertyId,
        all_inputs: &[CascadeInput],
        winner: &CascadeInput,
        parent_style: Option<&Arc<ComputedStyle>>,
        had_invalid_var: &mut bool,
        scopes: (
            &markers::MarkerScope,
            &[&markers::MarkerScope],
            &[Option<&markers::MarkerScope>],
        ),
        tree_counts: (i64, i64),
    ) -> Option<CascadeInput> {
        // Fast path for precomputed static stylesheet declarations: already
        // grammar-validated and free of var()/env()/tree-counting/CSS-wide keywords.
        if let Some(static_val) = &winner.precomputed {
            style.properties.insert_id(prop_id, static_val.clone());
            if crate::computed::is_color_property(name) {
                style
                    .cssom_color_tokens
                    .insert_id(prop_id, winner.declaration.value.clone());
            }
            if name == "list-style-type" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, winner.context_depth)
                    .bind(style);
            } else if name == "font-family" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, winner.context_depth)
                    .bind_font_family(style);
            }
            Self::note_specified(style, name, prop_id, false);
            return is_box_logical_pair_property(name).then(|| winner.clone());
        }

        let mut current = winner.clone();
        let mut remaining: Option<Vec<CascadeInput>> = None;

        loop {
            let mut resolved_tokens = if trim_keyword(&current.declaration.value).is_some() {
                current.declaration.value.clone()
            } else if let Ok(substituted) =
                substitute_var(&current.declaration.value, &style.custom_properties)
            {
                substituted
            } else {
                *had_invalid_var = true;
                Self::inherit_or_initial(style, name, prop_id, parent_style, false);
                Self::note_specified(style, name, prop_id, name == "color");
                return Some(current);
            };
            if tokens_contain_tree_counting(&resolved_tokens) {
                resolved_tokens =
                    substitute_tree_counting(&resolved_tokens, tree_counts.0, tree_counts.1);
            }

            if let Some(keyword) = trim_keyword(&resolved_tokens) {
                match keyword.as_str() {
                    "inherit" => {
                        Self::inherit_or_initial(style, name, prop_id, parent_style, true);
                        Self::note_specified(style, name, prop_id, name == "color");
                        if !crate::computed::is_inherited_property(name) {
                            style.parent_dependent.insert_id(prop_id);
                        }
                        return Some(current);
                    }
                    "initial" => {
                        if let Some(value) = initial_value(name) {
                            style.properties.insert_id(prop_id, value);
                        }
                        Self::note_specified(style, name, prop_id, false);
                        return Some(current);
                    }
                    "revert" => {
                        let pool = remaining.get_or_insert_with(|| {
                            all_inputs
                                .iter()
                                .filter(|input| {
                                    cascade_property_key(&input.declaration.name) == name
                                })
                                .cloned()
                                .collect()
                        });
                        let excluded_origin = current.origin;
                        pool.retain(|input| keep_for_revert(input, excluded_origin));
                        let winners = cascade_declarations(pool);
                        if let Some(next) = winners.into_iter().next() {
                            current = next.input;
                            continue;
                        }
                        Self::inherit_or_initial(style, name, prop_id, parent_style, false);
                        return None;
                    }
                    "revert-layer" => {
                        let pool = remaining.get_or_insert_with(|| {
                            all_inputs
                                .iter()
                                .filter(|input| {
                                    cascade_property_key(&input.declaration.name) == name
                                })
                                .cloned()
                                .collect()
                        });
                        let excluded = current.clone();
                        pool.retain(|input| keep_for_revert_layer(input, &excluded));
                        let winners = cascade_declarations(pool);
                        if let Some(next) = winners.into_iter().next() {
                            current = next.input;
                            continue;
                        }
                        Self::inherit_or_initial(style, name, prop_id, parent_style, false);
                        return None;
                    }
                    "revert-rule" => {
                        let pool = remaining.get_or_insert_with(|| {
                            all_inputs
                                .iter()
                                .filter(|input| {
                                    cascade_property_key(&input.declaration.name) == name
                                })
                                .cloned()
                                .collect()
                        });
                        let excluded = current.clone();
                        pool.retain(|input| crate::cascade::keep_for_revert_rule(input, &excluded));
                        let winners = cascade_declarations(pool);
                        if let Some(next) = winners.into_iter().next() {
                            current = next.input;
                            continue;
                        }
                        Self::inherit_or_initial(style, name, prop_id, parent_style, false);
                        return None;
                    }
                    // `unset` (Cascade 5 §7.3.2). `trim_keyword` only yields CSS-wide keywords.
                    _ => {
                        Self::inherit_or_initial(style, name, prop_id, parent_style, false);
                        Self::note_specified(
                            style,
                            name,
                            prop_id,
                            name == "color" && is_inherited_property(name),
                        );
                        return Some(current);
                    }
                }
            }

            // Spec: CSS Cascade Level 5 §3.3 — longhands expanded from `all` accept only a
            // CSS-wide keyword after substitution. A non-keyword value invalidates every
            // expanded longhand (computed as `unset`), rather than applying to the subset
            // of longhands whose own grammar would accept it.
            if current.css_wide_only || !validate_declaration_value(name, &resolved_tokens) {
                *had_invalid_var = true;
                Self::inherit_or_initial(style, name, prop_id, parent_style, false);
                Self::note_specified(
                    style,
                    name,
                    prop_id,
                    name == "color" && is_inherited_property(name),
                );
                return Some(current);
            }
            let value = compute_value(name, &resolved_tokens);
            style.properties.insert_id(prop_id, value);
            if crate::computed::is_color_property(name) {
                style.cssom_color_tokens.insert_id(prop_id, resolved_tokens);
            }
            if name == "list-style-type" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, current.context_depth)
                    .bind(style);
            } else if name == "font-family" {
                scopes
                    .0
                    .at_depth(scopes.1, scopes.2, current.context_depth)
                    .bind_font_family(style);
            }
            Self::note_specified(style, name, prop_id, false);
            return is_box_logical_pair_property(name).then_some(current);
        }
    }

    /// Records a winning declaration. `revert` that falls off the cascade does not call this.
    fn note_specified(
        style: &mut ComputedStyle,
        name: &str,
        prop_id: crate::generated_properties::PropertyId,
        color_inherits: bool,
    ) {
        style.specified.insert_id(prop_id);
        if name == "color" && color_inherits {
            style.color_from_inherit = true;
        }
    }

    /// Shared inherit/initial defaulting: for `inherit` always inherits; for `unset`/
    /// guaranteed-invalid behavior, inherited properties inherit and others go initial.
    fn inherit_or_initial(
        style: &mut ComputedStyle,
        name: &str,
        prop_id: crate::generated_properties::PropertyId,
        parent_style: Option<&Arc<ComputedStyle>>,
        force_inherit: bool,
    ) {
        let inherited = crate::computed::is_inherited_id(prop_id) || force_inherit;
        if inherited
            && let Some(parent) = parent_style
            && let Some(value) = parent.properties.get_id(prop_id)
        {
            if name == "list-style-type" {
                style.marker_binding.clone_from(&parent.marker_binding);
            }
            if let Some(tokens) = parent.cssom_color_tokens.get_id(prop_id) {
                style.cssom_color_tokens.insert_id(prop_id, tokens.clone());
            } else {
                style.cssom_color_tokens.remove_id(prop_id);
            }
            style.properties.insert_id(prop_id, value.clone());
            return;
        }
        style.cssom_color_tokens.remove_id(prop_id);
        if let Some(value) = initial_value(name) {
            style.properties.insert_id(prop_id, value);
        }
    }
}
/// Layer segment key in the document-global ordering. Named layers merge across stylesheets
/// (Cascade 5 §6.4.2: layer names are global per origin/context); anonymous layers are
/// distinct per declaration site, so they carry the sheet index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SegmentKey {
    /// Named layer segment.
    Named(String),
    /// Anonymous layer, qualified by sheet ordinal.
    Anonymous(u32, u32),
}

/// Document-global layer tree ordering.
///
/// Spec: CSS Cascade Level 5 §6.4.3 — outer layers sort by first declaration across the
/// document; nested layers group within their parent; each layer's own rules form an implicit
/// sub-layer after its nested layers; unlayered rules form the final implicit outer layer.
#[derive(Debug, Default)]
pub(super) struct LayerOrdering {
    /// `(parent path, child segment)` → appearance index within that parent. Segments are
    /// only ever compared among siblings of the same parent, so per-parent indices suffice.
    child_index: HashMap<(Vec<SegmentKey>, SegmentKey), u32>,
    /// Next appearance index per parent path.
    next_index: HashMap<Vec<SegmentKey>, u32>,
}

impl LayerOrdering {
    fn keyify(path: &[LayerSegment], sheet: u32) -> Vec<SegmentKey> {
        path.iter()
            .map(|seg| match seg {
                LayerSegment::Named(name) => SegmentKey::Named(name.clone()),
                LayerSegment::Anonymous(id) => SegmentKey::Anonymous(sheet, *id),
            })
            .collect()
    }

    /// Registers a layer path (and implicit parents) in first-appearance order.
    pub(super) fn register(&mut self, path: &[LayerSegment], sheet: u32) {
        let keys = Self::keyify(path, sheet);
        for depth in 1..=keys.len() {
            let parent: Vec<SegmentKey> = keys[..depth - 1].to_vec();
            let seg = keys[depth - 1].clone();
            if self
                .child_index
                .contains_key(&(parent.clone(), seg.clone()))
            {
                continue;
            }
            let next = self.next_index.get(&parent).copied().unwrap_or(0);
            self.child_index.insert((parent.clone(), seg), next);
            self.next_index.insert(parent, next + 1);
        }
    }

    /// Computes the positional layer segments for a rule path: appearance indices for each
    /// explicit segment plus the trailing implicit-sub-layer marker. Unlayered rules produce
    /// `[LAYER_IMPLICIT]` (the implicit outer layer).
    pub(super) fn position(&self, path: &[LayerSegment], sheet: u32) -> Vec<u32> {
        if path.is_empty() {
            return vec![LAYER_IMPLICIT];
        }
        let keys = Self::keyify(path, sheet);
        let mut position = Vec::with_capacity(keys.len() + 1);
        for depth in 1..=keys.len() {
            let parent: Vec<SegmentKey> = keys[..depth - 1].to_vec();
            let index = self
                .child_index
                .get(&(parent.clone(), keys[depth - 1].clone()))
                .copied()
                .unwrap_or_else(|| self.next_index.get(&parent).copied().unwrap_or(0));
            position.push(index);
        }
        position.push(LAYER_IMPLICIT);
        position
    }
}

/// Per-origin cascade layer tree orderings (CSS Cascade Level 5 §6.4.2: layer names are
/// scoped per origin).
#[derive(Debug, Default)]
pub(super) struct OriginLayerOrderings {
    ua: LayerOrdering,
    user: LayerOrdering,
    author: LayerOrdering,
}

impl OriginLayerOrderings {
    pub(super) fn get(&self, origin: CascadeOrigin) -> &LayerOrdering {
        match origin {
            CascadeOrigin::UserAgent => &self.ua,
            CascadeOrigin::User => &self.user,
            CascadeOrigin::Author => &self.author,
        }
    }

    pub(super) fn get_mut(&mut self, origin: CascadeOrigin) -> &mut LayerOrdering {
        match origin {
            CascadeOrigin::UserAgent => &mut self.ua,
            CascadeOrigin::User => &mut self.user,
            CascadeOrigin::Author => &mut self.author,
        }
    }
}
pub(super) fn preexpand_declarations(declarations: &[RawDeclaration]) -> Vec<PreExpandedInput> {
    let mut out = Vec::new();
    for (declaration_index, source) in declarations.iter().enumerate() {
        let from_all = source.name.eq_ignore_ascii_case("all");
        for declaration in expand_shorthands(std::slice::from_ref(source)) {
            if !validate_declaration_value(&declaration.name, &declaration.value) {
                continue;
            }
            let has_var = crate::properties::contains_var_reference_pub(&declaration.value);
            let deferred = if has_var {
                deferred_shorthand(&declaration.name)
            } else {
                None
            };
            let has_tree_counting = tokens_contain_tree_counting(&declaration.value);
            let static_value = if !from_all
                && deferred.is_none()
                && !has_var
                && !has_tree_counting
                && !declaration.name.starts_with("--")
                && trim_keyword(&declaration.value).is_none()
            {
                let lower = declaration.name.to_ascii_lowercase();
                Some(compute_value(&lower, &declaration.value))
            } else {
                None
            };
            out.push(PreExpandedInput {
                declaration,
                declaration_index,
                css_wide_only: from_all,
                deferred_shorthand: deferred,
                has_tree_counting,
                static_value,
            });
        }
    }
    out
}
fn is_box_logical_pair_property(name: &str) -> bool {
    matches!(
        name,
        "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-inline-start"
            | "margin-inline-end"
            | "margin-block-start"
            | "margin-block-end"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline-start"
            | "padding-inline-end"
            | "padding-block-start"
            | "padding-block-end"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset-inline-start"
            | "inset-inline-end"
            | "inset-block-start"
            | "inset-block-end"
            | "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
    )
}

fn element_sibling_counts<E: Element>(element: &E) -> (i64, i64) {
    let mut before = 0_i64;
    let mut cur = element.prev_sibling_element();
    while let Some(prev) = cur {
        before = before.saturating_add(1);
        cur = prev.prev_sibling_element();
    }
    let mut after = 0_i64;
    let mut cur = element.next_sibling_element();
    while let Some(next) = cur {
        after = after.saturating_add(1);
        cur = next.next_sibling_element();
    }
    let index = before.saturating_add(1);
    let count = index.saturating_add(after);
    (index, count)
}

#[allow(clippy::cast_precision_loss)]
fn substitute_tree_counting(
    values: &[ComponentValue],
    sibling_index: i64,
    sibling_count: i64,
) -> Vec<ComponentValue> {
    let mut out = Vec::with_capacity(values.len());
    for cv in values {
        match cv {
            ComponentValue::Function { name, value }
                if name.eq_ignore_ascii_case("sibling-index")
                    && ae_css::parser::trim_whitespace_slice(value).is_empty() =>
            {
                out.push(ComponentValue::PreservedToken(Token::Number {
                    value: sibling_index as f64,
                    int_value: Some(sibling_index),
                    has_sign: false,
                }));
            }
            ComponentValue::Function { name, value }
                if name.eq_ignore_ascii_case("sibling-count")
                    && ae_css::parser::trim_whitespace_slice(value).is_empty() =>
            {
                out.push(ComponentValue::PreservedToken(Token::Number {
                    value: sibling_count as f64,
                    int_value: Some(sibling_count),
                    has_sign: false,
                }));
            }
            ComponentValue::Function { name, value } => {
                out.push(ComponentValue::Function {
                    name: name.clone(),
                    value: substitute_tree_counting(value, sibling_index, sibling_count),
                });
            }
            ComponentValue::SimpleBlock { kind, value } => {
                out.push(ComponentValue::SimpleBlock {
                    kind: *kind,
                    value: substitute_tree_counting(value, sibling_index, sibling_count),
                });
            }
            ComponentValue::PreservedToken(_) => out.push(cv.clone()),
        }
    }
    out
}

/// Spec: CSS Logical Properties and Values Level 1 §4.1–§4.4, CSS Writing Modes Level 4 §6.4 & §7.2.
/// The element's own computed flow maps every logical box longhand (`margin-*`, `padding-*`,
/// `inset-*`, and `*-size`) onto its paired physical longhand so both names share the computed
/// value of whichever declaration won the cascade.
pub(crate) fn project_logical_box_properties(
    style: &mut ComputedStyle,
    winners: &[(String, CascadeInput)],
) {
    use crate::logical::{Flow, LogicalAxis, LogicalEdge, LogicalLonghand, SizeBound};

    const ALL_LOGICAL_LONGHANDS: [LogicalLonghand; 18] = [
        LogicalLonghand::Margin(LogicalEdge::InlineStart),
        LogicalLonghand::Margin(LogicalEdge::InlineEnd),
        LogicalLonghand::Margin(LogicalEdge::BlockStart),
        LogicalLonghand::Margin(LogicalEdge::BlockEnd),
        LogicalLonghand::Padding(LogicalEdge::InlineStart),
        LogicalLonghand::Padding(LogicalEdge::InlineEnd),
        LogicalLonghand::Padding(LogicalEdge::BlockStart),
        LogicalLonghand::Padding(LogicalEdge::BlockEnd),
        LogicalLonghand::Inset(LogicalEdge::InlineStart),
        LogicalLonghand::Inset(LogicalEdge::InlineEnd),
        LogicalLonghand::Inset(LogicalEdge::BlockStart),
        LogicalLonghand::Inset(LogicalEdge::BlockEnd),
        LogicalLonghand::Size {
            axis: LogicalAxis::Inline,
            bound: SizeBound::Preferred,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Block,
            bound: SizeBound::Preferred,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Inline,
            bound: SizeBound::Minimum,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Block,
            bound: SizeBound::Minimum,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Inline,
            bound: SizeBound::Maximum,
        },
        LogicalLonghand::Size {
            axis: LogicalAxis::Block,
            bound: SizeBound::Maximum,
        },
    ];

    let flow = Flow::from_style(style);
    for longhand in ALL_LOGICAL_LONGHANDS {
        let logical = longhand.name();
        let physical = longhand.physical(flow).name();
        let logical_source = winners
            .iter()
            .find(|(name, _)| name == logical)
            .map(|(_, input)| input);
        let physical_source = winners
            .iter()
            .find(|(name, _)| name == physical)
            .map(|(_, input)| input);
        let (winner, alias) = match (logical_source, physical_source) {
            (Some(l), Some(p)) => {
                if p.compare_precedence(l).is_gt() {
                    (physical, logical)
                } else {
                    (logical, physical)
                }
            }
            (Some(_), None) => (logical, physical),
            (None, Some(_)) => (physical, logical),
            (None, None) => continue,
        };
        let Some(alias_id) = property_id(alias) else {
            continue;
        };
        if let Some(value) = property_id(winner)
            .and_then(|winner_id| style.get_id(winner_id))
            .cloned()
        {
            style.properties.insert_id(alias_id, value);
        } else {
            style.properties.remove_id(alias_id);
        }
    }
}
/// Cascade metadata shared by every longhand expanded from one declaration.
struct CascadeSlot<'a> {
    origin: CascadeOrigin,
    context_depth: isize,
    element_attached: bool,
    layer_position: &'a [u32],
    specificity: ae_css::selector::Specificity,
    proximity: Option<u32>,
    order: u64,
}

/// Expands shorthands and appends the declarations that survive grammar validation.
///
/// `all` is flagged [`CascadeInput::css_wide_only`] so a later `var()` substitution that
/// is not a CSS-wide keyword invalidates every expanded longhand (Cascade 5 §3.3).
fn append_expanded_inputs(
    inputs: &mut Vec<CascadeInput>,
    declarations: &[RawDeclaration],
    slot: &CascadeSlot<'_>,
) {
    for (declaration_index, source) in declarations.iter().enumerate() {
        let from_all = source.name.eq_ignore_ascii_case("all");
        for declaration in expand_shorthands(std::slice::from_ref(source)) {
            if !validate_declaration_value(&declaration.name, &declaration.value) {
                continue;
            }
            let deferred = if crate::properties::contains_var_reference_pub(&declaration.value) {
                deferred_shorthand(&declaration.name)
            } else {
                None
            };
            inputs.push(CascadeInput {
                declaration,
                origin: slot.origin,
                context_depth: slot.context_depth,
                element_attached: slot.element_attached,
                layer_position: slot.layer_position.to_vec(),
                specificity: slot.specificity,
                proximity: slot.proximity,
                order: slot.order,
                declaration_index,
                css_wide_only: from_all,
                deferred_shorthand: deferred,
                precomputed: None,
            });
        }
    }
}

/// Substitutes pending shorthands and writes one longhand winner per component.
///
/// An invalid substituted value becomes `unset` on every longhand the shorthand affects,
/// with the shorthand's cascade metadata, so an earlier longhand is not revived.
fn overlay_deferred_shorthands(
    winners: &mut Vec<CascadedProperty>,
    custom: &CustomProperties,
    had_invalid_var: &mut bool,
) {
    let pending: Vec<CascadeInput> = winners
        .iter()
        .filter(|winner| winner.input.deferred_shorthand.is_some())
        .map(|winner| winner.input.clone())
        .collect();
    if pending.is_empty() {
        return;
    }
    winners.retain(|winner| winner.input.deferred_shorthand.is_none());
    for input in pending {
        let Some(kind) = input.deferred_shorthand else {
            continue;
        };
        let longhands = kind.longhands();
        let expanded = substituted_shorthand(&input, custom)
            .map(|declaration| expand_shorthands(std::slice::from_ref(&declaration)))
            .filter(|declarations| shorthand_expansion_is_atomic(declarations));
        if let Some(declarations) = expanded {
            for declaration in declarations {
                let mut next = input.clone();
                next.declaration = declaration;
                next.deferred_shorthand = None;
                next.css_wide_only = false;
                next.precomputed = None;
                upsert_cascaded(winners, next);
            }
            continue;
        }
        *had_invalid_var = true;
        for name in longhands {
            upsert_cascaded(winners, deferred_unset(&input, name));
        }
    }
}

fn substituted_shorthand(
    input: &CascadeInput,
    custom: &CustomProperties,
) -> Option<RawDeclaration> {
    let value = if trim_keyword(&input.declaration.value).is_some() {
        input.declaration.value.clone()
    } else {
        substitute_var(&input.declaration.value, custom).ok()?
    };
    Some(RawDeclaration {
        name: input.declaration.name.clone(),
        value,
        important: input.declaration.important,
    })
}

fn shorthand_expansion_is_atomic(declarations: &[RawDeclaration]) -> bool {
    !declarations.is_empty()
        && declarations.iter().all(|declaration| {
            deferred_shorthand(&declaration.name).is_none()
                && validate_declaration_value(&declaration.name, &declaration.value)
        })
}

fn deferred_unset(input: &CascadeInput, name: &str) -> CascadeInput {
    let mut next = input.clone();
    next.declaration = RawDeclaration {
        name: name.to_owned(),
        value: vec![ComponentValue::PreservedToken(Token::Ident(
            "unset".to_owned(),
        ))],
        important: input.declaration.important,
    };
    next.deferred_shorthand = None;
    next.css_wide_only = false;
    next.precomputed = None;
    next
}

fn upsert_cascaded(winners: &mut Vec<CascadedProperty>, input: CascadeInput) {
    let name = cascade_property_key(&input.declaration.name);
    if let Some(existing) = winners
        .iter_mut()
        .find(|winner| cascade_property_key(&winner.input.declaration.name) == name)
    {
        if input.compare_precedence(&existing.input) != std::cmp::Ordering::Less {
            existing.input = input;
        }
        return;
    }
    winners.push(CascadedProperty { input });
}
/// Whether `input` survives rolling back a `revert` declaration in `winner_origin`.
///
/// Spec: CSS Cascade Level 5 §7.3.4 —
/// - `Author` `revert` rolls back to `User` (and `UserAgent`), excluding all `Author` rules.
/// - `User` `revert` rolls back to `UserAgent` only, excluding BOTH `User` AND `Author`
///   (including `Author !important`).
/// - `UserAgent` `revert` excludes all origins (behaves as `unset`).
fn keep_for_revert(input: &CascadeInput, winner_origin: CascadeOrigin) -> bool {
    match winner_origin {
        CascadeOrigin::Author => {
            matches!(input.origin, CascadeOrigin::User | CascadeOrigin::UserAgent)
        }
        CascadeOrigin::User => matches!(input.origin, CascadeOrigin::UserAgent),
        CascadeOrigin::UserAgent => false,
    }
}

/// Whether `input` survives rolling back a `revert-layer` declaration at `winner`.
///
/// Spec: CSS Cascade Level 5 §7.3.5 — the value is recomputed "as if no rules were specified
/// in the current cascade layer — or between its normal and important levels". An inline
/// `revert-layer` therefore drops only inline styles in that origin, and a normal rollback
/// drops that same layer. An important rollback drops the whole layer (its normal
/// declarations included) plus the open interval between its normal and important slots, so
/// neither a later normal nor a later important declaration beats the earlier layer that the
/// important rollback was supposed to reach.
fn keep_for_revert_layer(input: &CascadeInput, winner: &CascadeInput) -> bool {
    if input.origin != winner.origin || input.context_depth != winner.context_depth {
        return true;
    }
    if winner.element_attached {
        return !input.element_attached;
    }
    if !winner.declaration.important {
        return input.element_attached || input.layer_position != winner.layer_position;
    }
    if !input.element_attached && input.layer_position == winner.layer_position {
        return false;
    }
    let mut important_slot = winner.clone();
    important_slot.element_attached = false;
    important_slot.declaration.important = true;
    let mut normal_slot = winner.clone();
    normal_slot.element_attached = false;
    normal_slot.declaration.important = false;
    let below = input.compare_layer_slot(&important_slot) == std::cmp::Ordering::Less;
    let above = input.compare_layer_slot(&normal_slot) == std::cmp::Ordering::Greater;
    !(below && above)
}

enum CustomPropertyOutcome {
    Value(Vec<ComponentValue>),
    GuaranteedInvalid,
}

/// Applies `unset` semantics to a custom property: inherits from parent if unregistered or
/// registered with `inherits: true`, otherwise falls back to registered `initial-value`, or
/// guaranteed-invalid if none.
fn resolve_custom_unset(
    name: &str,
    inherited_custom: &CustomProperties,
    registry: &HashMap<String, RegisteredProperty>,
) -> CustomPropertyOutcome {
    if registered_inherits_of(registry, name)
        && let Some(inherited) = inherited_custom.get(name)
    {
        return CustomPropertyOutcome::Value(inherited.clone());
    }
    if let Some(initial) = registered_initial_of(registry, name) {
        CustomPropertyOutcome::Value(initial)
    } else {
        CustomPropertyOutcome::GuaranteedInvalid
    }
}

/// Resolves one cascaded custom property, interpreting CSS-wide keywords and looping through
/// arbitrary chains of `revert` and `revert-layer`.
///
/// Spec: CSS Cascade Level 5 §7.3.4–§7.3.5 & CSS Custom Properties Level 1 §2–§3 — when a
/// rollback finds no declaration in any lower origin/layer, it behaves as `unset` (inheriting
/// from parent when `inherits: true`/unregistered, NEVER erasing the parent's inherited value).
fn resolve_custom_property_with_rollback(
    winner: &CascadeInput,
    all_inputs: &[CascadeInput],
    name: &str,
    inherited_custom: &CustomProperties,
    registry: &HashMap<String, RegisteredProperty>,
) -> CustomPropertyOutcome {
    let mut current = winner.clone();
    let mut remaining: Option<Vec<CascadeInput>> = None;

    loop {
        match trim_keyword(&current.declaration.value).as_deref() {
            Some("inherit") => {
                if let Some(inherited) = inherited_custom.get(name) {
                    return CustomPropertyOutcome::Value(inherited.clone());
                }
                return if let Some(initial) = registered_initial_of(registry, name) {
                    CustomPropertyOutcome::Value(initial)
                } else {
                    CustomPropertyOutcome::GuaranteedInvalid
                };
            }
            Some("initial") => {
                return if let Some(initial) = registered_initial_of(registry, name) {
                    CustomPropertyOutcome::Value(initial)
                } else {
                    CustomPropertyOutcome::GuaranteedInvalid
                };
            }
            Some("unset") => {
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            Some("revert") => {
                let pool = remaining.get_or_insert_with(|| {
                    all_inputs
                        .iter()
                        .filter(|input| input.declaration.name == name)
                        .cloned()
                        .collect()
                });
                let excluded_origin = current.origin;
                pool.retain(|input| keep_for_revert(input, excluded_origin));
                let winners = cascade_declarations(pool);
                if let Some(next) = winners.into_iter().next() {
                    current = next.input;
                    continue;
                }
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            Some("revert-layer") => {
                let pool = remaining.get_or_insert_with(|| {
                    all_inputs
                        .iter()
                        .filter(|input| input.declaration.name == name)
                        .cloned()
                        .collect()
                });
                let excluded = current.clone();
                pool.retain(|input| keep_for_revert_layer(input, &excluded));
                let winners = cascade_declarations(pool);
                if let Some(next) = winners.into_iter().next() {
                    current = next.input;
                    continue;
                }
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            Some("revert-rule") => {
                let pool = remaining.get_or_insert_with(|| {
                    all_inputs
                        .iter()
                        .filter(|input| input.declaration.name == name)
                        .cloned()
                        .collect()
                });
                let excluded = current.clone();
                pool.retain(|input| crate::cascade::keep_for_revert_rule(input, &excluded));
                let winners = cascade_declarations(pool);
                if let Some(next) = winners.into_iter().next() {
                    current = next.input;
                    continue;
                }
                return resolve_custom_unset(name, inherited_custom, registry);
            }
            _ => return CustomPropertyOutcome::Value(current.declaration.value),
        }
    }
}

/// Computes the substituted custom-property map for one element.
///
/// Spec: CSS Custom Properties Level 1 §3.1 and CSS Properties and Values API Level 1 §2.4 —
/// the computed value of a custom property is its specified token stream with `var()`
/// references substituted; cyclic dependencies render every participating property invalid at
/// computed-value time. Registered `@property` values are validated against their registered
/// syntax after substitution; invalid values fall back to `unset` (inherited if `inherits:
/// true` and parent has a valid value, else `initial-value`).
struct OverlayLookup<'a> {
    base: &'a CustomProperties,
    changes: &'a HashMap<String, Option<Vec<ComponentValue>>>,
}

impl CustomPropertyLookup for OverlayLookup<'_> {
    fn get_custom_property(&self, name: &str) -> Option<&Vec<ComponentValue>> {
        if let Some(entry) = self.changes.get(name) {
            entry.as_ref()
        } else {
            self.base.get(name)
        }
    }
}

fn registered_fallback<'a>(
    name: &str,
    inherited: &'a CustomProperties,
    reg: Option<&'a RegisteredProperty>,
) -> Option<&'a Vec<ComponentValue>> {
    let r = reg?;
    if r.inherits {
        inherited.get(name).or(r.initial_value.as_ref())
    } else {
        r.initial_value.as_ref()
    }
}

/// Computes the substituted custom-property map for one element without cloning
/// unchanged inherited entries.
fn compute_custom_properties_registered(
    inherited: &CustomProperties,
    own: &HashMap<String, Vec<ComponentValue>>,
    invalidated: &[String],
    registry: &HashMap<String, RegisteredProperty>,
) -> CustomProperties {
    let mut base_changes: HashMap<String, Option<Vec<ComponentValue>>> = HashMap::new();
    for (name, reg) in registry {
        if !reg.inherits {
            if let Some(initial) = &reg.initial_value {
                if inherited.get(name) != Some(initial) {
                    base_changes.insert(name.clone(), Some(initial.clone()));
                }
            } else if inherited.contains_key(name) {
                base_changes.insert(name.clone(), None);
            }
        } else if !inherited.contains_key(name)
            && let Some(initial) = &reg.initial_value
        {
            base_changes.insert(name.clone(), Some(initial.clone()));
        }
    }
    compute_custom_properties_overlay(inherited, base_changes, own, invalidated, Some(registry))
}

#[must_use]
pub fn compute_custom_properties<S2: std::hash::BuildHasher>(
    inherited: &CustomProperties,
    own: &HashMap<String, Vec<ComponentValue>, S2>,
) -> CustomProperties {
    let own_owned: HashMap<String, Vec<ComponentValue>> = own
        .iter()
        .map(|(name, tokens)| (name.clone(), tokens.clone()))
        .collect();
    compute_custom_properties_overlay(inherited, HashMap::new(), &own_owned, &[], None)
}

fn compute_custom_properties_overlay(
    inherited: &CustomProperties,
    mut result_changes: HashMap<String, Option<Vec<ComponentValue>>>,
    own: &HashMap<String, Vec<ComponentValue>>,
    invalidated: &[String],
    registry: Option<&HashMap<String, RegisteredProperty>>,
) -> CustomProperties {
    // Properties whose cascaded value was a CSS-wide keyword resolving to guaranteed-invalid
    // shadow the inherited value while contributing nothing themselves — exactly the
    // invalid-at-computed-value-time shadowing behavior of CSS Custom Properties 1 §3.1.
    for name in invalidated {
        result_changes.insert(name.clone(), None);
    }
    if own.is_empty() {
        return CustomProperties::from_overlay(inherited, result_changes);
    }
    // Cycles are removed before any substitution. A fallback inside the cycle must not
    // become the computed value on a later pass (CSS Custom Properties 1 §2.3).
    let cyclic = cyclic_custom_properties(own);
    for name in &cyclic {
        result_changes.insert(name.clone(), None);
    }
    let mut lookup_changes = result_changes.clone();
    for (name, tokens) in own {
        if !cyclic.contains(name) {
            lookup_changes.insert(name.clone(), Some(tokens.clone()));
        }
    }
    // Substitute non-cyclic own properties, then validate registered `@property` syntax.
    // A registered property that fails falls back to `unset` (inherited when
    // `inherits: true`, otherwise `initial-value`). Cyclic names stay absent for the whole
    // substitution.
    let max_passes = own.len().saturating_add(1);
    for _ in 0..max_passes {
        let mut changed = false;
        for (name, tokens) in own {
            if cyclic.contains(name) {
                continue;
            }
            let reg = registry.and_then(|r| r.get(name));
            let valid_value = {
                let lookup = OverlayLookup {
                    base: inherited,
                    changes: &lookup_changes,
                };
                substitute_var(tokens, &lookup).ok().filter(|substituted| {
                    reg.is_none_or(|r| validate_registered_syntax(&r.syntax, substituted))
                })
            };
            match valid_value {
                Some(substituted) => {
                    let canonical = match reg {
                        Some(r) => canonicalize_registered_tokens(&r.syntax, &substituted),
                        None => substituted,
                    };
                    let cur_lookup = OverlayLookup {
                        base: inherited,
                        changes: &lookup_changes,
                    };
                    if cur_lookup.get_custom_property(name) != Some(&canonical) {
                        lookup_changes.insert(name.clone(), Some(canonical.clone()));
                        changed = true;
                    }
                    result_changes.insert(name.clone(), Some(canonical));
                }
                None => {
                    if let Some(fallback) = registered_fallback(name, inherited, reg) {
                        let cur_lookup = OverlayLookup {
                            base: inherited,
                            changes: &lookup_changes,
                        };
                        let cur = cur_lookup.get_custom_property(name);
                        if cur != Some(fallback) {
                            lookup_changes.insert(name.clone(), Some(fallback.clone()));
                            changed = true;
                        }
                        result_changes.insert(name.clone(), Some(fallback.clone()));
                    } else {
                        let cur_lookup = OverlayLookup {
                            base: inherited,
                            changes: &lookup_changes,
                        };
                        let was_present = cur_lookup.get_custom_property(name).is_some();
                        if was_present {
                            lookup_changes.insert(name.clone(), None);
                            changed = true;
                        }
                        result_changes.insert(name.clone(), None);
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    CustomProperties::from_overlay(inherited, result_changes)
}
