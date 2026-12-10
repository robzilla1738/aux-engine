//! Single-build cost probe for `RenderTree::build`, measured from outside as CPU time.
//!
//! Wall-clock samples from inside a test are inflated by whatever else the host is doing
//! (this lane's measurements ran on a machine at load average 60-85, where in-band medians
//! were 2-10x the processor time). Process user CPU time is not: `/usr/bin/time -p` around
//! a process that performs the same build `builds` times reports the time the process
//! actually spent on a core.
//!
//! Protocol, used for the lane's timing table:
//!
//! ```text
//! cargo build --release -p ae-render-tree --example resolve_cost
//! one=$(/usr/bin/time -p target/release/examples/resolve_cost <elements> <depth> 1 2>&1 >/dev/null | awk '/^user/{print $2}')
//! many=$(/usr/bin/time -p target/release/examples/resolve_cost <elements> <depth> <builds+1> 2>&1 >/dev/null | awk '/^user/{print $2}')
//! # ns per element = (many - one) / <builds> / <elements> * 1e9
//! ```
//!
//! The one-build run is subtracted so document construction and process startup do not
//! enter the number. Build the same probe at the base commit to measure the baseline.
//!
//! The document shape matches `tests/timing.rs`: a spine of `depth - 1` elements with the
//! remaining elements as leaves under its deepest node, so every fringe element has exactly
//! `depth - 1` ancestors.

use ae_base::NodeSlot;
use ae_dom::{Document, DomError};
use ae_render_tree::RenderTree;

/// Fringe tags, matching the harness generator.
const LEAF_TAGS: [&str; 5] = ["div", "span", "p", "section", "li"];

fn append(document: &mut Document, parent: NodeSlot, tag: &str) -> Result<NodeSlot, DomError> {
    let node = document.create_element(tag)?;
    document.append_child(parent, node)
}

/// Deterministic document of exactly `elements` elements and maximum element level `depth`.
fn build(elements: usize, depth: usize) -> Result<Document, DomError> {
    let mut document = Document::new()?;
    let root = document.root();
    let mut spine = append(&mut document, root, "html")?;
    for _ in 2..depth {
        spine = append(&mut document, spine, "div")?;
    }
    for index in 0..elements.saturating_sub(depth - 1) {
        let leaf = append(&mut document, spine, LEAF_TAGS[index % LEAF_TAGS.len()])?;
        if index % 3 == 0 {
            document.set_attribute(leaf, "class", "item")?;
        }
        if index % 7 == 0 {
            document.set_attribute(leaf, "class", "item featured")?;
        }
        if index % 11 == 0 {
            document.set_attribute(leaf, "data-kind", "box")?;
        }
    }
    Ok(document)
}

fn argument(index: usize, fallback: usize) -> usize {
    std::env::args()
        .nth(index)
        .and_then(|value| value.parse().ok())
        .unwrap_or(fallback)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `resolve_cost <elements> <depth> <builds>`
    let elements = argument(1, 1_000);
    let depth = argument(2, 20);
    let builds = argument(3, 10);
    let document = build(elements, depth)?;
    for _ in 0..builds {
        std::hint::black_box(RenderTree::build(&document));
    }
    Ok(())
}
