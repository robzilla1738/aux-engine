//! `AccName` 1.2 §4.3 text alternative computation.
//!
//! Implements the §4.3.2 computation steps as an explicit heap-frame machine
//! (a deep acyclic snapshot cannot overflow the native stack):
//!
//! 1. Step 2.1 "Hidden Not Referenced": hidden nodes contribute nothing
//!    unless they are the direct target of an `aria-labelledby`/
//!    `aria-describedby` or host-language-label hop, in which case the whole
//!    subtree is included.
//! 2. Step 2.2 "LabelledBy": `aria-labelledby` IDREFs are processed in order
//!    and joined with spaces. The traversal never chains: a node reached
//!    inside a reference traversal does not follow its own `aria-labelledby`
//!    (example 3), but a node reached through content recursion or a host
//!    label still does (WPT `comp_name_from_content` nested-link cases).
//! 3. Step 2.3 "Embedded Control": a value-bearing control (textbox,
//!    combobox, listbox, or range) reached by content descent contributes its
//!    value, not its `aria-label` (step 2.4.1 exception). The control a
//!    `label` labels never contributes to that label's own traversal, which
//!    implements the HTML-AAM §4.1.1/§4.1.4 encapsulation exclusions.
//! 4. Step 2.4 `AriaLabel`.
//! 5. Step 2.5 "Host Language Label": HTML-AAM §4.1 per-element sources in
//!    order — associated `label` elements, `fieldset`/`legend`,
//!    `table`/`caption`, `img`/`alt`, button-input `value`, `title`,
//!    `placeholder` — then step 2.6/2.8 "Name From Content" and the step 2.9
//!    tooltip where the host language places it.
//!
//! Loop protection: a node entered through a reference or host-element hop is
//! never re-entered through another hop in the same computation (§4.3.2 step
//! 2.6 note: "each node in the subtree is consulted only once"). Content
//! descent alone cannot cycle because the snapshot is a tree.
//!
//! Hiddenness (§4.3.2 step 2.1) is taken from the snapshot markup, because the
//! snapshot carries no style:
//!
//! - `hidden` is a boolean attribute, so any value hides, including
//!   `hidden="false"` and `hidden="until-found"` (WHATWG HTML §3.2.6.5). The
//!   `aria-hidden="true"` state hides too; every other `aria-hidden` value is
//!   the "undefined"/false default (WAI-ARIA 1.2 §6.1).
//! - Hiddenness is inherited: a node inside a hidden subtree is hidden. A
//!   reference or host-label target therefore counts as hidden when only an
//!   ancestor is hidden, which activates the whole-subtree rule of §4.3.2
//!   step 2.1 examples 1-2.
//! - `aria-hidden` is ignored on `html` and `body` (HTML-AAM §3.5.18 and the
//!   §3.5.53 `html` row; change log "User Agents ignore aria-hidden=true
//!   on body and html elements"). The `hidden` attribute is honored there.
//! - A hidden `legend` or `caption` does not name its `fieldset` or `table`
//!   (HTML-AAM §3.5.40 and §3.5.22 notes); the next rendered `legend` is used.
//!
//! Presentational exposure (§4.3.2 step 2.5, WAI-ARIA 1.2 §5.2.7.3
//! "presentation role" and "Presentational Roles Conflict Resolution"):
//!
//! - A node exposed as presentational contributes no text alternative and no
//!   tooltip of its own, although its contents still contribute. An HTML
//!   `img` is a single entity, so `role="presentation"`/`none` on it is
//!   equivalent to `aria-hidden="true"` and contributes nothing at all.
//! - Presentation is inherited by required owned children (list items, table
//!   rows and cells, options) and by host-language labeling elements
//!   (`legend`, `caption`, `figcaption`, `summary`).
//! - Presentation is ignored, exposing the implicit role, when the element is
//!   focusable, carries a global `aria-*` attribute, or when a required child
//!   or the parent has an explicit non-presentational role. `presentation`
//!   also has the "name from: prohibited" characteristic for the root node.

use crate::role::{Role, mapped_role, role_in_context};
use crate::snapshot::{Forest, SnapshotNode, attribute, flat, is_text, local_eq};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// The node the computation started from.
    Root,
    /// Direct target of an `aria-labelledby`/`aria-describedby` hop.
    Reference,
    /// Direct target of a host-language label hop (`label`, `legend`,
    /// `caption`, `figcaption`).
    HostElement,
    /// Reached by content descent.
    Content,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Enter,
    References,
    Hops,
    Contents,
}

/// One ordered host-language or content source in a node's pipeline.
enum Source {
    /// Traverse these elements as host-label hops, joined with spaces.
    Hops(Vec<u32>),
    /// Immediate text; used when the flat result is non-empty.
    Text { value: String, is_title: bool },
    /// Immediate text used even when empty (`img` `alt`, HTML-AAM §4.1.10).
    Terminal { value: String, is_title: bool },
    /// Content traversal.
    Contents,
}

struct Walk {
    /// Nodes already entered through a reference or host-element hop.
    hop_visited: Vec<u32>,
    /// Inside an `aria-labelledby`/`aria-describedby` traversal.
    reference: bool,
    /// The directly-referenced node was hidden; include its whole subtree.
    include_hidden: bool,
    /// The control of the label whose subtree is being traversed.
    exclusion: Option<u32>,
    /// The node the computation started from.
    root: u32,
}

#[derive(Clone, Copy)]
struct Saved {
    reference: bool,
    include_hidden: bool,
    exclusion: Option<u32>,
}

struct Frame {
    id: u32,
    entry: Entry,
    stage: Stage,
    saved: Saved,
    targets: Vec<u32>,
    index: usize,
    join_space: bool,
    accum: String,
    incoming: Option<String>,
    sources: Vec<Source>,
    source_index: usize,
    title_consumed: bool,
}

/// Machine output written by the innermost (root) frame.
struct Out {
    text: String,
    title_consumed: bool,
}

/// The result of a text alternative computation.
pub(crate) struct Outcome {
    pub(crate) text: String,
    /// The winning source was the `title` attribute. Used to keep `title`
    /// out of the description when it already named the node (`AccName`
    /// §4.2 rows 3-4).
    pub(crate) title_consumed: bool,
}

/// `AccName` §4.1: accessible name of `id`.
pub(crate) fn accessible_name(forest: &Forest<'_>, id: u32) -> Outcome {
    run(forest, id, Entry::Root, false)
}

/// `AccName` §4.2: accessible description of `id`. `title_consumed` is the
/// flag from the name computation.
pub(crate) fn accessible_description(forest: &Forest<'_>, id: u32, title_consumed: bool) -> String {
    let Some(node) = forest.node(id) else {
        return String::new();
    };
    if let Some(raw) = attribute(node, "aria-describedby") {
        let targets = labelled_ids(forest, raw);
        if !targets.is_empty() {
            let mut accum = String::new();
            for target in targets {
                let outcome = run(forest, target, Entry::Reference, true);
                if !outcome.text.is_empty() {
                    if !accum.is_empty() {
                        accum.push(' ');
                    }
                    accum.push_str(&outcome.text);
                }
            }
            // §4.2: the first applicable markup is final even when empty.
            return flat(&accum);
        }
    }
    if let Some(raw) = attribute(node, "aria-description") {
        let text = flat(raw);
        if !text.is_empty() {
            return text;
        }
    }
    if !title_consumed && let Some(title) = attribute(node, "title") {
        return flat(title);
    }
    String::new()
}

fn run(forest: &Forest<'_>, id: u32, entry: Entry, reference: bool) -> Outcome {
    let mut walk = Walk {
        hop_visited: Vec::new(),
        reference,
        include_hidden: false,
        exclusion: None,
        root: id,
    };
    let mut frames = vec![Frame::fresh(id, entry)];
    let mut out = Out {
        text: String::new(),
        title_consumed: false,
    };
    while let Some(frame) = frames.pop() {
        match frame.stage {
            Stage::Enter => enter(forest, &mut walk, &mut frames, &mut out, frame),
            Stage::References | Stage::Hops | Stage::Contents => {
                collect(forest, &mut walk, &mut frames, &mut out, frame);
            }
        }
    }
    Outcome {
        text: flat(&out.text),
        title_consumed: out.title_consumed,
    }
}

fn enter(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    out: &mut Out,
    mut frame: Frame,
) {
    frame.saved = Saved {
        reference: walk.reference,
        include_hidden: walk.include_hidden,
        exclusion: walk.exclusion,
    };
    let Some(node) = forest.node(frame.id) else {
        finish(walk, frames, out, &frame, String::new());
        return;
    };
    let hop = matches!(frame.entry, Entry::Reference | Entry::HostElement);
    let hidden = if hop {
        // §4.3.2 step 2.1 asks whether the node the relation references was
        // hidden, so the answer includes hidden ancestors.
        hidden_with_ancestors(forest, frame.id)
    } else {
        own_hidden(node)
    };
    if hidden {
        if hop {
            // §4.3.2 step 2.1: include the whole subtree of a hidden node
            // that is the direct target of the hop.
            walk.include_hidden = true;
        } else if !walk.include_hidden {
            finish(walk, frames, out, &frame, String::new());
            return;
        }
    }
    if is_text(node) {
        finish(walk, frames, out, &frame, node.text.clone());
        return;
    }
    if hop {
        if walk.hop_visited.contains(&frame.id) {
            finish(walk, frames, out, &frame, String::new());
            return;
        }
        walk.hop_visited.push(frame.id);
    }
    if matches!(frame.entry, Entry::HostElement) {
        // HTML-AAM §4.1.1: the text equivalent computation of the label
        // element's subtree. The control the label labels is excluded.
        if local_eq(node, "label") {
            walk.exclusion = forest.labelled_control(frame.id);
        }
        begin_contents(forest, walk, frames, out, frame);
        return;
    }
    if matches!(frame.entry, Entry::Root)
        && (mapped_role(node).is_some_and(Role::prohibits_naming)
            // §4.3.2 step 1 also covers roles whose `nameFrom` is
            // "prohibited": `presentation`/`none` (WAI-ARIA 1.2 §5.2.7.3).
            || exposes_presentational(forest, frame.id))
    {
        finish(walk, frames, out, &frame, String::new());
        return;
    }
    if matches!(frame.entry, Entry::Content) {
        if walk.exclusion == Some(frame.id) {
            finish(walk, frames, out, &frame, String::new());
            return;
        }
        if frame.id != walk.root
            && let Some(role) = role_in_context(forest, frame.id)
            && role.is_embedded_value_control()
        {
            // §4.3.2 step 2.3/2.4.1: an embedded control contributes its
            // value; its aria-label is ignored during content recursion.
            let value = control_value(forest, frame.id, role);
            finish(walk, frames, out, &frame, value);
            return;
        }
    }
    if !walk.reference
        && let Some(raw) = attribute(node, "aria-labelledby")
    {
        let targets = labelled_ids(forest, raw);
        if !targets.is_empty() {
            walk.reference = true;
            frame.targets = targets;
            frame.index = 0;
            frame.join_space = true;
            frame.accum.clear();
            frame.incoming = None;
            frame.stage = Stage::References;
            resume(frames, frame, Entry::Reference);
            return;
        }
    }
    pipeline(forest, walk, frames, out, frame);
}

/// Continue after the reference stage or directly from `enter`: `aria-label`
/// (step 2.4), then the ordered host-language pipeline.
fn pipeline(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    out: &mut Out,
    mut frame: Frame,
) {
    if let Some(name) = from_aria_label(forest, frame.id) {
        finish(walk, frames, out, &frame, name);
        return;
    }
    let sources = host_pipeline(forest, &frame);
    frame.sources = sources;
    frame.source_index = 0;
    advance_sources(forest, walk, frames, out, frame);
}

/// Walk the ordered source list. Immediate text sources resolve in place;
/// hops and contents suspend the frame behind child frames.
fn advance_sources(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    out: &mut Out,
    mut frame: Frame,
) {
    while frame.source_index < frame.sources.len() {
        let index = frame.source_index;
        match &frame.sources[index] {
            Source::Text { value, is_title } => {
                if flat(value).is_empty() {
                    frame.source_index += 1;
                    continue;
                }
                frame.title_consumed = *is_title;
                let text = value.clone();
                finish(walk, frames, out, &frame, text);
                return;
            }
            Source::Terminal { value, is_title } => {
                frame.title_consumed = *is_title;
                let text = value.clone();
                finish(walk, frames, out, &frame, text);
                return;
            }
            Source::Hops(targets) => {
                frame.targets.clone_from(targets);
                frame.index = 0;
                frame.join_space = true;
                frame.accum.clear();
                frame.incoming = None;
                frame.stage = Stage::Hops;
                resume(frames, frame, Entry::HostElement);
                return;
            }
            Source::Contents => {
                frame.targets = forest.child_ids(frame.id).to_vec();
                frame.index = 0;
                frame.join_space = false;
                frame.accum.clear();
                frame.incoming = None;
                frame.source_index += 1;
                if frame.targets.is_empty() {
                    continue;
                }
                frame.stage = Stage::Contents;
                resume(frames, frame, Entry::Content);
                return;
            }
        }
    }
    finish(walk, frames, out, &frame, String::new());
}

/// Shared collection step for reference, hop, and content frames.
fn collect(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    out: &mut Out,
    mut frame: Frame,
) {
    if let Some(part) = frame.incoming.take() {
        frame.accum.push_str(&part);
        if frame.join_space {
            frame.accum.push(' ');
        }
        frame.index += 1;
    }
    if frame.index < frame.targets.len() {
        let entry = match frame.stage {
            Stage::References => Entry::Reference,
            Stage::Hops => Entry::HostElement,
            Stage::Contents | Stage::Enter => Entry::Content,
        };
        resume(frames, frame, entry);
        return;
    }
    // Results accumulate raw; the flat string normalization happens once at
    // the end of the whole computation (§4.3.1 "flat string"), so boundary
    // whitespace inside elements stays significant.
    let text = std::mem::take(&mut frame.accum);
    if matches!(frame.stage, Stage::References) {
        // The reference traversal ended; any later host labels and contents
        // are not part of it.
        walk.reference = frame.saved.reference;
        if !flat(&text).is_empty() {
            finish(walk, frames, out, &frame, text);
            return;
        }
        // §4.3.2 step 2.2: an empty reference result falls through.
        pipeline(forest, walk, frames, out, frame);
        return;
    }
    if !flat(&text).is_empty() {
        finish(walk, frames, out, &frame, text);
        return;
    }
    // Hops and contents are pipeline sources; an empty result advances to
    // the next source (contents already incremented when it started).
    if matches!(frame.stage, Stage::Hops) {
        frame.source_index += 1;
    }
    frame.stage = Stage::Enter;
    advance_sources(forest, walk, frames, out, frame);
}

fn begin_contents(
    forest: &Forest<'_>,
    walk: &mut Walk,
    frames: &mut Vec<Frame>,
    out: &mut Out,
    mut frame: Frame,
) {
    frame.targets = forest.child_ids(frame.id).to_vec();
    frame.index = 0;
    frame.join_space = false;
    frame.accum.clear();
    frame.incoming = None;
    if frame.targets.is_empty() {
        finish(walk, frames, out, &frame, String::new());
        return;
    }
    frame.stage = Stage::Contents;
    resume(frames, frame, Entry::Content);
}

fn resume(frames: &mut Vec<Frame>, frame: Frame, entry: Entry) {
    let child = frame.targets[frame.index];
    frames.push(frame);
    frames.push(Frame::fresh(child, entry));
}

fn finish(walk: &mut Walk, frames: &mut [Frame], out: &mut Out, frame: &Frame, value: String) {
    walk.reference = frame.saved.reference;
    walk.include_hidden = frame.saved.include_hidden;
    walk.exclusion = frame.saved.exclusion;
    if let Some(parent) = frames.last_mut() {
        parent.incoming = Some(value);
    } else {
        out.text = value;
        out.title_consumed = frame.title_consumed;
    }
}

fn labelled_ids(forest: &Forest<'_>, raw: &str) -> Vec<u32> {
    raw.split_ascii_whitespace()
        .filter_map(|token| forest.element_id(token))
        .collect()
}

fn from_aria_label(forest: &Forest<'_>, id: u32) -> Option<String> {
    let node = forest.node(id)?;
    let raw = attribute(node, "aria-label")?;
    if flat(raw).is_empty() {
        None
    } else {
        Some(raw.to_owned())
    }
}

/// The ordered host-language and content sources for a node, per HTML-AAM
/// §4.1. Element-specific attribute sources come first in spec order; the
/// content step is then inserted ahead of any tooltip source (§4.3.2 steps
/// 2.6 and 2.9 ordering) and `title` closes the pipeline when the host
/// language has not already placed it.
fn host_pipeline(forest: &Forest<'_>, frame: &Frame) -> Vec<Source> {
    let Some(node) = forest.node(frame.id) else {
        return Vec::new();
    };
    if let Some(sources) = presentational_sources(forest, frame.id) {
        return sources;
    }
    let title = attribute(node, "title").map(str::to_owned);

    let mut sources = Vec::new();
    let labels = forest.labels_for(frame.id);
    let has_labels = !labels.is_empty();

    let name = node.local_name.to_ascii_lowercase();
    let input_kind = if name == "input" {
        attribute(node, "type")
            .unwrap_or("text")
            .to_ascii_lowercase()
    } else {
        String::new()
    };

    let mut title_placed = false;
    let push_title = |sources: &mut Vec<Source>, title: &Option<String>| {
        if let Some(title) = title {
            sources.push(Source::Text {
                value: title.clone(),
                is_title: true,
            });
            return true;
        }
        false
    };

    if name == "input" {
        input_pipeline(
            node,
            &input_kind,
            &labels,
            has_labels,
            title.as_deref(),
            &mut sources,
            &mut title_placed,
        );
    } else if name == "textarea"
        || name == "select"
        || name == "output"
        || name == "meter"
        || name == "progress"
    {
        // HTML-AAM §4.1.1 (textarea), §4.1.6 (output), §4.1.7 (others).
        if has_labels {
            sources.push(Source::Hops(labels.clone()));
        }
        title_placed = push_title(&mut sources, &title);
    } else if name == "button" {
        // HTML-AAM §4.1.4: label, then the subtree, then title. Contents
        // are inserted uniformly below.
        if has_labels {
            sources.push(Source::Hops(labels.clone()));
        }
        title_placed = push_title(&mut sources, &title);
    } else if name == "fieldset" {
        // HTML-AAM §4.1.5: first rendered legend child, then title. A hidden
        // legend does not name the fieldset (§3.5.40 note).
        if let Some(legend) = first_rendered_child_element(forest, frame.id, "legend") {
            sources.push(Source::Hops(vec![legend]));
        }
        title_placed = push_title(&mut sources, &title);
    } else if name == "table" {
        // HTML-AAM §4.1.11: first caption child, then title. A hidden caption
        // does not name the table (§3.5.22 note).
        if let Some(caption) = first_rendered_child_element(forest, frame.id, "caption") {
            sources.push(Source::Hops(vec![caption]));
        }
        title_placed = push_title(&mut sources, &title);
    } else if name == "tr" || name == "td" || name == "th" {
        // HTML-AAM §4.1.12: title only at the root.
        title_placed = push_title(&mut sources, &title);
    } else if name == "img" {
        // HTML-AAM §4.1.10: alt is terminal even when empty; without an alt
        // attribute, title then the figure/figcaption rule.
        if let Some(alt) = attribute(node, "alt") {
            sources.push(Source::Terminal {
                value: alt.to_owned(),
                is_title: false,
            });
        } else {
            title_placed = push_title(&mut sources, &title);
            if let Some(figcaption) = figure_caption(forest, frame.id) {
                sources.push(Source::Hops(vec![figcaption]));
            }
        }
    } else if name == "area" {
        // HTML-AAM §4.1.14.
        if let Some(alt) = attribute(node, "alt") {
            sources.push(Source::Text {
                value: alt.to_owned(),
                is_title: false,
            });
        }
        title_placed = push_title(&mut sources, &title);
    }

    if contents_allowed(frame, node) {
        // §4.3.2 step 2.6/2.8, positioned before the step 2.9 tooltip.
        let position = sources
            .iter()
            .position(|source| matches!(source, Source::Text { is_title: true, .. }))
            .unwrap_or(sources.len());
        sources.insert(position, Source::Contents);
    }
    if !title_placed {
        push_title(&mut sources, &title);
    }
    sources
}

/// HTML-AAM §4.1.1-§4.1.3 and §4.1.7 pipelines for `input` elements.
fn input_pipeline(
    node: &SnapshotNode,
    input_kind: &str,
    labels: &[u32],
    has_labels: bool,
    title: Option<&str>,
    sources: &mut Vec<Source>,
    title_placed: &mut bool,
) {
    let push_labels = |sources: &mut Vec<Source>| {
        if has_labels {
            sources.push(Source::Hops(labels.to_vec()));
        }
    };
    let mut push_title = |sources: &mut Vec<Source>| {
        if let Some(title) = title {
            sources.push(Source::Text {
                value: title.to_owned(),
                is_title: true,
            });
            *title_placed = true;
        }
    };
    match input_kind {
        "button" | "submit" | "reset" => {
            // HTML-AAM §4.1.2. The implementation-defined default string
            // for valueless submit/reset buttons is not produced because
            // the snapshot carries no locale.
            push_labels(sources);
            if let Some(value) = attribute(node, "value") {
                sources.push(Source::Text {
                    value: value.to_owned(),
                    is_title: false,
                });
            }
            push_title(sources);
        }
        "image" => {
            // HTML-AAM §4.1.3. Non-empty alt only; the localized default
            // submit string is not produced.
            push_labels(sources);
            if let Some(alt) = attribute(node, "alt")
                && !flat(alt).is_empty()
            {
                sources.push(Source::Text {
                    value: alt.to_owned(),
                    is_title: false,
                });
            }
            push_title(sources);
        }
        kind if is_text_like_input(kind) => {
            // HTML-AAM §4.1.1: label, then title, then placeholder, then
            // aria-placeholder.
            push_labels(sources);
            push_title(sources);
            if let Some(placeholder) = attribute(node, "placeholder") {
                sources.push(Source::Text {
                    value: placeholder.to_owned(),
                    is_title: false,
                });
            }
            if let Some(aria_placeholder) = attribute(node, "aria-placeholder") {
                sources.push(Source::Text {
                    value: aria_placeholder.to_owned(),
                    is_title: false,
                });
            }
        }
        _ => {
            // HTML-AAM §4.1.7 "other form elements": label, then title.
            push_labels(sources);
            push_title(sources);
        }
    }
}

/// Whether an input type value is in the HTML-AAM §4.1.1 family. A missing,
/// empty, or invalid type is the Text state (WHATWG HTML §4.10.5.1.2), so
/// every value outside the known non-text states counts.
fn is_text_like_input(input_kind: &str) -> bool {
    !matches!(
        input_kind,
        "checkbox"
            | "radio"
            | "file"
            | "hidden"
            | "color"
            | "date"
            | "datetime-local"
            | "month"
            | "time"
            | "week"
            | "range"
            | "button"
            | "submit"
            | "reset"
            | "image"
    )
}

/// Whether the content step runs for this node. Inside a traversal it
/// always does (§4.3.2 step 2.6 "referenced by" and step 2.8). At the root
/// it depends on the role (WAI-ARIA 1.2 §5.2.8.5) and host overrides.
fn contents_allowed(frame: &Frame, node: &SnapshotNode) -> bool {
    if !matches!(frame.entry, Entry::Root) {
        return true;
    }
    // HTML-AAM §4.1.12: tr/td/th never use their subtree at the root, even
    // though the ARIA roles support name from content.
    if local_eq(node, "tr") || local_eq(node, "td") || local_eq(node, "th") {
        return false;
    }
    // Labelable controls never use their subtree at the root: inputs are
    // void, a textarea's contents are its value, and a select renders its
    // options rather than naming itself by them (HTML-AAM §4.1.1/§4.1.7).
    if local_eq(node, "input")
        || local_eq(node, "textarea")
        || local_eq(node, "select")
        || local_eq(node, "output")
        || local_eq(node, "meter")
        || local_eq(node, "progress")
        || local_eq(node, "img")
        || local_eq(node, "hr")
    {
        return false;
    }
    if local_eq(node, "label") {
        return true;
    }
    mapped_role(node).is_some_and(Role::allows_name_from_content)
}

/// `AccName` §4.3.2 step 2.3: the value of an embedded control.
fn control_value(forest: &Forest<'_>, id: u32, role: Role) -> String {
    let Some(node) = forest.node(id) else {
        return String::new();
    };
    match role {
        Role::Textbox | Role::Searchbox => {
            if local_eq(node, "textarea") {
                // The textarea initial value is its text content (WHATWG
                // HTML §4.10.11).
                return flat(&raw_text(forest, id));
            }
            if local_eq(node, "input") {
                return attribute(node, "value").map_or_else(String::new, flat);
            }
            // An ARIA textbox on a contenteditable host: the text is the
            // value (WPT `comp_embedded_control` span textbox).
            flat(&raw_text(forest, id))
        }
        Role::Slider | Role::SpinButton => {
            // §4.3.2 step 2.3.3: aria-valuetext, then aria-valuenow, then
            // the host language value.
            if let Some(valuetext) = attribute(node, "aria-valuetext")
                && !flat(valuetext).is_empty()
            {
                return flat(valuetext);
            }
            if let Some(valuenow) = attribute(node, "aria-valuenow")
                && !flat(valuenow).is_empty()
            {
                return flat(valuenow);
            }
            attribute(node, "value").map_or_else(String::new, flat)
        }
        Role::Combobox => {
            if local_eq(node, "input") {
                return attribute(node, "value").map_or_else(String::new, flat);
            }
            if let Some(chosen) = chosen_option_text(forest, id, true) {
                return chosen;
            }
            // An ARIA combobox on a non-input host without options: the
            // value is its text (WPT `comp_embedded_control` span combobox).
            flat(&raw_text(forest, id))
        }
        Role::Listbox => chosen_option_text(forest, id, false).unwrap_or_default(),
        _ => String::new(),
    }
}

/// Text of the chosen option descendants of a combobox or listbox, joined
/// with spaces. For single-select controls the first option is the default
/// when none is selected (WHATWG HTML §4.10.7).
fn chosen_option_text(forest: &Forest<'_>, id: u32, single: bool) -> Option<String> {
    let mut options = Vec::new();
    let mut pending: Vec<u32> = forest.child_ids(id).iter().rev().copied().collect();
    while let Some(current) = pending.pop() {
        let Some(node) = forest.node(current) else {
            continue;
        };
        if local_eq(node, "option") || has_role_token(node, "option") {
            options.push(current);
            continue;
        }
        for child in forest.child_ids(current).iter().rev() {
            pending.push(*child);
        }
    }
    if options.is_empty() {
        return None;
    }
    let selected: Vec<u32> = options
        .iter()
        .copied()
        .filter(|option| {
            forest.node(*option).is_some_and(|node| {
                attribute(node, "selected").is_some()
                    || attribute(node, "aria-selected")
                        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
            })
        })
        .collect();
    let chosen: Vec<u32> = if selected.is_empty() {
        if single {
            options.first().copied().into_iter().collect()
        } else {
            Vec::new()
        }
    } else if single {
        selected.first().copied().into_iter().collect()
    } else {
        selected
    };
    let mut parts = Vec::new();
    for option in chosen {
        let text = flat(&raw_text(forest, option));
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn has_role_token(node: &SnapshotNode, token: &str) -> bool {
    attribute(node, "role").is_some_and(|raw| {
        raw.split_ascii_whitespace()
            .any(|part| part.eq_ignore_ascii_case(token))
    })
}

/// First direct child element with the given local name that is rendered.
/// HTML-AAM §3.5.40 calls for the "first instance of a rendered child
/// `legend` element", and the §3.5.22 `caption` note makes a hidden caption
/// contribute no name, so hidden children are skipped.
fn first_rendered_child_element(forest: &Forest<'_>, id: u32, local: &str) -> Option<u32> {
    for child in forest.child_ids(id) {
        if let Some(node) = forest.node(*child)
            && !is_text(node)
            && local_eq(node, local)
            && !own_hidden(node)
        {
            return Some(*child);
        }
    }
    None
}

/// HTML-AAM §4.1.10: the `figcaption` of a parent `figure` when the figure
/// has no other non-whitespace content besides the image.
fn figure_caption(forest: &Forest<'_>, id: u32) -> Option<u32> {
    let figure = forest.parent_of(id)?;
    let figure_node = forest.node(figure)?;
    if !local_eq(figure_node, "figure") {
        return None;
    }
    let mut caption = None;
    for child in forest.child_ids(figure) {
        let Some(node) = forest.node(*child) else {
            continue;
        };
        if *child == id {
            continue;
        }
        if is_text(node) {
            if !node.text.trim().is_empty() {
                return None;
            }
            continue;
        }
        if local_eq(node, "figcaption") && caption.is_none() {
            caption = Some(*child);
            continue;
        }
        return None;
    }
    caption
}

/// Whether `node` is hidden by its own markup, per the `AccName` §4.3.2 step
/// 2.1 definition of hidden that a snapshot can answer.
fn own_hidden(node: &SnapshotNode) -> bool {
    // `hidden` is a boolean attribute (WHATWG HTML §3.2.6.5): presence hides,
    // so `hidden="false"` and `hidden="until-found"` are hidden too.
    if attribute(node, "hidden").is_some() {
        return true;
    }
    // HTML-AAM §3.5.18/§3.5.53: user agents MUST ignore `aria-hidden` on
    // `body` and `html`. The `hidden` attribute has no such exception.
    if local_eq(node, "html") || local_eq(node, "body") {
        return false;
    }
    // WAI-ARIA 1.2 §6.1: `aria-hidden` defaults to "undefined", which is not
    // hidden, so only the `true` token hides.
    attribute(node, "aria-hidden").is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

/// Whether `id` is hidden, counting hidden ancestors. `AccName` §4.3.2 step
/// 2.1 asks whether the node a relation references was hidden, and a hidden
/// ancestor hides the referenced node with it.
fn hidden_with_ancestors(forest: &Forest<'_>, id: u32) -> bool {
    let mut cursor = Some(id);
    while let Some(current) = cursor {
        let Some(node) = forest.node(current) else {
            return false;
        };
        if own_hidden(node) {
            return true;
        }
        cursor = node.parent;
    }
    false
}

/// Whether `id` is exposed as presentational, so it has no text alternative
/// (`AccName` §4.3.2 step 2.5).
fn exposes_presentational(forest: &Forest<'_>, id: u32) -> bool {
    let Some(node) = forest.node(id) else {
        return false;
    };
    if !explicit_presentational(node) && !inherited_presentational(forest, id) {
        return false;
    }
    // WAI-ARIA 1.2 §5.2.7.3 "Presentational Roles Conflict Resolution": the
    // element keeps its implicit role when it is focusable or carries a
    // global WAI-ARIA state or property.
    !is_focusable(node) && !has_global_aria(node)
}

/// The sources of a node exposed as presentational, or `None` when it is not
/// presentational.
///
/// `AccName` §4.3.2 step 2.5 gives a presentational node no host-language text
/// alternative, and WAI-ARIA 1.2 §5.2.7.3 removes the element (role and
/// properties) from the tree, so its `title` tooltip (step 2.9) is gone with
/// it. Its contents still contribute (steps 2.6/2.8: presentation "does not
/// affect the contents"). An HTML `img` is a single entity, so presentation on
/// it is equivalent to `aria-hidden="true"` and contributes nothing.
fn presentational_sources(forest: &Forest<'_>, id: u32) -> Option<Vec<Source>> {
    if !exposes_presentational(forest, id) {
        return None;
    }
    let node = forest.node(id)?;
    if local_eq(node, "img") {
        return Some(Vec::new());
    }
    Some(vec![Source::Contents])
}

/// Whether the node's `role` attribute resolves to `presentation` or `none`.
///
/// [`mapped_role`] already applies the token order (the first recognized
/// token wins, unknown tokens are skipped), so a `presentation`/`none` token
/// combined with no mapped role means presentation won.
fn explicit_presentational(node: &SnapshotNode) -> bool {
    let has_token = attribute(node, "role").is_some_and(|raw| {
        raw.split_ascii_whitespace().any(|token| {
            token.eq_ignore_ascii_case("presentation") || token.eq_ignore_ascii_case("none")
        })
    });
    has_token && mapped_role(node).is_none()
}

/// Whether a presentational ancestor passes its presentation down to `id`
/// (WAI-ARIA 1.2 §5.2.7.3). Inheritance follows the required-owned and
/// host-language labeling child relations only, and stops at an element with
/// an explicit non-presentational role.
fn inherited_presentational(forest: &Forest<'_>, id: u32) -> bool {
    let mut child = id;
    while let Some(parent) = forest.parent_of(child) {
        let Some(child_node) = forest.node(child) else {
            return false;
        };
        if attribute(child_node, "role").is_some()
            && (!explicit_presentational(child_node)
                || is_focusable(child_node)
                || has_global_aria(child_node))
        {
            // An explicit role of its own opts the child back into the tree.
            return false;
        }
        let Some(parent_node) = forest.node(parent) else {
            return false;
        };
        if !labeling_or_required_child(parent_node, child_node) {
            return false;
        }
        if explicit_presentational(parent_node) {
            return !is_focusable(parent_node) && !has_global_aria(parent_node);
        }
        child = parent;
    }
    false
}

/// Whether `child` is a required owned child, or a host-language labeling
/// element, of `parent` for the purposes of presentation inheritance.
/// WAI-ARIA 1.2 §5.2.7.3 names the list and table structure cases and the
/// host-language labeling elements; the same rule covers the other HTML
/// required-child relations.
fn labeling_or_required_child(parent: &SnapshotNode, child: &SnapshotNode) -> bool {
    let parent_name = parent.local_name.to_ascii_lowercase();
    let child_name = child.local_name.to_ascii_lowercase();
    match parent_name.as_str() {
        "table" => matches!(
            child_name.as_str(),
            "caption" | "colgroup" | "col" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th"
        ),
        "thead" | "tbody" | "tfoot" => matches!(child_name.as_str(), "tr" | "td" | "th"),
        "tr" => matches!(child_name.as_str(), "td" | "th"),
        "ul" | "ol" | "menu" | "dir" => child_name == "li",
        "dl" => matches!(child_name.as_str(), "dt" | "dd"),
        "select" => matches!(child_name.as_str(), "option" | "optgroup"),
        "optgroup" => child_name == "option",
        "figure" => child_name == "figcaption",
        "fieldset" => child_name == "legend",
        "details" => child_name == "summary",
        _ => false,
    }
}

/// Whether the element carries a global WAI-ARIA state or property. Every
/// `aria-*` attribute is global (WAI-ARIA 1.2 §6.1).
fn has_global_aria(node: &SnapshotNode) -> bool {
    node.attributes
        .iter()
        .any(|attribute| attribute.name.to_ascii_lowercase().starts_with("aria-"))
}

/// Whether the element is focusable, per the focusable area list of WHATWG
/// HTML §6.4 and the WAI-ARIA 1.2 definition of focusable (a valid `tabindex`,
/// including a negative value, counts).
fn is_focusable(node: &SnapshotNode) -> bool {
    if attribute(node, "disabled").is_some() {
        return false;
    }
    if attribute(node, "tabindex").is_some_and(|value| value.trim().parse::<i32>().is_ok()) {
        return true;
    }
    if attribute(node, "contenteditable").is_some_and(|value| !value.eq_ignore_ascii_case("false"))
    {
        return true;
    }
    match node.local_name.to_ascii_lowercase().as_str() {
        "a" | "area" => attribute(node, "href").is_some(),
        "button" | "select" | "textarea" | "iframe" | "summary" => true,
        "input" => !attribute(node, "type").is_some_and(|kind| kind.eq_ignore_ascii_case("hidden")),
        "audio" | "video" => attribute(node, "controls").is_some(),
        _ => false,
    }
}

/// Concatenate descendant text for embedded control values. Values are form
/// data, not rendered content, so hiddenness does not apply.
fn raw_text(forest: &Forest<'_>, id: u32) -> String {
    let mut raw = String::new();
    let mut pending = vec![id];
    while let Some(current) = pending.pop() {
        let Some(node) = forest.node(current) else {
            continue;
        };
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

impl Frame {
    fn fresh(id: u32, entry: Entry) -> Self {
        Self {
            id,
            entry,
            stage: Stage::Enter,
            saved: Saved {
                reference: false,
                include_hidden: false,
                exclusion: None,
            },
            targets: Vec::new(),
            index: 0,
            join_space: false,
            accum: String::new(),
            incoming: None,
            sources: Vec::new(),
            source_index: 0,
            title_consumed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{accessible_description, accessible_name};
    use crate::snapshot::Forest;
    use crate::{Attribute, Snapshot, SnapshotNode, accessibility_tree};

    fn attribute(name: &str, value: &str) -> Attribute {
        Attribute {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn element(
        id: u32,
        parent: Option<u32>,
        local_name: &str,
        attributes: &[(&str, &str)],
    ) -> SnapshotNode {
        SnapshotNode {
            id,
            parent,
            local_name: local_name.to_owned(),
            attributes: attributes
                .iter()
                .map(|(name, value)| attribute(name, value))
                .collect(),
            text: String::new(),
        }
    }

    fn text(id: u32, parent: u32, value: &str) -> SnapshotNode {
        SnapshotNode {
            id,
            parent: Some(parent),
            local_name: "#text".to_owned(),
            attributes: Vec::new(),
            text: value.to_owned(),
        }
    }

    fn tree_of(nodes: Vec<SnapshotNode>) -> Vec<crate::AccessibleNode> {
        let snapshot = Snapshot::new(nodes);
        assert!(snapshot.is_ok(), "test snapshots are valid by construction");
        match snapshot {
            Ok(snapshot) => accessibility_tree(&snapshot),
            Err(_) => Vec::new(),
        }
    }

    /// Name computed by `AccName` §4.3.2 for `id`, bypassing the tree builder
    /// so hidden roots and unreachable nodes can be exercised directly.
    fn name_of(nodes: Vec<SnapshotNode>, id: u32) -> String {
        let snapshot = Snapshot::new(nodes);
        assert!(snapshot.is_ok(), "test snapshots are valid by construction");
        match snapshot {
            Ok(snapshot) => {
                let forest = Forest::index(&snapshot);
                accessible_name(&forest, id).text
            }
            Err(_) => String::new(),
        }
    }

    fn description_of(nodes: Vec<SnapshotNode>, id: u32) -> String {
        let snapshot = Snapshot::new(nodes);
        assert!(snapshot.is_ok(), "test snapshots are valid by construction");
        match snapshot {
            Ok(snapshot) => {
                let forest = Forest::index(&snapshot);
                accessible_description(&forest, id, false)
            }
            Err(_) => String::new(),
        }
    }

    fn find(tree: &[crate::AccessibleNode], id: u32) -> Option<&crate::AccessibleNode> {
        let mut pending: Vec<&crate::AccessibleNode> = tree.iter().collect();
        while let Some(node) = pending.pop() {
            if node.id == id {
                return Some(node);
            }
            for child in &node.children {
                pending.push(child);
            }
        }
        None
    }

    // --- `hidden` and `aria-hidden` (AccName §4.3.2 step 2.1) ---

    #[test]
    fn hidden_attribute_hides_for_every_value() {
        // WHATWG HTML §3.2.6.5: `hidden` is a boolean attribute, so presence
        // hides; `hidden="until-found"` is still out of the tree.
        for value in ["", "false", "until-found", "true"] {
            let tree = tree_of(vec![
                element(1, None, "button", &[("hidden", value)]),
                text(2, 1, "gone"),
            ]);
            assert!(tree.is_empty(), "hidden={value:?}");
        }
    }

    #[test]
    fn aria_hidden_hides_only_on_the_true_token() {
        // WAI-ARIA 1.2 §6.1: the `aria-hidden` default is "undefined", so
        // values other than `true` do not hide.
        for (value, hidden) in [
            ("true", true),
            ("TRUE", true),
            ("false", false),
            ("", false),
            ("yes", false),
        ] {
            let tree = tree_of(vec![
                element(1, None, "button", &[("aria-hidden", value)]),
                text(2, 1, "label"),
            ]);
            assert_eq!(tree.is_empty(), hidden, "aria-hidden={value:?}");
        }
    }

    #[test]
    fn hidden_false_value_still_leaves_name_from_content() {
        let nodes = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "span", &[("hidden", "false")]),
            text(3, 2, "gone"),
            text(4, 1, "Go"),
        ];
        assert_eq!(name_of(nodes, 1), "Go");
    }

    #[test]
    fn aria_hidden_is_ignored_on_body_and_html_references() {
        // HTML-AAM §3.5.18/§3.5.53: user agents MUST ignore `aria-hidden` on
        // `body` and `html`, so neither is a hidden reference root and the
        // traversal must not widen to individually hidden descendants.
        let body = vec![
            element(1, None, "html", &[]),
            element(2, Some(1), "body", &[("id", "b"), ("aria-hidden", "true")]),
            text(3, 2, "shown "),
            element(4, Some(2), "span", &[("aria-hidden", "true")]),
            text(5, 4, "secret"),
            element(6, None, "button", &[("aria-labelledby", "b")]),
        ];
        assert_eq!(name_of(body, 6), "shown");
        let html = vec![
            element(1, None, "html", &[("id", "h"), ("aria-hidden", "true")]),
            element(2, Some(1), "body", &[]),
            text(3, 2, "shown "),
            element(4, Some(2), "span", &[("aria-hidden", "true")]),
            text(5, 4, "secret"),
            element(6, None, "button", &[("aria-labelledby", "h")]),
        ];
        assert_eq!(name_of(html, 6), "shown");
        // Control: any other hidden reference root does include its whole
        // subtree (§4.3.2 step 2.1 clause 1).
        let div = vec![
            element(1, None, "div", &[("id", "d"), ("aria-hidden", "true")]),
            text(2, 1, "shown "),
            element(3, Some(1), "span", &[("aria-hidden", "true")]),
            text(4, 3, "secret"),
            element(5, None, "button", &[("aria-labelledby", "d")]),
        ];
        assert_eq!(name_of(div, 5), "shown secret");
    }

    #[test]
    fn hidden_reference_root_includes_its_hidden_subtree() {
        // AccName §4.3.2 step 2.1 example 1.
        let nodes = vec![
            element(1, None, "button", &[("aria-labelledby", "el2")]),
            element(2, None, "span", &[("id", "el2"), ("hidden", "")]),
            element(
                3,
                Some(2),
                "span",
                &[("id", "el3"), ("aria-hidden", "true")],
            ),
            text(4, 3, "hello"),
        ];
        assert_eq!(name_of(nodes, 1), "hello");
    }

    #[test]
    fn visible_reference_root_excludes_hidden_descendants() {
        // AccName §4.3.2 step 2.1 example 2.
        let nodes = vec![
            element(1, None, "button", &[("aria-labelledby", "el2")]),
            element(2, None, "span", &[("id", "el2")]),
            element(3, Some(2), "span", &[("aria-hidden", "true")]),
            text(4, 3, "hello"),
        ];
        assert_eq!(name_of(nodes, 1), String::new());
    }

    #[test]
    fn reference_root_hidden_by_an_ancestor_includes_its_subtree() {
        // The referenced node is hidden because a subtree above it is hidden;
        // §4.3.2 step 2.1 still applies the whole-subtree rule.
        let nodes = vec![
            element(1, None, "button", &[("aria-labelledby", "inner")]),
            element(2, None, "div", &[("aria-hidden", "true")]),
            element(3, Some(2), "span", &[("id", "inner")]),
            element(4, Some(3), "span", &[("aria-hidden", "true")]),
            text(5, 4, "deep"),
        ];
        assert_eq!(name_of(nodes, 1), "deep");
    }

    #[test]
    fn hidden_host_label_still_names_its_control() {
        // AccName §4.3.2 step 2.1 clause 2: a hidden host-language traversal
        // root is used.
        let nodes = vec![
            element(1, None, "label", &[("for", "x"), ("hidden", "")]),
            text(2, 1, "Name"),
            element(3, None, "input", &[("id", "x"), ("type", "text")]),
        ];
        assert_eq!(name_of(nodes, 3), "Name");
    }

    #[test]
    fn hidden_legend_and_caption_do_not_name_their_owners() {
        // HTML-AAM §3.5.40 and §3.5.22 notes.
        let fieldset = vec![
            element(1, None, "fieldset", &[]),
            element(2, Some(1), "legend", &[("hidden", "")]),
            text(3, 2, "secret legend"),
        ];
        assert_eq!(name_of(fieldset, 1), String::new());
        let table = vec![
            element(1, None, "table", &[]),
            element(2, Some(1), "caption", &[("aria-hidden", "true")]),
            text(3, 2, "secret caption"),
        ];
        assert_eq!(name_of(table, 1), String::new());
        // The first rendered legend still names the fieldset.
        let two_legends = vec![
            element(1, None, "fieldset", &[]),
            element(2, Some(1), "legend", &[("hidden", "")]),
            text(3, 2, "hidden legend"),
            element(4, Some(1), "legend", &[]),
            text(5, 4, "shown legend"),
        ];
        assert_eq!(name_of(two_legends, 1), "shown legend");
    }

    #[test]
    fn describedby_hidden_root_includes_hidden_descendants() {
        let nodes = vec![
            element(1, None, "button", &[("aria-describedby", "hint")]),
            text(2, 1, "Save"),
            element(3, None, "div", &[("id", "hint"), ("hidden", "")]),
            element(4, Some(3), "span", &[("aria-hidden", "true")]),
            text(5, 4, "secret hint"),
        ];
        assert_eq!(description_of(nodes, 1), "secret hint");
    }

    #[test]
    fn hidden_reference_inside_content_recursion_is_included() {
        // A hidden reference followed while naming another node's content.
        let nodes = vec![
            element(1, None, "h3", &[]),
            text(2, 1, "heading "),
            element(3, Some(1), "span", &[("aria-labelledby", "t")]),
            text(4, 3, "ignored"),
            element(5, None, "span", &[("id", "t"), ("hidden", "")]),
            text(6, 5, "image"),
        ];
        assert_eq!(name_of(nodes, 1), "heading image");
    }

    // --- Presentational roles (AccName §4.3.2 step 2.5) ---

    #[test]
    fn presentational_img_contributes_no_text_alternative() {
        // WAI-ARIA 1.2 §5.2.7.3: `presentation`/`none` on an HTML `img` is
        // equivalent to `aria-hidden="true"`, so neither `alt` nor `title`
        // contributes, while the surrounding contents do.
        for role in ["presentation", "none"] {
            let nodes = vec![
                element(1, None, "button", &[]),
                element(2, Some(1), "img", &[("role", role), ("alt", "Save")]),
                text(3, 1, "Go"),
            ];
            assert_eq!(name_of(nodes, 1), "Go", "role={role}");
        }
        let titled = vec![
            element(1, None, "button", &[]),
            element(
                2,
                Some(1),
                "img",
                &[("role", "presentation"), ("title", "Tip")],
            ),
        ];
        assert_eq!(name_of(titled, 1), String::new());
    }

    #[test]
    fn presentational_element_keeps_its_contents() {
        // "It does not affect the contents": text still names the owner.
        let nodes = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "span", &[("role", "presentation")]),
            text(3, 2, "Go"),
        ];
        assert_eq!(name_of(nodes, 1), "Go");
        // The element's own tooltip goes away with its role.
        let tooltip = vec![
            element(1, None, "button", &[]),
            element(
                2,
                Some(1),
                "span",
                &[("role", "presentation"), ("title", "Tip")],
            ),
        ];
        assert_eq!(name_of(tooltip, 1), String::new());
        // At the root, `presentation` has the "name from: prohibited"
        // characteristic (WAI-ARIA 1.2 §5.2.7.3), so it has no name.
        let root = vec![
            element(1, None, "h1", &[("role", "presentation")]),
            text(2, 1, "Sample Content"),
        ];
        assert_eq!(name_of(root, 1), String::new());
    }

    #[test]
    fn presentational_role_is_ignored_for_global_aria() {
        // WAI-ARIA 1.2 §5.2.7.3 conflict resolution: a global `aria-*`
        // attribute makes the presentational role be ignored.
        let nodes = vec![
            element(1, None, "button", &[]),
            element(
                2,
                Some(1),
                "img",
                &[("role", "presentation"), ("aria-label", "Save")],
            ),
        ];
        assert_eq!(name_of(nodes, 1), "Save");
    }

    #[test]
    fn presentational_role_is_ignored_for_focusable_elements() {
        // A focusable element keeps its implicit role, so its host-language
        // alternative is used again.
        let tabindex = vec![
            element(1, None, "button", &[]),
            element(
                2,
                Some(1),
                "img",
                &[("role", "presentation"), ("tabindex", "0"), ("alt", "Save")],
            ),
        ];
        assert_eq!(name_of(tabindex, 1), "Save");
        let anchor = vec![
            element(1, None, "button", &[]),
            element(
                2,
                Some(1),
                "a",
                &[("role", "presentation"), ("href", "#"), ("title", "Tip")],
            ),
        ];
        assert_eq!(name_of(anchor, 1), "Tip");
    }

    #[test]
    fn presentational_inheritance_reaches_required_children() {
        // WAI-ARIA 1.2 §5.2.7.3: presentation applies to required owned
        // children, so a presentational list item exposes no tooltip.
        let inherited = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "ul", &[("role", "presentation")]),
            element(3, Some(2), "li", &[("title", "Tip")]),
        ];
        assert_eq!(name_of(inherited, 1), String::new());
        let control = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "ul", &[]),
            element(3, Some(2), "li", &[("title", "Tip")]),
        ];
        assert_eq!(name_of(control, 1), "Tip");
        // An explicit non-presentational role opts the child back in.
        let explicit = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "ul", &[("role", "presentation")]),
            element(3, Some(2), "li", &[("role", "listitem"), ("title", "Tip")]),
        ];
        assert_eq!(name_of(explicit, 1), "Tip");
    }

    #[test]
    fn presentational_inheritance_reaches_table_structure() {
        let nodes = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "table", &[("role", "presentation")]),
            element(3, Some(2), "tbody", &[]),
            element(4, Some(3), "tr", &[]),
            element(5, Some(4), "td", &[("title", "Tip")]),
        ];
        assert_eq!(name_of(nodes, 1), String::new());
    }

    #[test]
    fn presentational_inheritance_needs_a_required_child_relation() {
        // A plain container is not a required-owned relation: only its own
        // semantics are removed.
        let nodes = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "div", &[("role", "presentation")]),
            element(3, Some(2), "span", &[("title", "Tip")]),
        ];
        assert_eq!(name_of(nodes, 1), "Tip");
    }

    #[test]
    fn presentational_inheritance_stops_at_a_focusable_parent() {
        let nodes = vec![
            element(1, None, "button", &[]),
            element(
                2,
                Some(1),
                "ul",
                &[("role", "presentation"), ("tabindex", "0")],
            ),
            element(3, Some(2), "li", &[("title", "Tip")]),
        ];
        assert_eq!(name_of(nodes, 1), "Tip");
    }

    #[test]
    fn presentational_wrapper_flattens_in_the_tree() {
        // The tree still keeps the contents, and the image inside a
        // presentational wrapper keeps its own name.
        let tree = tree_of(vec![
            element(1, None, "div", &[("role", "presentation")]),
            element(
                2,
                Some(1),
                "img",
                &[("role", "presentation"), ("alt", "decorative")],
            ),
        ]);
        assert!(tree.is_empty(), "tree: {tree:?}");
        let kept = tree_of(vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "span", &[("role", "presentation")]),
            text(3, 2, "Go"),
        ]);
        assert_eq!(kept.len(), 1);
        assert_eq!(
            find(&kept, 1).map(|node| node.name.as_str()),
            Some("Go"),
            "tree: {kept:?}"
        );
    }
}
