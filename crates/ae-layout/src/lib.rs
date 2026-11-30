#![forbid(unsafe_code)]

//! `LayoutNG` fragment tree for block, inline, and float formatting.
//!
//! Spec: CSS 2.2 §8.3.1, §9.2.1.1, §9.4.1, §9.4.2, §9.5, §10.3.3, §10.3.5, §10.6.3, §10.6.7;
//! CSS Display 3 §2.7; CSS Text 3 §4–§5; CSS Text 4 `white-space` and `text-wrap`.

mod block;
mod constraint;
mod error;
mod exclusion;
mod flow;
mod fragment;
mod inline;
mod token;
mod tree;
mod used;

pub use constraint::ConstraintSpace;
pub use error::LayoutError;
pub use exclusion::{Clear, ExclusionSpace, FloatSide};
pub use fragment::{Fragment, FragmentKind, FragmentTree, PositionedGlyph};
pub use token::BreakToken;
pub use tree::{ElementNode, LayoutResult, Node, layout, layout_with_break};
