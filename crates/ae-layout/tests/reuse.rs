//! A layout that reuses the page's last one lays out what a fresh one lays out.
//!
//! A generated tree goes through the edits a script makes between two
//! measurements. After each edit it is laid out twice, with the [`LayoutReuse`]
//! the whole sequence shares and from nothing, and the two results have to be
//! equal down to the last glyph position.

use std::collections::HashMap;
use std::sync::Arc;

use ae_base::NodeSlot;
use ae_css::parse_component_values_str;
use ae_layout::{ConstraintSpace, ElementNode, LayoutReuse, Node, layout, layout_reusing};
use ae_style::computed::{ComputedStyle, compute_value};
use ae_text::{FontSet, builtin_face};

/// Declarations the generator picks from. Every formatting context that keeps the
/// layouts of its items is here, and so are the inputs those layouts depend on:
/// percentages, positioning, floats, writing modes and font-relative lengths.
const STYLES: &[&str] = &[
    "display:block",
    "display:block;padding:3px;width:60%",
    "display:flex",
    "display:flex;flex-direction:column;height:80px",
    "display:flex;flex-wrap:wrap;align-items:center",
    "display:grid;grid-template-columns:1fr 2fr",
    "display:grid;grid-template-columns:40px auto",
    "display:inline",
    "display:inline-block;width:5ch",
    "display:block;float:left;width:30px",
    "display:block;position:relative;left:4px",
    "display:block;position:absolute;top:10%;right:5px",
    "display:block;position:fixed;bottom:0px",
    "display:block;font-size:24px;line-height:1.5",
    "display:block;height:50%;overflow:hidden",
    "display:block;container-type:inline-size",
    "display:block;writing-mode:vertical-rl;height:90px",
    "display:block;direction:rtl;text-align:right",
    "display:none",
];

/// A table takes only rows and a row only cells, so these come together.
const TABLE: [&str; 3] = [
    "display:table;width:80%",
    "display:table-row",
    "display:table-cell;padding:2px",
];

const WORDS: &[&str] = &[
    "a",
    "reuse",
    "two words",
    "a longer line of text to break",
    " ",
];

fn style(declarations: &str) -> Arc<ComputedStyle> {
    let mut properties = ae_style::PropertyMap::default();
    for declaration in declarations.split(';') {
        if let Some((name, value)) = declaration.split_once(':') {
            properties.insert(
                name.to_owned(),
                compute_value(name, &parse_component_values_str(value)),
            );
        }
    }
    Arc::new(ComputedStyle {
        properties,
        ..ComputedStyle::default()
    })
}

/// Deterministic pseudo-random numbers (`xorshift64*`).
struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let word = self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33;
        usize::try_from(word).unwrap_or(0) % bound.max(1)
    }
}

#[derive(Clone)]
enum Item {
    Text(String),
    Tree(Tree),
}

/// An owned box tree, as a page's arena holds it.
#[derive(Clone)]
struct Tree {
    slot: u32,
    declarations: &'static str,
    style: Arc<ComputedStyle>,
    first_line: Option<Arc<ComputedStyle>>,
    children: Vec<Item>,
}

/// Makes trees over a palette of shared styles.
struct Maker {
    rng: Rng,
    palette: HashMap<&'static str, Arc<ComputedStyle>>,
    next_slot: u32,
}

impl Maker {
    fn new(seed: u64) -> Self {
        Self {
            rng: Rng(seed),
            palette: STYLES
                .iter()
                .chain(&TABLE)
                .map(|css| (*css, style(css)))
                .collect(),
            next_slot: 1,
        }
    }

    fn text(&mut self) -> Item {
        Item::Text(WORDS[self.rng.below(WORDS.len())].to_owned())
    }

    fn declarations(&mut self) -> &'static str {
        STYLES[self.rng.below(STYLES.len())]
    }

    fn element(&mut self, declarations: &'static str, children: Vec<Item>) -> Tree {
        self.next_slot += 1;
        Tree {
            slot: self.next_slot,
            declarations,
            style: Arc::clone(&self.palette[declarations]),
            first_line: None,
            children,
        }
    }

    fn table(&mut self, depth: usize) -> Tree {
        let mut rows = Vec::new();
        for _ in 0..2 {
            let mut cells = Vec::new();
            for _ in 0..2 {
                let content = vec![self.text(), Item::Tree(self.tree(depth))];
                cells.push(Item::Tree(self.element(TABLE[2], content)));
            }
            rows.push(Item::Tree(self.element(TABLE[1], cells)));
        }
        self.element(TABLE[0], rows)
    }

    fn tree(&mut self, depth: usize) -> Tree {
        if depth > 1 && self.rng.below(6) == 0 {
            return self.table(depth - 1);
        }
        let mut children = Vec::new();
        for _ in 0..=self.rng.below(3) {
            children.push(if depth == 0 || self.rng.below(3) == 0 {
                self.text()
            } else {
                Item::Tree(self.tree(depth - 1))
            });
        }
        let declarations = self.declarations();
        let mut tree = self.element(declarations, children);
        tree.first_line = (self.rng.below(12) == 0).then(|| style("font-size:20px"));
        tree
    }

    /// Changes one box somewhere under `tree`.
    fn edit(&mut self, tree: &mut Tree) {
        let children = tree.children.len();
        if self.rng.below(4) != 0
            && let Some(Item::Tree(child)) = tree.children.get_mut(self.rng.below(children))
        {
            return self.edit(child);
        }
        let edits = if TABLE.contains(&tree.declarations) {
            1
        } else {
            6
        };
        match self.rng.below(edits) {
            // The same value in a new copy, as a cascade that rewrites it makes.
            0 => tree.style = style(tree.declarations),
            1 => {
                tree.declarations = self.declarations();
                tree.style = Arc::clone(&self.palette[tree.declarations]);
            }
            2 => {
                tree.children.pop();
            }
            3 => tree.children.insert(0, Item::Tree(self.tree(1))),
            4 => tree.children.reverse(),
            _ => tree.children.push(self.text()),
        }
    }
}

impl Tree {
    fn view(&self) -> ElementNode<'_> {
        ElementNode {
            name: "div",
            style: &self.style,
            node: Some(NodeSlot::new(self.slot, 1)),
            first_line: self.first_line.as_deref(),
            marker: None,
            children: self
                .children
                .iter()
                .map(|child| match child {
                    Item::Text(text) => Node::Text(text),
                    Item::Tree(tree) => Node::Element(tree.view()),
                })
                .collect(),
        }
    }

    fn styles(
        &self,
        keep: &mut impl FnMut(&Arc<ComputedStyle>) -> bool,
    ) -> Vec<Arc<ComputedStyle>> {
        let mut styles: Vec<_> = [Some(&self.style), self.first_line.as_ref()]
            .into_iter()
            .flatten()
            .filter(|style| keep(style))
            .cloned()
            .collect();
        for child in &self.children {
            if let Item::Tree(tree) = child {
                styles.extend(tree.styles(keep));
            }
        }
        styles
    }
}

fn fonts() -> Result<Arc<FontSet>, String> {
    let face = builtin_face().map_err(|error| error.to_string())?;
    Ok(Arc::new(FontSet::new(vec![face])))
}

fn body(children: Vec<Item>) -> Tree {
    Tree {
        slot: 1,
        declarations: STYLES[0],
        style: style(STYLES[0]),
        first_line: None,
        children,
    }
}

/// Lays `tree` out both ways. Two layouts agree when they print the same, errors
/// and dropped boxes included. Returns whether there was a layout.
fn compare(
    step: &str,
    tree: &Tree,
    fonts: &Arc<FontSet>,
    constraint: &ConstraintSpace,
    styles: Vec<Arc<ComputedStyle>>,
    reuse: &LayoutReuse,
) -> Result<bool, String> {
    let root = tree.view();
    let images = ae_layout::ShapeImageMap::new();
    let reused = layout_reusing(&root, fonts, constraint, &images, styles, reuse);
    let fresh = layout(&root, fonts, constraint);
    let laid_out = fresh.is_ok();
    if format!("{reused:?}") == format!("{fresh:?}") {
        Ok(laid_out)
    } else {
        Err(format!("{step}: the layouts differ"))
    }
}

#[test]
fn edited_trees_get_the_layout_of_a_fresh_pass() -> Result<(), String> {
    let mut fonts = fonts()?;
    let mut laid_out = 0;
    for seed in 1..=24_u64 {
        let mut maker = Maker::new(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let children = (0..4).map(|_| Item::Tree(maker.tree(3))).collect();
        let mut tree = body(children);
        let reuse = LayoutReuse::default();
        let mut constraint = ConstraintSpace::horizontal(400.0);
        for step in 0..16 {
            match step {
                5 => constraint = ConstraintSpace::horizontal(250.0),
                8 => {
                    constraint.available_block = Some(300.0);
                    constraint.percentage_block_basis = Some(300.0);
                }
                11 => fonts = self::fonts()?,
                _ => {}
            }
            // A caller may hold only some of the styles; the others must not be
            // recognized by an address that can name another style next time.
            let partial = step % 5 == 4;
            let styles = tree.styles(&mut |_| !partial || maker.rng.below(2) == 0);
            let name = format!("seed {seed}, step {step}");
            laid_out += usize::from(compare(&name, &tree, &fonts, &constraint, styles, &reuse)?);
            maker.edit(&mut tree);
        }
    }
    assert!(laid_out > 200, "only {laid_out} of 384 trees were laid out");
    Ok(())
}
