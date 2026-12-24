//! Which ancestor boxes' text decorations reach a text run.
//!
//! `text-decoration-*` does not inherit. A decorating box instead propagates its
//! decorations to the in-flow text below it, keeping its own color, style,
//! thickness, font metrics, and baseline. The fragment tree has no fragment for
//! most inline boxes, so the caller, which owns the box parentage, records the
//! chain for each text fragment through [`TextDecorators::reach`].
//!
//! A block's decorations reach text through an anonymous inline box in each
//! formatting context below it, so their lines are placed with the font of the
//! block holding the text. An inline box places its lines with its own font.
//!
//! Spec: CSS Text Decoration 4 §2 and §2.1.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::color::Rgba;
use ae_style::ComputedStyle;
use ae_style::computed::{BoxPseudo, PropertyValue};

/// One decorating box, linked to the next one further out. An arena index
/// rather than an owned pointer keeps deep documents off the call stack.
#[derive(Debug, Clone)]
struct Link {
    style: Arc<ComputedStyle>,
    outer: Option<usize>,
    /// Distance of the box from the top of its chain.
    depth: usize,
    /// Depth of the nearest box at or above it that specifies a color.
    color_depth: Option<usize>,
    /// The box's language puts an `auto` vertical underline on the right.
    underline_right: bool,
}

/// What one element passes down to the text below it.
#[derive(Debug, Clone, Copy, Default)]
struct Reaching {
    /// Innermost decorating link at or above the element.
    link: Option<usize>,
    /// Index of the style of the nearest block container at or above it.
    block: Option<usize>,
    depth: usize,
    color_depth: Option<usize>,
    /// The element's language puts an `auto` vertical underline on the right.
    underline_right: bool,
}

/// Everything that decides the lines a run takes from its ancestors. Runs with
/// equal keys share one list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct LineKey {
    link: usize,
    block: Option<usize>,
    /// Depth of the block whose `::first-line` the run is on, and the bits of
    /// that line's color.
    first_line: Option<(usize, [u32; 4])>,
}

/// One decorating box as it applies to a text run.
#[derive(Debug, Clone)]
pub(super) struct Decorating {
    /// The box's style, which gives the line, its color, stroke, and offset.
    pub(super) style: Arc<ComputedStyle>,
    /// The style whose font places the line.
    pub(super) metrics: Arc<ComputedStyle>,
    /// Names the pair of styles, which every chain through the box shares.
    /// `None` when `::first-line` recolored the box for this chain.
    pub(super) id: Option<BoxId>,
    /// The box's language puts an `auto` vertical underline on the right.
    pub(super) underline_right: bool,
}

/// A decorating box, and the block style whose font places its lines if that is
/// not its own.
pub(super) type BoxId = (usize, Option<usize>);

/// The text run whose decorating boxes are being recorded.
#[derive(Debug, Clone, Copy)]
pub struct DecoratedRun<'a> {
    /// Pre-order slot of the text fragment.
    pub fragment: NodeSlot,
    /// Element whose style the run was keyed with.
    pub element: NodeSlot,
    /// Pseudo-element of `element` that generated the run, if any.
    pub pseudo: Option<BoxPseudo>,
    /// The run's own computed style.
    pub style: &'a ComputedStyle,
}

/// Decorating ancestors of every text fragment of one fragment tree.
#[derive(Debug, Clone, Default)]
pub struct TextDecorators {
    links: Vec<Link>,
    /// Styles of the block containers above decorated runs.
    blocks: Vec<Arc<ComputedStyle>>,
    /// What each element already visited passes down.
    elements: HashMap<NodeSlot, Reaching>,
    runs: HashMap<NodeSlot, (usize, Option<usize>)>,
    first_line: HashMap<NodeSlot, (NodeSlot, Rgba)>,
    /// Runs whose language puts an `auto` vertical underline on the right.
    underline_right: HashSet<NodeSlot>,
}

impl TextDecorators {
    /// Records the boxes above `run` whose decorations reach it. The run's own
    /// decorations come from its style and are not recorded here.
    ///
    /// `parent` is the flat-tree parent of an element, `style` its computed
    /// style, and `language` the language it declares itself, if any.
    ///
    /// Spec: CSS Text Decoration 4 §2.1: decorations reach all in-flow
    /// descendants, and not floats, out-of-flow boxes, or the contents of
    /// atomic inlines.
    pub fn reach(
        &mut self,
        run: DecoratedRun<'_>,
        parent: impl Fn(NodeSlot) -> Option<NodeSlot>,
        style: impl Fn(NodeSlot) -> Option<Arc<ComputedStyle>>,
        language: impl Fn(NodeSlot) -> Option<String>,
    ) {
        // Spec: CSS Text Decoration 4 §2.7: `auto` may take the side the text's
        // language calls for, which the run's own lines need too.
        if self
            .reaching(run.element, &parent, &style, &language)
            .underline_right
        {
            self.underline_right.insert(run.fragment);
        }
        // An inside marker is inline content of its list item; an outside
        // one hangs out of the flow (CSS Lists 3 §3.3).
        if run.pseudo == Some(BoxPseudo::Marker)
            && !style(run.element)
                .is_some_and(|item| has_keyword(&item, "list-style-position", "inside"))
        {
            return;
        }
        let above = parent(run.element);
        // A generated box is a child of its element; a text run is not a box.
        let start = if run.pseudo.is_some() {
            Some(run.element)
        } else {
            above
        };
        let container = start.and_then(&style);
        if stops_propagation(run.style, container.as_deref()) {
            return;
        }
        if let Some(node) = start {
            let reaching = self.reaching(node, &parent, &style, &language);
            let Some(link) = reaching.link else {
                return;
            };
            // Text directly in a block is in that block's formatting context.
            let block = if run.pseudo.is_none() && is_block(run.style) {
                self.reaching(run.element, &parent, &style, &language).block
            } else {
                reaching.block
            };
            self.runs.insert(run.fragment, (link, block));
        }
    }

    /// Records that `fragment` is on the first formatted line of `originating`,
    /// where `originating` and the decorating boxes below it that specify no
    /// color of their own take the `::first-line` color.
    ///
    /// Spec: CSS Pseudo-Elements 4 §2.1: the first line's fragment of each
    /// inline box inherits from `::first-line`.
    pub fn set_first_line_color(&mut self, fragment: NodeSlot, originating: NodeSlot, color: Rgba) {
        self.first_line.insert(fragment, (originating, color));
    }

    /// Whether the language of `fragment` puts an `auto` vertical underline on
    /// the right.
    pub(super) fn underline_right(&self, fragment: NodeSlot) -> bool {
        self.underline_right.contains(&fragment)
    }

    /// The key of the lines `fragment` takes from its ancestors, if any.
    pub(super) fn key(&self, fragment: NodeSlot) -> Option<LineKey> {
        let &(link, block) = self.runs.get(&fragment)?;
        let first_line = self.first_line.get(&fragment).and_then(|(node, color)| {
            let depth = self.elements.get(node)?.depth;
            Some((
                depth,
                [color.r, color.g, color.b, color.a].map(f32::to_bits),
            ))
        });
        Some(LineKey {
            link,
            block,
            first_line,
        })
    }

    /// The boxes of `key`, outermost first, which is the order their lines
    /// paint in.
    ///
    /// Spec: CSS Text Decoration 4 §5.1.
    pub(super) fn boxes(&self, key: LineKey) -> Vec<Decorating> {
        let block = key.block.and_then(|index| self.blocks.get(index));
        let mut boxes = Vec::new();
        let mut next = Some(key.link);
        while let Some((index, link)) = next.and_then(|index| Some((index, self.links.get(index)?)))
        {
            let mut recolored = false;
            let style = match key.first_line {
                Some((origin, bits))
                    if link.depth >= origin
                        && link.color_depth.is_none_or(|depth| depth <= origin) =>
                {
                    recolored = true;
                    let [r, g, b, a] = bits.map(f32::from_bits);
                    let mut style = (*link.style).clone();
                    style
                        .properties
                        .insert("color", PropertyValue::Color(Rgba { r, g, b, a }));
                    Arc::new(style)
                }
                _ => Arc::clone(&link.style),
            };
            let placed_by = block.filter(|_| is_block(&link.style));
            let id = (!recolored).then(|| (index, placed_by.and(key.block)));
            let metrics = placed_by.map_or_else(|| Arc::clone(&style), Arc::clone);
            boxes.push(Decorating {
                style,
                metrics,
                id,
                underline_right: link.underline_right,
            });
            next = link.outer;
        }
        boxes.reverse();
        boxes
    }

    /// What `node` passes down. Iterative and memoized, so the whole tree is
    /// walked once.
    fn reaching(
        &mut self,
        node: NodeSlot,
        parent: &impl Fn(NodeSlot) -> Option<NodeSlot>,
        style: &impl Fn(NodeSlot) -> Option<Arc<ComputedStyle>>,
        language: &impl Fn(NodeSlot) -> Option<String>,
    ) -> Reaching {
        let mut pending = Vec::new();
        let mut current = Some(node);
        let mut outer = Reaching::default();
        while let Some(node) = current {
            if let Some(known) = self.elements.get(&node) {
                outer = *known;
                break;
            }
            let computed = style(node);
            let above = parent(node);
            let stops = computed.as_ref().is_some_and(|computed| {
                stops_propagation(computed, above.and_then(style).as_deref())
            });
            pending.push((node, computed));
            current = if stops { None } else { above };
        }
        while let Some((node, computed)) = pending.pop() {
            outer.depth += 1;
            if let Some(tag) = language(node) {
                outer.underline_right = underlines_right(&tag);
            }
            if let Some(style) = computed {
                if style.specifies_concrete_color() {
                    outer.color_depth = Some(outer.depth);
                }
                if is_block(&style) {
                    self.blocks.push(Arc::clone(&style));
                    outer.block = Some(self.blocks.len() - 1);
                }
                if decorates(&style) {
                    self.links.push(Link {
                        style,
                        outer: outer.link,
                        depth: outer.depth,
                        color_depth: outer.color_depth,
                        underline_right: outer.underline_right,
                    });
                    outer.link = Some(self.links.len() - 1);
                }
            }
            self.elements.insert(node, outer);
        }
        outer
    }
}

/// Whether vertical text of the language `tag` is underlined on the right.
///
/// Spec: CSS Text Decoration 4 Appendix B: Japanese, Korean, and Mongolian.
fn underlines_right(tag: &str) -> bool {
    let primary = tag.split('-').next().unwrap_or_default();
    ["ja", "ko", "mn"]
        .iter()
        .any(|language| primary.eq_ignore_ascii_case(language))
}

/// Whether the box is something other than an inline box.
fn is_block(style: &ComputedStyle) -> bool {
    style.get("display").is_some()
        && !["inline", "contents", "ruby", "ruby-text"]
            .iter()
            .any(|display| has_keyword(style, "display", display))
}

/// Whether the box itself draws decorations: it has lines, it generates a box,
/// and it is visible.
fn decorates(style: &ComputedStyle) -> bool {
    let lines = match style.get("text-decoration-line") {
        Some(PropertyValue::Keyword(keyword)) => !keyword.eq_ignore_ascii_case("none"),
        Some(PropertyValue::Tokens(_)) => true,
        _ => false,
    };
    lines && !has_keyword(style, "display", "contents") && super::paints_visible(style)
}

/// Whether no ancestor's decoration enters this box.
fn stops_propagation(style: &ComputedStyle, container: Option<&ComputedStyle>) -> bool {
    let floated = matches!(
        style.get("float"),
        Some(PropertyValue::Keyword(side)) if !side.eq_ignore_ascii_case("none")
    );
    let out_of_flow =
        has_keyword(style, "position", "absolute") || has_keyword(style, "position", "fixed");
    // CSS Display 3 §2.7: a flex or grid item is blockified, so its specified
    // `inline-*` does not make it atomic.
    let item = container.is_some_and(|container| {
        ["flex", "inline-flex", "grid", "inline-grid"]
            .iter()
            .any(|display| has_keyword(container, "display", display))
    });
    let atomic = !item
        && ["inline-block", "inline-table", "inline-flex", "inline-grid"]
            .iter()
            .any(|display| has_keyword(style, "display", display));
    // Spec: CSS Text Decoration 4 §2.1: of a ruby container, only the base.
    let annotation = has_keyword(style, "display", "ruby-text");
    floated || out_of_flow || atomic || annotation
}

fn has_keyword(style: &ComputedStyle, property: &str, expected: &str) -> bool {
    matches!(
        style.get(property),
        Some(PropertyValue::Keyword(keyword)) if keyword.eq_ignore_ascii_case(expected)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(index: u32) -> NodeSlot {
        NodeSlot::new(index, 0)
    }

    fn styled(declarations: &[(&'static str, &str)]) -> Arc<ComputedStyle> {
        let mut style = ComputedStyle::default();
        for (name, value) in declarations {
            style
                .properties
                .insert(name, PropertyValue::Keyword((*value).into()));
        }
        Arc::new(style)
    }

    /// Records a run in element `styles.len() - 1` of a single ancestor chain.
    fn decorating(styles: &[Arc<ComputedStyle>]) -> usize {
        let mut decorators = TextDecorators::default();
        let element = u32::try_from(styles.len() - 1).unwrap_or(0);
        let fragment = slot(100);
        decorators.reach(
            DecoratedRun {
                fragment,
                element: slot(element),
                pseudo: None,
                style: &styles[styles.len() - 1],
            },
            |node| node.raw_index().checked_sub(1).map(slot),
            |node| styles.get(node.index()).cloned(),
            |_| None,
        );
        decorators
            .key(fragment)
            .map_or(0, |key| decorators.boxes(key).len())
    }

    #[test]
    fn in_flow_descendants_are_decorated_by_every_ancestor() {
        let underline = styled(&[("text-decoration-line", "underline")]);
        let plain = styled(&[]);
        assert_eq!(
            decorating(&[underline.clone(), underline, plain.clone(), plain]),
            2
        );
    }

    #[test]
    fn floats_out_of_flow_boxes_and_atomic_inlines_are_not_decorated() {
        let underline = styled(&[("text-decoration-line", "underline")]);
        for boundary in [
            ("float", "left"),
            ("position", "absolute"),
            ("position", "fixed"),
            ("display", "inline-block"),
            ("display", "inline-table"),
        ] {
            let inside = styled(&[]);
            assert_eq!(
                decorating(&[underline.clone(), styled(&[boundary]), inside]),
                0,
                "{boundary:?}"
            );
        }
        let flex = styled(&[("display", "flex"), ("text-decoration-line", "underline")]);
        let item = styled(&[("display", "inline-block")]);
        assert_eq!(decorating(&[flex, item, styled(&[])]), 1, "a flex item");
    }
}
