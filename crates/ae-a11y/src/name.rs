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
//!    value, not its `aria-label` (step 2.4.1 exception). Textboxes return
//!    their value (step 2.3.1); comboboxes and listboxes return the text
//!    alternative of the chosen option, which is itself a full §4.3.2
//!    computation (step 2.3.2). A native drop-down `select` defaults its
//!    selection to the first option when none has `selected` (WHATWG HTML
//!    §4.10.7); an ARIA combobox or list box has no such default, so an
//!    unselected one contributes nothing; ranges return `aria-valuetext`,
//!    `aria-valuenow`, then the host-language value, including the
//!    WHATWG HTML §4.10.5.7 default of a `range` input that has no `value`
//!    attribute (step 2.3.3). A checkbox or radio is not a value control: as
//!    the direct target of a `label`/`aria-labelledby` hop it contributes its
//!    accessible name, and embedded in a label's subtree it contributes only
//!    its subtree text (its `value` attribute is form data, never a naming
//!    source). The control a `label` labels never contributes to that label's
//!    own traversal, which implements the HTML-AAM §4.1.1/§4.1.4
//!    encapsulation exclusions.
//! 4. Step 2.4 `AriaLabel`.
//! 5. Step 2.5 "Host Language Label": HTML-AAM §4.1 per-element sources in
//!    order — associated `label` elements, `fieldset`/`legend`,
//!    `table`/`caption`, `img`/`alt`, button-input `value`, `title`,
//!    `placeholder` — then step 2.6/2.8 "Name From Content" and the step 2.9
//!    tooltip where the host language places it.
//!
//! Loop protection: every node entered through a reference, host-element hop,
//! or content descent is consulted only once per computation (§4.3.2 step
//! 2.6 note: "each node in the subtree is consulted only once"). A node first
//! reached as an `aria-labelledby` target is therefore skipped when content
//! descent reaches it later in the same computation (WPT
//! `comp_name_from_content` "two nested links referencing image using
//! aria-labelledby"). Content descent alone cannot cycle because the snapshot
//! is a tree. The same note also stops a later IDREF from re-collecting a node
//! whose subtree text the computation already walked; the referencing node
//! then falls through to its own content as the next step requires. Step
//! 2.3.2's nested "text alternative of the chosen option" computation shares
//! one expansion stack with its caller, so an option whose `aria-labelledby`
//! reaches back into the control being expanded stops at the repeated control
//! instead of recursing.

use crate::role::{Role, in_svg_context, mapped_role, role_in_context};
use crate::snapshot::{Forest, SnapshotNode, attribute, flat, is_hidden, is_text, local_eq};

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

struct Walk<'a> {
    /// Nodes already entered through a reference or host-element hop.
    hop_visited: Vec<u32>,
    /// Every node already consulted in this computation.
    consulted: Vec<u32>,
    /// Ids of embedded controls whose value is being expanded right now
    /// (§4.3.2 step 2.3.2). Shared with the nested text alternative
    /// computation of a chosen option so a reference that escapes the option
    /// subtree cannot recurse back into the control.
    expanding: &'a mut Vec<u32>,
    /// Inside an `aria-labelledby`/`aria-describedby` traversal.
    reference: bool,
    /// The directly-referenced node was hidden; include its whole subtree.
    include_hidden: bool,
    /// The control of the label whose subtree is being traversed.
    exclusion: Option<u32>,
    /// `aria-actions` targets excluded from the host's name-from-content.
    action_targets: Vec<u32>,
    /// Root is a heading; nested heading descendants are skipped in content.
    heading_root: bool,
    /// `aria-owns` target -> owner pairs in source order.
    reparented: Vec<(u32, u32)>,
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
    let mut expanding = Vec::new();
    run(forest, id, Entry::Root, false, &mut expanding)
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
            let mut expanding = Vec::new();
            for target in targets {
                let outcome = run(forest, target, Entry::Reference, true, &mut expanding);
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

fn run(
    forest: &Forest<'_>,
    id: u32,
    entry: Entry,
    reference: bool,
    expanding: &mut Vec<u32>,
) -> Outcome {
    let action_targets = forest
        .node(id)
        .and_then(|node| attribute(node, "aria-actions"))
        .map(|raw| {
            raw.split_ascii_whitespace()
                .filter_map(|token| forest.element_id(token))
                .collect()
        })
        .unwrap_or_default();
    let heading_root =
        role_in_context(forest, id).is_some_and(|role| matches!(role, Role::Heading { .. }));
    let reparented = resolve_reparented(forest);
    let mut walk = Walk {
        hop_visited: Vec::new(),
        consulted: Vec::new(),
        expanding,
        reference,
        include_hidden: false,
        exclusion: None,
        action_targets,
        heading_root,
        reparented,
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
    walk: &mut Walk<'_>,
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
    let hidden = is_hidden(node);
    let hop = matches!(frame.entry, Entry::Reference | Entry::HostElement);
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
    if !matches!(frame.entry, Entry::Root) {
        // §4.3.2 step 2.6 note: "each node in the subtree is consulted only
        // once". A node first reached through a reference is not consulted
        // again when content descent reaches it later in the same
        // computation (WPT `comp_name_from_content` "heading with two nested
        // links referencing image using aria-labelledby"). The root is always
        // consulted because self-references start from it (§4.3.2 step 2.2
        // example 5).
        if walk.consulted.contains(&frame.id) {
            finish(walk, frames, out, &frame, String::new());
            return;
        }
        walk.consulted.push(frame.id);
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
    if matches!(frame.entry, Entry::Root) && mapped_role(node).is_some_and(Role::prohibits_naming) {
        finish(walk, frames, out, &frame, String::new());
        return;
    }
    if matches!(frame.entry, Entry::Content) {
        // §4.3.2 step 2.6 note: the subtree of this node is being consulted,
        // so a later IDREF to it is not followed.
        walk.consulted.push(frame.id);
        if walk.exclusion == Some(frame.id) {
            finish(walk, frames, out, &frame, String::new());
            return;
        }
        // ARIA `aria-actions`: listed direct targets are excluded from the
        // host's name-from-content.
        if walk.action_targets.contains(&frame.id) {
            finish(walk, frames, out, &frame, String::new());
            return;
        }
        // HTML-AAM invalid heading nesting: a heading's content does not
        // include a descendant heading's content.
        if walk.heading_root
            && role_in_context(forest, frame.id)
                .is_some_and(|role| matches!(role, Role::Heading { .. }))
        {
            finish(walk, frames, out, &frame, String::new());
            return;
        }
        if frame.id != walk.root
            && let Some(role) = role_in_context(forest, frame.id)
            && role.is_embedded_value_control()
        {
            // §4.3.2 step 2.3/2.4.1: an embedded control contributes its
            // value; its aria-label is ignored during content recursion.
            if walk.expanding.contains(&frame.id) {
                // Step 2.3.2 nested recursion re-entered this control.
                finish(walk, frames, out, &frame, String::new());
                return;
            }
            walk.expanding.push(frame.id);
            let value = control_value(forest, frame.id, role, walk.expanding);
            walk.expanding.pop();
            finish(walk, frames, out, &frame, value);
            return;
        }
    }
    if !walk.reference
        && let Some(raw) = attribute(node, "aria-labelledby")
    {
        // §4.3.2 step 2.2: "at least one valid IDREF"; step 2.6 note: a
        // reference to a node whose text was already collected is not
        // followed a second time.
        let targets: Vec<u32> = labelled_ids(forest, raw)
            .into_iter()
            .filter(|target| !walk.consulted.contains(target))
            .collect();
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
    walk: &mut Walk<'_>,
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
    walk: &mut Walk<'_>,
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
                frame.targets = content_children(forest, frame.id, walk);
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
    walk: &mut Walk<'_>,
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
    // A content result is a result even when it is only whitespace: the
    // whitespace is a boundary between siblings' text alternatives and the
    // flat normalization runs once at the end of the whole computation
    // (§4.3.1; WPT `comp_text_node` "with deeply nested space"). Hops and
    // references, in contrast, are empty when their flat result is empty
    // (§4.3.2 step 2.2 fallthrough).
    let collected = if matches!(frame.stage, Stage::Contents) && !frames.is_empty() {
        !text.is_empty()
    } else {
        !flat(&text).is_empty()
    };
    if collected {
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
    walk: &mut Walk<'_>,
    frames: &mut Vec<Frame>,
    out: &mut Out,
    mut frame: Frame,
) {
    frame.targets = content_children(forest, frame.id, walk);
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

fn finish(walk: &mut Walk<'_>, frames: &mut [Frame], out: &mut Out, frame: &Frame, value: String) {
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
#[allow(clippy::too_many_lines)]
fn host_pipeline(forest: &Forest<'_>, frame: &Frame) -> Vec<Source> {
    let Some(node) = forest.node(frame.id) else {
        return Vec::new();
    };
    let mut sources = Vec::new();
    let labels = forest.labels_for(frame.id);
    let has_labels = !labels.is_empty();
    let title = attribute(node, "title").map(str::to_owned);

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
        // HTML-AAM §4.1.5: first legend child, then title. A hidden legend
        // does not name the fieldset; the next visible legend is used.
        if let Some(legend) = first_visible_child_element(forest, frame.id, "legend") {
            sources.push(Source::Hops(vec![legend]));
        }
        title_placed = push_title(&mut sources, &title);
    } else if name == "table" {
        // HTML-AAM §4.1.11: first caption child, then title. A hidden caption
        // does not name the table.
        if let Some(caption) = first_visible_child_element(forest, frame.id, "caption") {
            sources.push(Source::Hops(vec![caption]));
        }
        title_placed = push_title(&mut sources, &title);
    } else if name == "optgroup" {
        // HTML-AAM `el-optgroup`: the first element child `legend` names the
        // group, otherwise its `label` attribute.
        if let Some(first) = first_element_child(forest, frame.id)
            && forest
                .node(first)
                .is_some_and(|node| local_eq(node, "legend"))
        {
            sources.push(Source::Text {
                value: raw_text(forest, first),
                is_title: false,
            });
        } else if let Some(label) = attribute(node, "label") {
            sources.push(Source::Text {
                value: label.to_owned(),
                is_title: false,
            });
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

    // SVG-AAM §8.1: the first `title` child element, then `xlink:title`.
    if in_svg_context(forest, frame.id) {
        if let Some(title_element) = first_child_element(forest, frame.id, "title") {
            let value = raw_text(forest, title_element);
            if !flat(&value).is_empty() {
                sources.push(Source::Text {
                    value,
                    is_title: false,
                });
            }
        }
        if let Some(xlink_title) = attribute(node, "xlink:title") {
            sources.push(Source::Text {
                value: xlink_title.to_owned(),
                is_title: false,
            });
        }
    }

    // Tentative ARIA "name from heading": article, alertdialog and dialog
    // compute a name from their first heading descendant when no author
    // source named them (WPT `comp_name_from_heading.tentative.html`).
    let role = role_in_context(forest, frame.id).or_else(|| mapped_role(node));
    if role.is_some_and(|role| matches!(role, Role::AlertDialog | Role::Article | Role::Dialog))
        && let Some(heading) = first_heading_descendant(forest, frame.id)
    {
        sources.push(Source::Hops(vec![heading]));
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
fn control_value(forest: &Forest<'_>, id: u32, role: Role, expanding: &mut Vec<u32>) -> String {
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
            if let Some(value) = attribute(node, "value") {
                return flat(value);
            }
            // WHATWG HTML §4.10.5.7: a `range` input without a `value`
            // attribute is not valueless; its value is the midpoint of the
            // range, snapped to the allowed step.
            default_range_value(node)
        }
        Role::Combobox => {
            if local_eq(node, "input") {
                return attribute(node, "value").map_or_else(String::new, flat);
            }
            let options = option_descendants(forest, id);
            if options.is_empty() {
                // A `select` renders its options, so its own subtree text is
                // never the value. An ARIA combobox on a non-input host
                // without options exposes its text as the value (WPT
                // `comp_embedded_control` span/div combobox cases).
                if local_eq(node, "select") {
                    return String::new();
                }
                return flat(&raw_text(forest, id));
            }
            // A native drop-down `select` selects its first option when none
            // is marked `selected` (WHATWG HTML §4.10.7). An ARIA combobox has
            // no such default: only an option with `aria-selected="true"` is
            // chosen, so no selection contributes nothing.
            let single = local_eq(node, "select");
            chosen_option_text(forest, &options, single, expanding).unwrap_or_default()
        }
        Role::Listbox => {
            let options = option_descendants(forest, id);
            chosen_option_text(forest, &options, false, expanding).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// Option descendants of a combobox or listbox in tree order.
fn option_descendants(forest: &Forest<'_>, id: u32) -> Vec<u32> {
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
    options
}

/// Text alternative of the chosen option descendants of a combobox or
/// listbox, joined with spaces (§4.3.2 step 2.3.2). For single-select controls
/// the first option is the default when none is selected (WHATWG HTML
/// §4.10.7); a list box with no selected option has no chosen option.
fn chosen_option_text(
    forest: &Forest<'_>,
    options: &[u32],
    single: bool,
    expanding: &mut Vec<u32>,
) -> Option<String> {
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
        // §4.3.2 step 2.3.2 returns the option's text alternative, not its
        // concatenated subtree text: the option may carry `aria-label`, a
        // `title`, or hidden descendants. The nested computation shares the
        // expansion stack so a reference that leaves the option subtree
        // cannot recurse back into the control being expanded.
        let text = run(forest, option, Entry::Root, false, expanding).text;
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

/// Whether an element carries the boolean `hidden` host-language attribute.
fn has_hidden_attribute(node: &SnapshotNode) -> bool {
    node.attributes
        .iter()
        .any(|attribute| attribute.name.eq_ignore_ascii_case("hidden"))
}

/// Whether this node or an ancestor is hidden by host-language `hidden`.
fn has_hidden_ancestor(forest: &Forest<'_>, id: u32) -> bool {
    let mut cursor = Some(id);
    while let Some(current) = cursor {
        if forest.node(current).is_some_and(has_hidden_attribute) {
            return true;
        }
        cursor = forest.parent_of(current);
    }
    false
}

/// Whether this node or an ancestor is excluded by `hidden`/`aria-hidden`.
fn subtree_hidden(forest: &Forest<'_>, id: u32) -> bool {
    let mut cursor = Some(id);
    while let Some(current) = cursor {
        if forest.node(current).is_some_and(is_hidden) {
            return true;
        }
        cursor = forest.parent_of(current);
    }
    false
}

fn is_ancestor_id(forest: &Forest<'_>, candidate: u32, node: u32) -> bool {
    let mut cursor = forest.parent_of(node);
    while let Some(current) = cursor {
        if current == candidate {
            return true;
        }
        cursor = forest.parent_of(current);
    }
    false
}

/// Resolve visible `aria-owns` edges in document order.
fn resolve_reparented(forest: &Forest<'_>) -> Vec<(u32, u32)> {
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    for owner in &forest.order {
        let Some(owner_node) = forest.node(*owner) else {
            continue;
        };
        if subtree_hidden(forest, *owner) {
            continue;
        }
        let Some(raw) = attribute(owner_node, "aria-owns") else {
            continue;
        };
        for token in raw.split_ascii_whitespace() {
            let Some(target) = forest.element_id(token) else {
                continue;
            };
            if target == *owner
                || pairs.iter().any(|(existing, _)| *existing == target)
                || is_ancestor_id(forest, target, *owner)
            {
                continue;
            }
            let Some(target_node) = forest.node(target) else {
                continue;
            };
            if is_hidden(target_node) || has_hidden_ancestor(forest, target) {
                continue;
            }
            // Prevent ownership cycles by walking the existing owner chain.
            let mut cursor = Some(*owner);
            let mut cycle = false;
            while let Some(current) = cursor {
                if current == target {
                    cycle = true;
                    break;
                }
                cursor = pairs
                    .iter()
                    .find(|(existing, _)| *existing == current)
                    .map(|(_, pair_owner)| *pair_owner);
            }
            if cycle {
                continue;
            }
            pairs.push((target, *owner));
        }
    }
    pairs
}

/// Ordered content children of `id`, including `aria-owns` targets and
/// excluding descendants relocated to another owner.
fn content_children(forest: &Forest<'_>, id: u32, walk: &Walk<'_>) -> Vec<u32> {
    let mut children: Vec<u32> = Vec::new();
    for child in forest.child_ids(id) {
        let reparented_elsewhere = walk
            .reparented
            .iter()
            .any(|(target, owner)| target == child && *owner != id);
        if !reparented_elsewhere {
            children.push(*child);
        }
    }
    for (target, owner) in &walk.reparented {
        if *owner == id && !children.contains(target) {
            children.push(*target);
        }
    }
    children
}

/// First visible heading descendant of `id` in tree order.
fn first_heading_descendant(forest: &Forest<'_>, id: u32) -> Option<u32> {
    let mut stack: Vec<u32> = forest.child_ids(id).iter().rev().copied().collect();
    while let Some(current) = stack.pop() {
        let Some(node) = forest.node(current) else {
            continue;
        };
        if is_hidden(node) {
            continue;
        }
        if role_in_context(forest, current).is_some_and(|role| matches!(role, Role::Heading { .. }))
        {
            return Some(current);
        }
        for child in forest.child_ids(current).iter().rev() {
            stack.push(*child);
        }
    }
    None
}

/// First direct child element with the given local name.
fn first_child_element(forest: &Forest<'_>, id: u32, local: &str) -> Option<u32> {
    for child in forest.child_ids(id) {
        if let Some(node) = forest.node(*child)
            && !is_text(node)
            && local_eq(node, local)
        {
            return Some(*child);
        }
    }
    None
}

/// First visible direct child element with the given local name.
fn first_visible_child_element(forest: &Forest<'_>, id: u32, local: &str) -> Option<u32> {
    for child in forest.child_ids(id) {
        if let Some(node) = forest.node(*child)
            && !is_text(node)
            && local_eq(node, local)
            && !is_hidden(node)
        {
            return Some(*child);
        }
    }
    None
}

/// First direct child element of any name.
fn first_element_child(forest: &Forest<'_>, id: u32) -> Option<u32> {
    for child in forest.child_ids(id) {
        if let Some(node) = forest.node(*child)
            && !is_text(node)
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
        if local_eq(node, "figcaption") && caption.is_none() && !is_hidden(node) {
            caption = Some(*child);
            continue;
        }
        return None;
    }
    caption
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

/// WHATWG HTML §4.10.5.7: when a `range` input has no `value` attribute its
/// value is the minimum plus half the difference between the minimum and the
/// maximum, rounded to the nearest allowed value. The minimum defaults to 0,
/// the maximum to 100, and the step to 1. Other controls have no default
/// value, so they contribute nothing.
fn default_range_value(node: &SnapshotNode) -> String {
    if !local_eq(node, "input")
        || !attribute(node, "type").is_some_and(|kind| kind.eq_ignore_ascii_case("range"))
    {
        return String::new();
    }
    let min = number_attribute(node, "min").unwrap_or(0.0);
    let max = number_attribute(node, "max").unwrap_or(100.0).max(min);
    let mut value = min + (max - min) / 2.0;
    if let Some(step) = step_attribute(node) {
        value = min + ((value - min) / step).round() * step;
    }
    value.clamp(min, max).to_string()
}

/// A floating-point HTML attribute (WHATWG HTML §2.3.5). Leading and trailing
/// ASCII whitespace is ignored; non-finite and unparsable values are absent.
fn number_attribute(node: &SnapshotNode, name: &str) -> Option<f64> {
    attribute(node, name)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

/// The `step` attribute (WHATWG HTML §4.10.5.5): `any` disables snapping, and
/// a missing, unparsable, or non-positive value is the default step of 1.
fn step_attribute(node: &SnapshotNode) -> Option<f64> {
    let Some(raw) = attribute(node, "step") else {
        return Some(1.0);
    };
    if raw.trim().eq_ignore_ascii_case("any") {
        return None;
    }
    Some(
        raw.trim()
            .parse::<f64>()
            .ok()
            .filter(|step| step.is_finite() && *step > 0.0)
            .unwrap_or(1.0),
    )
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
    use crate::snapshot::{Attribute, Forest, Snapshot, SnapshotNode};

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

    fn name(nodes: &[SnapshotNode], id: u32) -> String {
        let snapshot = Snapshot::new(nodes.to_vec());
        assert!(snapshot.is_ok(), "test snapshots are valid by construction");
        match snapshot {
            Ok(snapshot) => {
                let forest = Forest::index(&snapshot);
                accessible_name(&forest, id).text
            }
            Err(_) => String::new(),
        }
    }

    fn description(nodes: &[SnapshotNode], id: u32) -> String {
        let snapshot = Snapshot::new(nodes.to_vec());
        assert!(snapshot.is_ok(), "test snapshots are valid by construction");
        match snapshot {
            Ok(snapshot) => {
                let forest = Forest::index(&snapshot);
                accessible_description(&forest, id, false)
            }
            Err(_) => String::new(),
        }
    }

    /// Name of a checkbox whose `label` wraps a single embedded control as
    /// "Flash the screen [control] times".
    fn embedded(local_name: &str, attributes: &[(&str, &str)]) -> String {
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), local_name, attributes),
            text(5, 1, " times"),
        ];
        name(&nodes, 2)
    }

    #[test]
    fn embedded_textbox_contributes_value_not_its_aria_label() {
        // WPT accname/name/comp_embedded_control.html: "Flash the screen 3
        // times". AccName §4.3.2 steps 2.3.1 and 2.4.1.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(
                4,
                Some(1),
                "input",
                &[
                    ("type", "text"),
                    ("value", "3"),
                    ("aria-label", "number of times"),
                ],
            ),
            text(5, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 3 times");
        // The embedded control keeps its own name.
        assert_eq!(name(&nodes, 4), "number of times");
    }

    #[test]
    fn embedded_contenteditable_textbox_contributes_its_text() {
        // AccName §4.3.2 example 4: the span's text is the textbox value.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(
                4,
                Some(1),
                "span",
                &[
                    ("role", "textbox"),
                    ("tabindex", "0"),
                    ("aria-label", "number of times"),
                ],
            ),
            text(5, 4, "5"),
            text(6, 1, " times."),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 5 times.");
    }

    #[test]
    fn embedded_searchbox_and_textarea_contribute_their_values() {
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash "),
            element(4, Some(1), "input", &[("type", "search"), ("value", "3")]),
            text(5, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash 3 times");
        // A textarea's initial value is its text content (HTML §4.10.11).
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Notes "),
            element(4, Some(1), "textarea", &[]),
            text(5, 4, "draft"),
            text(6, 1, " end"),
        ];
        assert_eq!(name(&nodes, 2), "Notes draft end");
    }

    #[test]
    fn embedded_select_contributes_the_chosen_option() {
        // AccName §4.3.2 step 2.3.2; the select's own aria-label is ignored
        // during content recursion (step 2.4.1).
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "select", &[("aria-label", "number of times")]),
            element(5, Some(4), "option", &[("value", "1")]),
            text(6, 5, "1"),
            element(7, Some(4), "option", &[("value", "3"), ("selected", "")]),
            text(8, 7, "3"),
            text(9, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 3 times");
        assert_eq!(name(&nodes, 4), "number of times");
    }

    #[test]
    fn embedded_size_select_contributes_the_chosen_listbox_option() {
        // WPT comp_embedded_control: `select[size]` renders as a list box.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "select", &[("size", "5")]),
            element(5, Some(4), "option", &[]),
            text(6, 5, "1"),
            element(7, Some(4), "option", &[("selected", "")]),
            text(8, 7, "3"),
            text(9, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 3 times");
    }

    #[test]
    fn embedded_listbox_uses_aria_selected_options() {
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "ul", &[("role", "listbox")]),
            element(5, Some(4), "li", &[("role", "option")]),
            text(6, 5, "1"),
            element(
                7,
                Some(4),
                "li",
                &[
                    ("role", "option"),
                    ("aria-selected", "true"),
                    ("tabindex", "0"),
                ],
            ),
            text(8, 7, "3"),
            text(9, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 3 times");
        // A list box with no selection has no chosen option.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "ul", &[("role", "listbox")]),
            element(5, Some(4), "li", &[("role", "option")]),
            text(6, 5, "1"),
            text(7, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen times");
    }

    #[test]
    fn embedded_listbox_joins_multiple_selected_options() {
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Picked "),
            element(4, Some(1), "ul", &[("role", "listbox")]),
            element(
                5,
                Some(4),
                "li",
                &[("role", "option"), ("aria-selected", "true")],
            ),
            text(6, 5, "a"),
            element(
                7,
                Some(4),
                "li",
                &[("role", "option"), ("aria-selected", "true")],
            ),
            text(8, 7, "b"),
            text(9, 1, " end"),
        ];
        assert_eq!(name(&nodes, 2), "Picked a b end");
    }

    #[test]
    fn embedded_aria_combobox_hosts_contribute_their_value() {
        // WPT comp_embedded_control: span/div comboboxes expose their text.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(
                4,
                Some(1),
                "div",
                &[
                    ("role", "combobox"),
                    ("tabindex", "0"),
                    ("aria-label", "number of times"),
                ],
            ),
            text(5, 4, "3"),
            text(6, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 3 times");
        // An input combobox contributes its value attribute.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(
                4,
                Some(1),
                "input",
                &[
                    ("role", "combobox"),
                    ("value", "3"),
                    ("aria-label", "number of times"),
                ],
            ),
            text(5, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 3 times");
    }

    #[test]
    fn chosen_option_contributes_its_text_alternative() {
        // §4.3.2 step 2.3.2 returns the text alternative of the chosen
        // option, so an option aria-label or hidden subtree is honored.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "select", &[]),
            element(
                5,
                Some(4),
                "option",
                &[("aria-label", "three"), ("selected", "")],
            ),
            text(6, 5, "3"),
            text(7, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen three times");
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "select", &[]),
            element(5, Some(4), "option", &[("selected", "")]),
            text(6, 5, "3"),
            element(7, Some(5), "span", &[("aria-hidden", "true")]),
            text(8, 7, " secret"),
            text(9, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 3 times");
    }

    #[test]
    fn aria_combobox_has_no_default_option() {
        // Unlike a native drop-down `select` (WHATWG HTML §4.10.7), an ARIA
        // combobox has no first-option default: only `aria-selected="true"`
        // marks the chosen option (AccName §4.3.2 step 2.3.2).
        let (nodes, expected) = (
            vec![
                element(1, None, "label", &[]),
                element(2, Some(1), "input", &[("type", "checkbox")]),
                text(3, 1, "Flash the screen "),
                element(
                    4,
                    Some(1),
                    "div",
                    &[("role", "combobox"), ("aria-label", "number of times")],
                ),
                element(5, Some(4), "div", &[("role", "option")]),
                text(6, 5, "1"),
                element(7, Some(4), "div", &[("role", "option")]),
                text(8, 7, "3"),
                text(9, 1, " times"),
            ],
            "Flash the screen times",
        );
        assert_eq!(name(&nodes, 2), expected);
        let mut selected = nodes;
        selected[6] = element(
            7,
            Some(4),
            "div",
            &[("role", "option"), ("aria-selected", "true")],
        );
        assert_eq!(name(&selected, 2), "Flash the screen 3 times");
    }

    #[test]
    fn native_select_still_defaults_to_the_first_option() {
        // A drop-down `select` selects its first option when none is marked
        // `selected` (WHATWG HTML §4.10.7).
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "select", &[]),
            element(5, Some(4), "option", &[]),
            text(6, 5, "1"),
            element(7, Some(4), "option", &[]),
            text(8, 7, "3"),
            text(9, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen 1 times");
    }

    #[test]
    fn embedded_empty_select_contributes_nothing() {
        // The select's own option text is never re-read as the value.
        assert_eq!(embedded("select", &[]), "Flash the screen times");
    }

    #[test]
    fn embedded_range_prefers_valuetext_then_valuenow_then_host_value() {
        for (attributes, expected) in [
            (
                vec![
                    ("type", "range"),
                    ("min", "1"),
                    ("max", "5"),
                    ("value", "3"),
                ],
                "Flash the screen 3 times",
            ),
            (
                vec![
                    ("role", "slider"),
                    ("aria-valuenow", "3"),
                    ("aria-valuetext", "three"),
                ],
                "Flash the screen three times",
            ),
            (
                vec![("role", "spinbutton"), ("aria-valuenow", "3")],
                "Flash the screen 3 times",
            ),
            (
                vec![
                    ("type", "number"),
                    ("min", "1"),
                    ("max", "5"),
                    ("value", "3"),
                ],
                "Flash the screen 3 times",
            ),
        ] {
            assert_eq!(embedded("input", &attributes), expected, "{attributes:?}");
        }
    }

    #[test]
    fn embedded_range_without_value_uses_the_html_default() {
        // WHATWG HTML §4.10.5.7: the value is the midpoint of the range,
        // rounded to the nearest allowed step.
        let cases: [(&[(&str, &str)], &str); 4] = [
            (&[("type", "range")], "Flash the screen 50 times"),
            (
                &[("type", "range"), ("min", "1"), ("max", "5")],
                "Flash the screen 3 times",
            ),
            (
                &[
                    ("type", "range"),
                    ("min", "0"),
                    ("max", "10"),
                    ("step", "3"),
                ],
                "Flash the screen 6 times",
            ),
            (
                &[
                    ("type", "range"),
                    ("min", "0"),
                    ("max", "10"),
                    ("step", "any"),
                ],
                "Flash the screen 5 times",
            ),
        ];
        for (attributes, expected) in cases {
            assert_eq!(embedded("input", attributes), expected, "{attributes:?}");
        }
        // An explicit value attribute wins over the default.
        assert_eq!(
            embedded(
                "input",
                &[
                    ("type", "range"),
                    ("min", "1"),
                    ("max", "5"),
                    ("value", "4")
                ]
            ),
            "Flash the screen 4 times"
        );
        // Other controls have no default value. Only the HTML `range` input
        // state has one, so an ARIA slider without a value source is empty
        // even when a stray `type` attribute is present.
        assert_eq!(
            embedded("input", &[("type", "number")]),
            "Flash the screen times"
        );
        assert_eq!(
            embedded("span", &[("role", "slider")]),
            "Flash the screen times"
        );
        assert_eq!(
            embedded("div", &[("role", "slider"), ("type", "range")]),
            "Flash the screen times"
        );
    }

    #[test]
    fn embedded_checkbox_contributes_no_value() {
        // AccName §4.3.2 step 2.3 has no checkbox rule: a checkbox nested in
        // a label is naming-neutral, and its value attribute is form data,
        // never a naming source.
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(4, Some(1), "input", &[("type", "checkbox"), ("value", "9")]),
            text(5, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen times");
        // The nested checkbox is not the label's labelled control, so it has
        // no name of its own.
        assert_eq!(name(&nodes, 4), "");
    }

    #[test]
    fn referenced_checkbox_contributes_its_accessible_name() {
        // WPT comp_embedded_control: a button that references a checkbox
        // gets the checkbox's accessible name, not its value.
        let nodes = vec![
            element(1, None, "button", &[("aria-labelledby", "cb")]),
            text(2, 1, "Toggle"),
            element(
                3,
                None,
                "input",
                &[
                    ("id", "cb"),
                    ("type", "checkbox"),
                    ("value", "checkbox-value"),
                ],
            ),
            element(4, None, "label", &[("for", "cb")]),
            text(5, 4, "Checkbox Label Text"),
        ];
        assert_eq!(name(&nodes, 1), "Checkbox Label Text");
        assert_eq!(name(&nodes, 3), "Checkbox Label Text");
    }

    #[test]
    fn referenced_checkbox_prefers_aria_label_over_its_label_element() {
        let nodes = vec![
            element(1, None, "button", &[("aria-labelledby", "cb")]),
            text(2, 1, "Toggle"),
            element(
                3,
                None,
                "input",
                &[
                    ("id", "cb"),
                    ("type", "checkbox"),
                    ("value", "checkbox-value"),
                    ("aria-label", "Checkbox ARIA Label"),
                ],
            ),
            element(4, None, "label", &[("for", "cb")]),
            text(5, 4, "Label for checkbox with aria-label"),
        ];
        assert_eq!(name(&nodes, 1), "Checkbox ARIA Label");
    }

    #[test]
    fn referenced_radio_contributes_its_accessible_name() {
        let nodes = vec![
            element(1, None, "button", &[("aria-labelledby", "radio")]),
            text(2, 1, "Toggle"),
            element(
                3,
                None,
                "input",
                &[
                    ("id", "radio"),
                    ("type", "radio"),
                    ("name", "radios"),
                    ("value", "radio-value"),
                ],
            ),
            element(4, None, "label", &[("for", "radio")]),
            text(5, 4, "Radio Label Text"),
        ];
        assert_eq!(name(&nodes, 1), "Radio Label Text");
    }

    #[test]
    fn consulted_descendant_reference_is_not_followed_twice() {
        // AccName §4.3.2 step 2.6: "each node in the subtree is consulted
        // only once", so the second span's IDREF is not followed and the span
        // falls through to its own content.
        let nodes = vec![
            element(1, None, "button", &[]),
            element(2, Some(1), "span", &[("id", "first")]),
            text(3, 2, "a"),
            element(4, Some(1), "span", &[("aria-labelledby", "first")]),
            text(5, 4, "b"),
        ];
        assert_eq!(name(&nodes, 1), "ab");
    }

    #[test]
    fn mutual_labelledby_references_terminate() {
        let nodes = vec![
            element(1, None, "button", &[("id", "a"), ("aria-labelledby", "b")]),
            text(2, 1, "A"),
            element(3, None, "button", &[("id", "b"), ("aria-labelledby", "a")]),
            text(4, 3, "B"),
        ];
        assert_eq!(name(&nodes, 1), "B");
    }

    #[test]
    fn reference_to_the_enclosing_label_terminates() {
        let nodes = vec![
            element(1, None, "label", &[("for", "cb"), ("id", "lbl")]),
            element(2, Some(1), "input", &[("id", "cb"), ("type", "checkbox")]),
            text(3, 1, "A "),
            element(4, Some(1), "span", &[("aria-labelledby", "lbl")]),
            text(5, 4, "B"),
        ];
        assert_eq!(name(&nodes, 2), "A B");
    }

    #[test]
    fn option_reference_back_to_the_label_terminates() {
        // Step 2.3.2's nested computation shares one expansion stack, so the
        // option's reference to the enclosing label cannot recurse through
        // the same select. The label text is collected once from inside the
        // nested computation and the repeated control stops at the guard.
        let nodes = vec![
            element(1, None, "label", &[("for", "cb"), ("id", "lbl")]),
            element(2, Some(1), "input", &[("id", "cb"), ("type", "checkbox")]),
            text(3, 1, "Flash "),
            element(4, Some(1), "select", &[]),
            element(5, Some(4), "option", &[("aria-labelledby", "lbl")]),
            text(6, 5, "3"),
            text(7, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash Flash times times");
    }

    #[test]
    fn referenced_element_embedded_control_contributes_value() {
        // AccName §4.3.2 step 2.3 covers "any element directly referenced by
        // aria-labelledby".
        let nodes = vec![
            element(1, None, "button", &[("aria-labelledby", "lbl")]),
            element(2, None, "span", &[("id", "lbl")]),
            text(3, 2, "Flash the screen "),
            element(
                4,
                Some(2),
                "input",
                &[
                    ("type", "text"),
                    ("value", "3"),
                    ("aria-label", "number of times"),
                ],
            ),
            text(5, 2, " times"),
        ];
        assert_eq!(name(&nodes, 1), "Flash the screen 3 times");
    }

    #[test]
    fn describedby_traversal_contributes_embedded_control_values() {
        let nodes = vec![
            element(1, None, "button", &[("aria-describedby", "hint")]),
            text(2, 1, "Save"),
            element(3, None, "span", &[("id", "hint")]),
            text(4, 3, "Set to "),
            element(5, Some(3), "input", &[("type", "range"), ("value", "4")]),
        ];
        assert_eq!(name(&nodes, 1), "Save");
        assert_eq!(description(&nodes, 1), "Set to 4");
    }

    #[test]
    fn hidden_embedded_control_contributes_nothing() {
        let nodes = vec![
            element(1, None, "label", &[]),
            element(2, Some(1), "input", &[("type", "checkbox")]),
            text(3, 1, "Flash the screen "),
            element(
                4,
                Some(1),
                "input",
                &[("type", "text"), ("value", "3"), ("aria-hidden", "true")],
            ),
            text(5, 1, " times"),
        ];
        assert_eq!(name(&nodes, 2), "Flash the screen times");
    }

    #[test]
    fn root_control_is_named_by_its_sources_not_its_value() {
        let nodes = vec![element(
            1,
            None,
            "input",
            &[("type", "text"), ("value", "3")],
        )];
        assert_eq!(name(&nodes, 1), "");
        let nodes = vec![element(
            1,
            None,
            "input",
            &[("type", "text"), ("value", "3"), ("placeholder", "Search")],
        )];
        assert_eq!(name(&nodes, 1), "Search");
    }
}
