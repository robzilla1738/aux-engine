//! `AccName` 1.2 §4.3.2 text alternative.
//!
//! The first non-empty source wins, in spec order:
//! 1. `aria-labelledby` (step 2B, `LabelledBy`) — one hop; a node reached by
//!    `aria-labelledby` does not follow its own `aria-labelledby` (example 3).
//! 2. `aria-label` (step 2D).
//! 3. Host-language label: HTML `label` contents, or `img` `alt` (step 2E).
//! 4. Name from contents when the role allows it, the node is a `label`, or
//!    this walk is already inside contents or a reference (step 2F).
//!
//! The walk is an explicit heap stack. A finite acyclic snapshot always
//! terminates; parent cycles are rejected when the snapshot is built.

use crate::role::{Role, mapped_role};
use crate::snapshot::{Forest, attribute, flat, is_hidden, is_text, local_eq};

#[derive(Clone, Copy)]
enum Entry {
    Node,
    Referenced,
    Label,
    Content,
}

enum Stage {
    Enter,
    LabelledBy,
    HostLabel,
    Contents,
}

struct Walk {
    stack: Vec<u32>,
    inside_labelledby: bool,
    include_hidden: bool,
}

struct Frame {
    id: u32,
    entry: Entry,
    stage: Stage,
    saved_hidden: bool,
    saved_labelledby: bool,
    pushed: bool,
    index: usize,
    targets: Vec<u32>,
    parts: Vec<String>,
    raw: String,
    incoming: Option<String>,
}

pub(crate) fn accessible_name(forest: &Forest<'_>, id: u32) -> String {
    let mut walk = Walk {
        stack: Vec::new(),
        inside_labelledby: false,
        include_hidden: false,
    };
    let mut frames = vec![Frame::fresh(id, Entry::Node)];
    let mut root = String::new();
    while let Some(frame) = frames.pop() {
        match frame.stage {
            Stage::Enter => enter(forest, &mut walk, &mut frames, &mut root, frame),
            Stage::LabelledBy => labelled_by(forest, &mut walk, &mut frames, &mut root, frame),
            Stage::HostLabel => host_label(forest, &mut walk, &mut frames, &mut root, frame),
            Stage::Contents => contents(&mut walk, &mut frames, &mut root, frame),
        }
    }
    flat(&root)
}

fn enter(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    root: &mut String,
    mut frame: Frame,
) {
    frame.saved_hidden = walk.include_hidden;
    frame.saved_labelledby = walk.inside_labelledby;
    let Some(node) = forest.node(frame.id) else {
        finish(walk, frames, root, &frame, String::new());
        return;
    };
    let hidden = is_hidden(node);
    let referenced = matches!(frame.entry, Entry::Referenced);
    if hidden && !walk.include_hidden && !referenced {
        finish(walk, frames, root, &frame, String::new());
        return;
    }
    if is_text(node) {
        finish(walk, frames, root, &frame, node.text.clone());
        return;
    }
    let reentry = walk.stack.contains(&frame.id);
    if reentry && matches!(frame.entry, Entry::Content | Entry::Label) {
        let text = raw_text(forest, frame.id, walk.include_hidden);
        finish(walk, frames, root, &frame, text);
        return;
    }
    if referenced && hidden {
        walk.include_hidden = true;
    }
    if !reentry {
        walk.stack.push(frame.id);
        frame.pushed = true;
    }
    if !walk.inside_labelledby
        && let Some(raw) = owned_attr(forest, frame.id, "aria-labelledby")
    {
        let targets = labelled_ids(forest, &raw);
        if !targets.is_empty() {
            walk.inside_labelledby = true;
            frame.targets = targets;
            frame.index = 0;
            frame.stage = Stage::LabelledBy;
            resume(frames, frame, Entry::Referenced);
            return;
        }
    }
    after_labelledby(forest, walk, frames, root, frame);
}

fn labelled_by(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    root: &mut String,
    mut frame: Frame,
) {
    if let Some(part) = frame.incoming.take() {
        if !part.is_empty() {
            frame.parts.push(part);
        }
        frame.index += 1;
    }
    if frame.index < frame.targets.len() {
        resume(frames, frame, Entry::Referenced);
        return;
    }
    walk.inside_labelledby = frame.saved_labelledby;
    let name = flat(&frame.parts.join(" "));
    frame.parts.clear();
    if !name.is_empty() {
        finish(walk, frames, root, &frame, name);
        return;
    }
    after_labelledby(forest, walk, frames, root, frame);
}

fn after_labelledby(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    root: &mut String,
    mut frame: Frame,
) {
    if let Some(name) = from_aria_label(forest, frame.id) {
        finish(walk, frames, root, &frame, name);
        return;
    }
    if let Some(name) = from_img_alt(forest, frame.id) {
        finish(walk, frames, root, &frame, name);
        return;
    }
    let labels = forest.labels_for(frame.id);
    if !labels.is_empty() {
        frame.targets = labels;
        frame.index = 0;
        frame.raw.clear();
        frame.incoming = None;
        frame.stage = Stage::HostLabel;
        resume(frames, frame, Entry::Label);
        return;
    }
    begin_contents(forest, walk, frames, root, frame);
}

fn host_label(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    root: &mut String,
    mut frame: Frame,
) {
    if let Some(part) = frame.incoming.take() {
        if frame.index > 0 {
            frame.raw.push(' ');
        }
        frame.raw.push_str(&part);
        frame.index += 1;
    }
    if frame.index < frame.targets.len() {
        resume(frames, frame, Entry::Label);
        return;
    }
    let name = flat(&frame.raw);
    if !name.is_empty() {
        finish(walk, frames, root, &frame, name);
        return;
    }
    begin_contents(forest, walk, frames, root, frame);
}

fn begin_contents(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    root: &mut String,
    mut frame: Frame,
) {
    if !allows_contents(forest, frame.id, frame.entry) {
        finish(walk, frames, root, &frame, String::new());
        return;
    }
    frame.targets = forest.child_ids(frame.id).to_vec();
    frame.index = 0;
    frame.raw.clear();
    frame.incoming = None;
    frame.stage = Stage::Contents;
    contents(walk, frames, root, frame);
}

fn contents(walk: &mut Walk, frames: &mut Vec<Frame>, root: &mut String, mut frame: Frame) {
    if let Some(part) = frame.incoming.take() {
        frame.raw.push_str(&part);
        frame.index += 1;
    }
    if frame.index < frame.targets.len() {
        resume(frames, frame, Entry::Content);
        return;
    }
    let name = flat(&frame.raw);
    finish(walk, frames, root, &frame, name);
}

fn resume(frames: &mut Vec<Frame>, frame: Frame, entry: Entry) {
    let child = frame.targets[frame.index];
    frames.push(frame);
    frames.push(Frame::fresh(child, entry));
}

fn finish(walk: &mut Walk, frames: &mut [Frame], root: &mut String, frame: &Frame, value: String) {
    if frame.pushed {
        walk.stack.pop();
    }
    walk.include_hidden = frame.saved_hidden;
    walk.inside_labelledby = frame.saved_labelledby;
    if let Some(parent) = frames.last_mut() {
        parent.incoming = Some(value);
    } else {
        *root = value;
    }
}

fn labelled_ids(forest: &Forest<'_>, raw: &str) -> Vec<u32> {
    raw.split_ascii_whitespace()
        .filter_map(|token| forest.element_id(token))
        .collect()
}

fn from_img_alt(forest: &Forest<'_>, id: u32) -> Option<String> {
    if !forest.node(id).is_some_and(|node| local_eq(node, "img")) {
        return None;
    }
    let alt = owned_attr(forest, id, "alt")?;
    let name = flat(&alt);
    if name.is_empty() { None } else { Some(name) }
}

fn from_aria_label(forest: &Forest<'_>, id: u32) -> Option<String> {
    let raw = owned_attr(forest, id, "aria-label")?;
    let name = flat(&raw);
    if name.is_empty() { None } else { Some(name) }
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

/// Concatenate descendant text. Hidden subtrees are skipped unless
/// `include_hidden` is set. The snapshot has no parent cycles.
fn raw_text(forest: &Forest<'_>, id: u32, include_hidden: bool) -> String {
    let mut raw = String::new();
    let mut pending = vec![id];
    while let Some(current) = pending.pop() {
        let Some(node) = forest.node(current) else {
            continue;
        };
        if is_hidden(node) && !include_hidden {
            continue;
        }
        if is_text(node) {
            raw.push_str(&node.text);
            continue;
        }
        for child in forest.child_ids(current).iter().rev() {
            pending.push(*child);
        }
    }
    raw
}

fn owned_attr(forest: &Forest<'_>, id: u32, name: &str) -> Option<String> {
    forest
        .node(id)
        .and_then(|node| attribute(node, name))
        .map(str::to_owned)
}

impl Frame {
    fn fresh(id: u32, entry: Entry) -> Self {
        Self {
            id,
            entry,
            stage: Stage::Enter,
            saved_hidden: false,
            saved_labelledby: false,
            pushed: false,
            index: 0,
            targets: Vec::new(),
            parts: Vec::new(),
            raw: String::new(),
            incoming: None,
        }
    }
}
