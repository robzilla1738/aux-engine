use super::CascadeBoundary;
use super::ScopeGroupInfo;
use super::SheetIndex;
use crate::element::Element;
use crate::matcher::MatchingContext;
use crate::matcher::matches_complex;
use crate::matcher::matches_part;
use crate::matcher::matches_selector_list;
use crate::matcher::matches_slotted;
use ae_css::PseudoClass;
use ae_css::PseudoElement;
use ae_css::SimpleSelector;
use ae_css::stylesheet::CompiledStyleRule;
use ae_css::stylesheet::ScopeSpec;
pub(super) const RULE_MASK_ELEMENT: u8 = 1 << 0;
pub(super) const RULE_MASK_BEFORE: u8 = 1 << 1;
pub(super) const RULE_MASK_AFTER: u8 = 1 << 2;
pub(super) const RULE_MASK_FIRST_LINE: u8 = 1 << 3;
pub(super) const RULE_MASK_FIRST_LETTER: u8 = 1 << 4;
pub(super) const RULE_MASK_OTHER_PSEUDO: u8 = 1 << 5;
pub(super) const RULE_MASK_ALL: u8 = RULE_MASK_ELEMENT
    | RULE_MASK_BEFORE
    | RULE_MASK_AFTER
    | RULE_MASK_FIRST_LINE
    | RULE_MASK_FIRST_LETTER
    | RULE_MASK_OTHER_PSEUDO;
/// Per-element cached evaluation of one unique `@scope` chain in a stylesheet.
pub(super) enum ScopeCacheEntry<E> {
    /// Closest valid scoping-root proximity (or `None` when out of scope).
    Closest(Option<u32>),
    /// All valid innermost `(root, proximity)` pairs in ascending proximity order.
    AllRoots(Vec<(E, u32)>),
}

/// Specificity of the best selector, and proximity when the rule is scoped,
/// reusing per-element `@scope` evaluations across rules in the same scope block.
///
/// Spec: CSS Cascade Level 6 §3.5 — among matching `(selector, root)` pairs, higher
/// specificity wins and then the closer scoping root. An unscoped rule has no proximity.
pub(super) fn rule_match_cached<E: Element>(
    rule: &CompiledStyleRule,
    sheet_entry: &SheetIndex,
    rule_idx: usize,
    element: &E,
    ctx: &MatchingContext<'_, E>,
    boundary: &CascadeBoundary<'_, E>,
    scope_cache: &mut Option<Vec<Option<ScopeCacheEntry<E>>>>,
) -> Option<(ae_css::selector::Specificity, Option<u32>)> {
    let masks = sheet_entry.rule_ancestor_masks.get(rule_idx)?;
    let Some(group_id) = sheet_entry
        .rule_scope_group
        .get(rule_idx)
        .copied()
        .flatten()
    else {
        return matching_specificity(rule, masks, element, ctx, boundary)
            .map(|specificity| (specificity, None));
    };
    let group_idx = group_id as usize;
    let group_info = sheet_entry.scope_groups.get(group_idx)?;
    let uses_scope = sheet_entry
        .rule_uses_scope
        .get(rule_idx)
        .copied()
        .unwrap_or(true);

    if !uses_scope {
        // When `rule.selectors` does not reference `:scope`, matching is independent
        // of the chosen scoping root: test the selector first to avoid walking
        // ancestors for non-matching rules, then take the closest covering root.
        let specificity = matching_specificity(rule, masks, element, ctx, boundary)?;
        let entries = scope_cache
            .get_or_insert_with(|| (0..sheet_entry.scope_groups.len()).map(|_| None).collect());
        let proximity = match entries.get(group_idx).and_then(Option::as_ref) {
            Some(ScopeCacheEntry::Closest(prox)) => *prox,
            Some(ScopeCacheEntry::AllRoots(roots)) => roots.first().map(|(_, prox)| *prox),
            None => {
                let prox = closest_scope_proximity(&rule.scopes, group_info, element, ctx);
                if let Some(slot) = entries.get_mut(group_idx) {
                    *slot = Some(ScopeCacheEntry::Closest(prox));
                }
                prox
            }
        }?;
        return Some((specificity, Some(proximity)));
    }

    let entries = scope_cache
        .get_or_insert_with(|| (0..sheet_entry.scope_groups.len()).map(|_| None).collect());
    let need_collect = match entries.get(group_idx).and_then(Option::as_ref) {
        Some(ScopeCacheEntry::AllRoots(_)) => false,
        Some(ScopeCacheEntry::Closest(None)) => return None,
        Some(ScopeCacheEntry::Closest(Some(_))) | None => true,
    };
    if need_collect {
        let roots = collect_scope_roots(&rule.scopes, group_info, element, ctx);
        if let Some(slot) = entries.get_mut(group_idx) {
            *slot = Some(ScopeCacheEntry::AllRoots(roots));
        }
    }
    let Some(Some(ScopeCacheEntry::AllRoots(roots))) = entries.get(group_idx) else {
        return None;
    };
    let mut best: Option<(ae_css::selector::Specificity, u32)> = None;
    for (root, proximity) in roots {
        let scoped = MatchingContext {
            scope: Some(root),
            ..ctx.clone()
        };
        if let Some(specificity) = matching_specificity(rule, masks, element, &scoped, boundary) {
            let wins = best.is_none_or(|(best_spec, best_prox)| {
                specificity > best_spec || (specificity == best_spec && *proximity < best_prox)
            });
            if wins {
                best = Some((specificity, *proximity));
            }
        }
    }
    best.map(|(specificity, proximity)| (specificity, Some(proximity)))
}

/// Whether the subject compound of `selector` uses both `:host` and `::part()`.
///
/// Inside the shadow tree itself, `:host::part()` is the one form that may style
/// a part through its own host: bare `::part()` in that same tree is instead a
/// query for parts of descendant shadow hosts (CSS Shadow 1 §5.4).
fn part_selector_names_host(selector: &ae_css::ComplexSelector) -> bool {
    let Some(subject) = selector.compounds.last() else {
        return false;
    };
    let has_part = subject.simples.iter().any(|simple| {
        matches!(
            simple,
            SimpleSelector::PseudoElement(PseudoElement::Part(_))
        )
    });
    let has_host = subject.simples.iter().any(simple_contains_host_pseudo);
    has_part && has_host
}

/// Whether `simple` is or contains a host pseudo-class. CSS Nesting substitutes
/// `&` as `:is(<parent>)`, so the author-written nested form `:host { &::part() }`
/// reaches the matcher as `:is(:host)::part()` rather than literal `:host::part()`.
fn simple_contains_host_pseudo(simple: &SimpleSelector) -> bool {
    let SimpleSelector::PseudoClass(pseudo) = simple else {
        return false;
    };
    match pseudo {
        PseudoClass::Host | PseudoClass::HostSelector(_) | PseudoClass::HostContext(_) => true,
        PseudoClass::Is(list) | PseudoClass::Not(list) | PseudoClass::Where(list) => {
            list.selectors.iter().any(|selector| {
                selector
                    .compounds
                    .iter()
                    .any(|compound| compound.simples.iter().any(simple_contains_host_pseudo))
            })
        }
        _ => false,
    }
}

fn matching_specificity<E: Element>(
    rule: &CompiledStyleRule,
    ancestor_masks: &[u128],
    element: &E,
    ctx: &MatchingContext<'_, E>,
    boundary: &CascadeBoundary<'_, E>,
) -> Option<ae_css::selector::Specificity> {
    let mut best = None;
    for (selector, mask) in rule.selectors.selectors.iter().zip(ancestor_masks) {
        if ctx
            .bloom
            .is_some_and(|bloom| !bloom.may_contain_mask(*mask))
        {
            continue;
        }
        let matches = match boundary {
            CascadeBoundary::Own => matches_complex(selector, element, ctx),
            CascadeBoundary::Slotted(assigned) => matches_slotted(selector, element, assigned, ctx),
            CascadeBoundary::Part {
                element: part,
                names,
                requires_host_selector,
            } => {
                (!requires_host_selector || part_selector_names_host(selector))
                    && matches_part(selector, element, part, names, ctx)
            }
        };
        if matches {
            let specificity = selector.specificity();
            best = Some(best.map_or(specificity, |current| {
                if specificity >= current {
                    specificity
                } else {
                    current
                }
            }));
        }
    }
    best
}

/// Whether `ctx.bloom` allows any strict ancestor of `subject` to match the
/// innermost `@scope` root prelude.
fn ancestors_may_match_innermost<E: Element>(
    group_info: &ScopeGroupInfo,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    if subject.in_quirks_mode() {
        return true;
    }
    let (Some(bloom), Some(masks)) = (ctx.bloom, &group_info.innermost_bloom_masks) else {
        return true;
    };
    masks.iter().any(|&mask| bloom.may_contain_mask(mask))
}

/// Closest valid scoping-root proximity for `subject`, or `None` when out of scope.
///
/// Spec: CSS Cascade Level 6 §3.5.1.
fn closest_scope_proximity<E: Element>(
    scopes: &[ScopeSpec],
    group_info: &ScopeGroupInfo,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> Option<u32> {
    if let [spec] = scopes {
        let root_ctx = MatchingContext {
            scope: None,
            ..ctx.clone()
        };
        let mut candidate = Some(subject.clone());
        let mut hops = 0_u32;
        while let Some(current) = candidate {
            if scope_root_matches(spec, &current, &root_ctx)
                && !scope_limit_blocks(spec, &current, subject, ctx)
            {
                return Some(hops);
            }
            if hops == 0 && !ancestors_may_match_innermost(group_info, subject, ctx) {
                return None;
            }
            if ctx.host == Some(&current) {
                break;
            }
            candidate = current.parent_element();
            hops = hops.saturating_add(1);
        }
        return None;
    }
    collect_scope_roots(scopes, group_info, subject, ctx)
        .first()
        .map(|(_, prox)| *prox)
}

/// All valid innermost `(root, proximity)` pairs covering `subject`, ordered by
/// ascending proximity (closest first) with duplicate roots collapsed.
///
/// Spec: CSS Cascade Level 6 §3.5.1.
fn collect_scope_roots<E: Element>(
    scopes: &[ScopeSpec],
    group_info: &ScopeGroupInfo,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> Vec<(E, u32)> {
    if let [spec] = scopes {
        let root_ctx = MatchingContext {
            scope: None,
            ..ctx.clone()
        };
        let mut out = Vec::new();
        let mut candidate = Some(subject.clone());
        let mut hops = 0_u32;
        while let Some(current) = candidate {
            if scope_root_matches(spec, &current, &root_ctx)
                && !scope_limit_blocks(spec, &current, subject, ctx)
            {
                out.push((current.clone(), hops));
            }
            if hops == 0 && !ancestors_may_match_innermost(group_info, subject, ctx) {
                break;
            }
            if ctx.host == Some(&current) {
                break;
            }
            candidate = current.parent_element();
            hops = hops.saturating_add(1);
        }
        return out;
    }
    let Some((innermost, outer_scopes)) = scopes.split_last() else {
        return Vec::new();
    };
    let mut out: Vec<(E, u32)> = Vec::new();
    let mut candidate = Some(subject.clone());
    let mut hops = 0_u32;
    let neutral_ctx = MatchingContext {
        scope: None,
        ..ctx.clone()
    };
    while let Some(current) = candidate {
        let innermost_prefilter_ok = group_info.innermost_uses_scope
            || scope_root_matches(innermost, &current, &neutral_ctx);
        if innermost_prefilter_ok && !scope_limit_blocks(innermost, &current, subject, ctx) {
            for outer_roots in scope_root_chains(outer_scopes, &current, subject, ctx) {
                if group_info.innermost_uses_scope {
                    let prelude_ctx = MatchingContext {
                        scope: outer_roots.last(),
                        ..ctx.clone()
                    };
                    if !scope_root_matches(innermost, &current, &prelude_ctx) {
                        continue;
                    }
                }
                if chain_limits_clear(outer_scopes, &outer_roots, subject, ctx) {
                    out.push((current.clone(), hops));
                    break;
                }
            }
        }
        if hops == 0 && !ancestors_may_match_innermost(group_info, subject, ctx) {
            break;
        }
        if ctx.host == Some(&current) {
            break;
        }
        candidate = current.parent_element();
        hops = hops.saturating_add(1);
    }
    out
}

/// Outermost-first root chains that cover `subject` for nested `@scope` blocks.
///
/// The inner prelude is tested with `:scope` bound to the immediate outer root. A closer
/// outer root that fails the prelude or the element's limits is skipped for the next hit.
fn scope_root_chains<E: Element>(
    scopes: &[ScopeSpec],
    anchor: &E,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> Vec<Vec<E>> {
    let Some((innermost, outer_scopes)) = scopes.split_last() else {
        return vec![Vec::new()];
    };
    let mut found = Vec::new();
    let mut candidate = Some(anchor.clone());
    while let Some(current) = candidate {
        if !scope_limit_blocks(innermost, &current, subject, ctx) {
            for outer_roots in scope_root_chains(outer_scopes, &current, subject, ctx) {
                let prelude_ctx = MatchingContext {
                    scope: outer_roots.last(),
                    ..ctx.clone()
                };
                if !scope_root_matches(innermost, &current, &prelude_ctx) {
                    continue;
                }
                if chain_limits_clear(outer_scopes, &outer_roots, subject, ctx) {
                    let mut roots = outer_roots;
                    roots.push(current.clone());
                    found.push(roots);
                }
            }
        }
        if ctx.host == Some(&current) {
            break;
        }
        candidate = current.parent_element();
    }
    found
}

fn scope_root_matches<E: Element>(
    spec: &ScopeSpec,
    candidate: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    match &spec.root {
        Some(root) => matches_selector_list(root, candidate, ctx),
        // An omitted start uses the root of this selector tree.
        None => ctx.host == Some(candidate) || candidate.parent_element().is_none(),
    }
}

/// Returns `true` when `spec.limit` matches `subject` or any strict descendant
/// of `root` on the path from `subject` up to (excluding) `root`.
///
/// Spec: CSS Cascade Level 6 §3.5.1 — the limit element is out of scope. `:scope` in the
/// limit is the root of that scope. The scoping root itself stays in scope.
fn scope_limit_blocks<E: Element>(
    spec: &ScopeSpec,
    root: &E,
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    let Some(limit) = &spec.limit else {
        return false;
    };
    let limit_ctx = MatchingContext {
        scope: Some(root),
        bloom: None,
        ..ctx.clone()
    };
    let mut current = subject.clone();
    loop {
        if &current == root {
            return false;
        }
        if matches_selector_list(limit, &current, &limit_ctx) {
            return true;
        }
        let Some(parent) = current.parent_element() else {
            return true;
        };
        current = parent;
    }
}

/// Whether every `(spec, root)` pair in `scopes`/`roots` has no limit match
/// strictly between `root` and `subject`.
fn chain_limits_clear<E: Element>(
    scopes: &[ScopeSpec],
    roots: &[E],
    subject: &E,
    ctx: &MatchingContext<'_, E>,
) -> bool {
    roots.len() == scopes.len()
        && scopes
            .iter()
            .zip(roots)
            .all(|(spec, root)| !scope_limit_blocks(spec, root, subject, ctx))
}
