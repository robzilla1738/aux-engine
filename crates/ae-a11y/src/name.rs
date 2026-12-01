//! `AccName` 1.2 §4.3.2 text alternative.
//!
//! The first non-empty source wins, in spec order:
//! 1. `aria-labelledby` (step 2B, `LabelledBy`) — one hop; a node reached by
//!    `aria-labelledby` does not follow its own `aria-labelledby` (example 3).
//! 2. `aria-label` (step 2D).
//! 3. Host-language label: HTML `label` contents, or `img` `alt` (step 2E).
//! 4. Name from contents when the role allows it, the node is a `label`, or
//!    this walk is already inside contents or a reference (step 2F).

use std::fmt;

use crate::role::{Role, mapped_role};
use crate::snapshot::{Forest, attribute, flat, is_hidden, is_text, local_eq};

/// Naming walk failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeError {
    /// Name recursion or raw text exceeded the depth budget at `node`.
    TooDeep { node: u32 },
}

impl fmt::Display for TreeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooDeep { node } => {
                write!(formatter, "accessible name walk too deep at node {node}")
            }
        }
    }
}

impl std::error::Error for TreeError {}

/// Name recursion budget. Past this the walk returns [`TreeError::TooDeep`]
/// instead of growing the thread stack.
const MAX_NAME_DEPTH: usize = 256;

#[derive(Clone, Copy)]
enum Entry {
    Node,
    Referenced,
    Label,
    Content,
}

struct Walk {
    stack: Vec<u32>,
    inside_labelledby: bool,
    include_hidden: bool,
}

pub(crate) fn accessible_name(forest: &Forest<'_>, id: u32) -> Result<String, TreeError> {
    let mut walk = Walk {
        stack: Vec::new(),
        inside_labelledby: false,
        include_hidden: false,
    };
    Ok(flat(&piece(forest, id, Entry::Node, &mut walk)?))
}

fn piece(forest: &Forest<'_>, id: u32, entry: Entry, walk: &mut Walk) -> Result<String, TreeError> {
    let Some(node) = forest.node(id) else {
        return Ok(String::new());
    };
    let hidden = is_hidden(node);
    let referenced = matches!(entry, Entry::Referenced);
    if hidden && !walk.include_hidden && !referenced {
        return Ok(String::new());
    }
    if is_text(node) {
        return Ok(node.text.clone());
    }
    if walk.stack.len() >= MAX_NAME_DEPTH {
        return Err(TreeError::TooDeep { node: id });
    }
    let reentry = walk.stack.contains(&id);
    if reentry && matches!(entry, Entry::Content | Entry::Label) {
        return raw_text(forest, id, walk.include_hidden, 0);
    }
    let saved_hidden = walk.include_hidden;
    if referenced && hidden {
        walk.include_hidden = true;
    }
    if !reentry {
        walk.stack.push(id);
    }
    let result = compute(forest, id, entry, walk);
    if !reentry {
        walk.stack.pop();
    }
    walk.include_hidden = saved_hidden;
    result
}

fn compute(
    forest: &Forest<'_>,
    id: u32,
    entry: Entry,
    walk: &mut Walk,
) -> Result<String, TreeError> {
    if let Some(name) = from_labelledby(forest, id, walk)? {
        return Ok(name);
    }
    if let Some(name) = from_aria_label(forest, id) {
        return Ok(name);
    }
    if let Some(name) = from_host_label(forest, id, walk)? {
        return Ok(name);
    }
    if let Some(name) = from_contents(forest, id, entry, walk)? {
        return Ok(name);
    }
    Ok(String::new())
}

fn from_labelledby(
    forest: &Forest<'_>,
    id: u32,
    walk: &mut Walk,
) -> Result<Option<String>, TreeError> {
    if walk.inside_labelledby {
        return Ok(None);
    }
    let Some(raw) = owned_attr(forest, id, "aria-labelledby") else {
        return Ok(None);
    };
    let refs = labelled_ids(forest, &raw);
    if refs.is_empty() {
        return Ok(None);
    }
    let saved = walk.inside_labelledby;
    walk.inside_labelledby = true;
    let mut parts = Vec::new();
    let mut failure = None;
    for target in refs {
        match piece(forest, target, Entry::Referenced, walk) {
            Ok(part) if !part.is_empty() => parts.push(part),
            Ok(_) => {}
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    walk.inside_labelledby = saved;
    if let Some(error) = failure {
        return Err(error);
    }
    let name = flat(&parts.join(" "));
    if name.is_empty() {
        Ok(None)
    } else {
        Ok(Some(name))
    }
}

fn labelled_ids(forest: &Forest<'_>, raw: &str) -> Vec<u32> {
    raw.split_ascii_whitespace()
        .filter_map(|token| forest.element_id(token))
        .collect()
}

fn from_aria_label(forest: &Forest<'_>, id: u32) -> Option<String> {
    let raw = owned_attr(forest, id, "aria-label")?;
    let name = flat(&raw);
    if name.is_empty() { None } else { Some(name) }
}

fn from_host_label(
    forest: &Forest<'_>,
    id: u32,
    walk: &mut Walk,
) -> Result<Option<String>, TreeError> {
    if forest.node(id).is_some_and(|node| local_eq(node, "img"))
        && let Some(alt) = owned_attr(forest, id, "alt")
    {
        let name = flat(&alt);
        if !name.is_empty() {
            return Ok(Some(name));
        }
    }
    let labels = forest.labels_for(id);
    if labels.is_empty() {
        return Ok(None);
    }
    let mut raw = String::new();
    for (index, label) in labels.iter().enumerate() {
        if index > 0 {
            raw.push(' ');
        }
        raw.push_str(&piece(forest, *label, Entry::Label, walk)?);
    }
    let name = flat(&raw);
    if name.is_empty() {
        Ok(None)
    } else {
        Ok(Some(name))
    }
}

fn from_contents(
    forest: &Forest<'_>,
    id: u32,
    entry: Entry,
    walk: &mut Walk,
) -> Result<Option<String>, TreeError> {
    if !allows_contents(forest, id, entry) {
        return Ok(None);
    }
    let mut raw = String::new();
    let children = forest.child_ids(id).to_vec();
    for child in children {
        raw.push_str(&piece(forest, child, Entry::Content, walk)?);
    }
    let name = flat(&raw);
    if name.is_empty() {
        Ok(None)
    } else {
        Ok(Some(name))
    }
}

fn allows_contents(forest: &Forest<'_>, id: u32, entry: Entry) -> bool {
    if matches!(entry, Entry::Referenced | Entry::Label | Entry::Content) {
        return true;
    }
    let Some(node) = forest.node(id) else {
        return false;
    };
    if local_eq(node, "label") {
        return true;
    }
    matches!(
        mapped_role(node),
        Some(Role::Button | Role::Link | Role::Heading { .. })
    )
}

fn raw_text(
    forest: &Forest<'_>,
    id: u32,
    include_hidden: bool,
    depth: usize,
) -> Result<String, TreeError> {
    if depth >= MAX_NAME_DEPTH {
        return Err(TreeError::TooDeep { node: id });
    }
    let Some(node) = forest.node(id) else {
        return Ok(String::new());
    };
    if is_hidden(node) && !include_hidden {
        return Ok(String::new());
    }
    if is_text(node) {
        return Ok(node.text.clone());
    }
    let mut raw = String::new();
    let children = forest.child_ids(id).to_vec();
    for child in children {
        raw.push_str(&raw_text(forest, child, include_hidden, depth + 1)?);
    }
    Ok(raw)
}

fn owned_attr(forest: &Forest<'_>, id: u32, name: &str) -> Option<String> {
    forest
        .node(id)
        .and_then(|node| attribute(node, name))
        .map(str::to_owned)
}
