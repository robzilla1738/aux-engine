# Render pipeline lane contract: `ae-render-tree` + `ae-paint`

| Field | Value |
| --- | --- |
| Status | **FROZEN** |
| Frozen at | `ea451bdce` (2026-12-09), tree clean |
| Author | lane E1 (float), wave 3 |
| Normative for | A6, A7, A8, A10, A11, and every later lane that consumes computed style or produces display items |
| Code in scope | `crates/ae-render-tree`, `crates/ae-paint` |
| Change mode | Additive only, through the protocol in §9. No frozen signature may change. |

This document is the adjudication record for the two landed render APIs. Where a lane brief
and this document disagree, this document wins until the integrator amends it here. Nothing in
this document is implemented by E1: it freezes and describes behavior that already exists at
`ea451bdce`, plus named extension points that later lanes must use instead of inventing new
ones.

---

## 1. Scope and precedence

`ae-render-tree` answers **"what does each DOM element compute to?"**. `ae-paint` answers
**"what does an immutable fragment tree draw, in what order?"**. They meet at exactly one
value: a `HashMap<NodeSlot, Arc<ComputedStyle>>` keyed in the fragment identity domain. Neither
crate may learn about the other:

```
ae-dom ──────► ae-render-tree ─────────────┐
ae-css ──────►   (style resolution)        │
                                           ├──► pipeline crate (A4/A10; ae-runtime or new)
ae-layout ───► ae-paint ───────────────────┘        owns projection + snapshot
                 (fragment → display list)
```

Rules:

1. `ae-paint` must not depend on `ae-dom` or `ae-render-tree`. Its current dependency set
   (`ae-base`, `ae-layout`, `ae-raster`, `ae-style`) is frozen.
2. `ae-render-tree` must not depend on `ae-layout` or `ae-paint`.
3. Only the pipeline crate may hold both maps at once. If a new crate is needed, it carries
   `[workspace]` in its own manifest and its workspace diff is listed in the lane report.
4. Both crates export a type named `StyleMap` with different shapes. Inside any module that
   imports both, alias at least one:
   `use ae_paint::StyleMap as PaintStyleMap;`.

---

## 2. Frozen surface: `ae-render-tree`

### 2.1 Types

```rust
/// One entry per element of one document. Debug + Default.
pub struct StyleMap { /* private */ }

/// A namespace, not a stateful builder. Debug + Clone + Copy + Default.
pub struct RenderTree;
```

`StyleMap` has no public constructor. It can only be produced by `RenderTree::build*`. Its
internal map is reachable only by shared reference through `map()`.

### 2.2 Functions

```rust
impl RenderTree {
    #[must_use] pub fn build(document: &Document) -> StyleMap;
    #[must_use] pub fn build_with_sheets(
        document: &Document, sheets: &[Arc<Stylesheet>]) -> StyleMap;
    #[must_use] pub fn build_with_sheets_and_media(
        document: &Document, sheets: &[Arc<Stylesheet>], media: MediaEnvironment) -> StyleMap;
}

impl StyleMap {
    #[must_use] pub fn style(&self, node: NodeSlot) -> Option<&Arc<ComputedStyle>>;
    #[must_use] pub fn map(&self) -> &HashMap<NodeSlot, Arc<ComputedStyle>>;
    #[must_use] pub fn len(&self) -> usize;
    #[must_use] pub fn is_empty(&self) -> bool;
    #[must_use] pub fn traversal_errors(&self) -> usize;
    #[must_use] pub fn shadow_roots_skipped(&self) -> usize;
}
```

Semantics, all frozen:

- One entry per **element**. Text, comment, doctype, document-fragment, and shadow-root nodes
  have no entry. The document node has no entry.
- Keys are live DOM `NodeSlot`s (`generation >= 1`, see §4.2). A reclaimed slot can never
  alias a different element's style because the generation differs.
- Values are `Arc<ComputedStyle>`. Identical inputs may share one `Arc` (style-sharing cache).
  Consumers compare values, not pointers, unless they deliberately test sharing.
- `map()` exposes the same entries as `style()`; it is not a copy and not mutable.
- `traversal_errors()` counts tree-link read failures during the walk. A valid immutable
  document yields 0. A non-zero value means the walk may have truncated and the map may be
  incomplete.
- `shadow_roots_skipped()` counts open shadow roots that were encountered and not resolved.
- Duplicate keys are impossible (`HashMap`), and `len() == map().len()`.

Sheet handling: sheets are author-origin, in document order; later sheet wins at equal
specificity and importance. Each call uses one media environment for all sheets. Parse input
with `ae_css::stylesheet::Stylesheet::parse`, which returns `Arc<Stylesheet>`.

### 2.3 Element projection semantics (frozen behavior)

`crates/ae-render-tree/src/element.rs` is the authoritative DOM → `ae_style::Element`
projection. Any replacement or second implementation must reproduce these decisions exactly:

| Trait method | Frozen behavior |
| --- | --- |
| `tag_name` | Stored local name verbatim: HTML names are ASCII-lowercase, foreign names keep case. |
| `namespace` | Namespace URI, or empty string. |
| `id`, `class_attr`, `attribute` | Qualified-name lookup first (`Document::attribute`), then the first attribute whose **local name** matches. This makes `[href]` see `xlink:href`; the matcher's namespace gate rejects it unless the selector asked for that namespace. |
| `attribute_namespace` | First attribute whose qualified **or** local name matches, then its namespace URI or empty. |
| `has_class` | ASCII-whitespace token split; exact token equality. |
| `parent_element`, `prev_sibling_element`, `next_sibling_element`, `first_child_element` | Skip every non-element node. Never return a text/comment/doctype slot. |
| `is_empty_element` | True only when the node has **no child of any type**. Text and comments defeat `:empty`. |
| `is_root` | Parent exists and its `node_type` is `DOCUMENT_NODE` (9). |
| `state` | Only `:any-link` is derived: local name is `a`, `area`, or `link` **and** an `href` is present. Every other `ElementState` flag stays false. |
| `lang` | `lang` attribute, else `xml:lang`; no inheritance here (the matcher walks ancestors). |
| `directionality` | Walk self then ancestors: `dir=rtl`/`ltr` (ASCII case-insensitive) wins; anything else, including `auto`, continues to the parent; default `"ltr"`. |
| `style_attribute` | Raw `style` attribute text; the resolver applies it as an element-attached declaration. |

Traversal (`walk.rs`) is iterative (no recursion), visits elements in tree order, and never
descends into a shadow root or `<template>` content.

### 2.4 What the map deliberately does not resolve

These are stated gaps, not approximations. No lane may synthesize the missing data:

- Shadow trees and `:host` (counted by `shadow_roots_skipped`).
- `<template>` content (separate fragment; UA sheet hides `template`).
- `@container` queries (always false until layout records query containers).
- Form-control, `:visited`, and history-dependent states (all false).
- `dir=auto` first-strong-character resolution (inherits instead).
- Pseudo-elements (`::before`, `::after`, `::marker`, `::selection`, …). The map has **no
  pseudo key**. Any lane that needs pseudo styles must first extend this API additively.

---

## 3. Frozen surface: `ae-paint`

### 3.1 Types

```rust
/// Fragment identity domain. A plain side table: no dependency on ae-render-tree.
pub type StyleMap = HashMap<NodeSlot, Arc<ComputedStyle>>;

/// Append-only counters for one build. Copy + Eq.
pub struct BuildDiagnostics {
    pub fragments: usize,
    pub styled_fragments: usize,
    pub unstyled_fragments: usize,
    pub background_items: usize,
    pub unresolved_backgrounds: usize,
    pub invalid_rects: usize,
    pub empty_backgrounds: usize,
}

pub struct DisplayListBuilder<'a> { /* private */ }

pub struct DisplayList { pub items: Vec<DisplayItem> }

pub struct DisplayItem {
    pub node: NodeSlot,                 // fragment identity, NOT a DOM node
    pub kind: DisplayItemKind,
    pub transform: TransformNodeId,     // ROOT = identity
    pub clip: Option<ClipNodeId>,       // None = unclipped
    pub effect: EffectNodeId,           // ROOT = opacity 1
    pub scroll: ScrollNodeId,           // ROOT = zero offset
}

pub enum DisplayItemKind {
    SolidRect { rect: Rect, color: LinearColor },
    LinearGradientRect { rect: Rect, gradient: LinearGradient },
    FillPath { path: Path, fill_rule: FillRule, color: LinearColor },
}
```

All three `DisplayItemKind` variants exist today; only `SolidRect` is produced by the current
builder phase. `LinearGradientRect` and `FillPath` are already lowered and hit-tested, so
producing them is an additive change.

### 3.2 Functions

```rust
#[must_use] pub fn fragment_slot(preorder_index: u32) -> NodeSlot; // NodeSlot::new(index, 0)

impl<'a> DisplayListBuilder<'a> {
    #[must_use] pub fn new(fragments: &'a FragmentTree, styles: &'a StyleMap) -> Self;
    #[must_use] pub fn build(&mut self) -> DisplayList;
    #[must_use] pub fn diagnostics(&self) -> &BuildDiagnostics;
}

#[must_use] pub fn build_display_list(fragments: &FragmentTree, styles: &StyleMap) -> DisplayList;

pub fn lower_display_list(
    width: u32, height: u32, background: LinearColor,
    display_list: &DisplayList, trees: &PaintPropertyTrees,
) -> Result<DisplayScene, PaintError>;

pub fn hit_test(
    point: Point, display_list: &DisplayList, trees: &PaintPropertyTrees,
) -> Result<Option<HitTestResult>, PaintError>;
```

Frozen behavior:

- `build_display_list` is infallible. It constructs a builder, builds once, and discards the
  diagnostics. Callers that need counters must use `DisplayListBuilder` directly.
- `DisplayListBuilder::build` restarts at the root, resets every counter, and returns a fresh
  owned list. Calling it twice yields equal lists and equal counters.
- `DisplayItemKind::local_bounds()` returns the conservative local rectangle. Every new variant
  must implement it.
- `lower_display_list` and `hit_test` are the fallible layers. They must handle every
  `DisplayItemKind` variant with an explicit arm, never `_ =>`.
- `PaintError::Unsupported` is the only legal answer for a valid feature that cannot be
  rendered exactly. `Validation` is for malformed ids/geometry/opacity; `Raster` is for scene
  construction failures.

Property trees:

| Tree | Root | Note |
| --- | --- | --- |
| `TransformTree` | `TransformNodeId::ROOT` (index 0, identity) | `insert(parent, local)` |
| `EffectTree` | `EffectNodeId::ROOT` (index 0, opacity 1, no filter) | `insert` rejects opacity outside `[0, 1]` |
| `ScrollTree` | `ScrollNodeId::ROOT` (index 0, zero offset) | `content_transform` returns negative offset |
| `ClipTree` | **no reserved root** | The first `insert` returns id 0, which equals `ClipNodeId::ROOT`. Never use `ROOT` as a "no clip" default; use `clip: None`. |

### 3.3 Traversal and paint phases

`walk` consumes one pre-order index per fragment, root first, then `children` in vector order,
depth-first. Every fragment consumes an index: `Block`, `Float`, `InlineBlock`, `Flex`, `Grid`,
`Table`, `TableRow`, `TableCell`, `Math`, `AnonymousBlock`, `Line`, `Text`, `MathRule`.

Current emission: on visiting a **box** fragment with a style entry and a resolved non-
transparent `background-color` that is `background-clip: border-box`, emit one `SolidRect` for
the fragment's border box. The root's background is recorded as its border box only; CSS 2.2
§14.2 canvas propagation is not implemented. `visibility: hidden|collapse` suppresses the
fragment's own emission; descendants are evaluated independently. Line, text, anonymous, and
`MathRule` fragments never emit.

The extension contract fixes the **phase order** that later lanes must preserve:

| Order | Phase | Emitted on | Owner |
| --- | --- | --- | --- |
| 1 | background color/image | enter | A5 (color), A6 (image/clip edges) |
| 2 | border, border-image | enter | A6 |
| 3 | descendants (pre-order) | recurse | A7 text runs |
| 4 | outline | **exit** | A6 |

Consequences that are normative:

- A6 must not emit outlines on enter. An outline paints above the element's descendants and is
  not clipped by the element's own overflow (CSS 2.2 Appendix E). A pre-order-only walk cannot
  express that, so the emission step must grow an exit hook.
- A7 emits glyph runs and decoration lines when the `Text` fragment is visited, which is
  already after the owning block's background/border and before its outline.
- A8 must attach property-tree ids to the item as it is created, not after the list is built.
- No lane may sort `DisplayList.items` after the fact. Stacking contexts and positioned
  descendants are a traversal change, not a sort: `DisplayItem.node`, property-tree ids, and
  `HitTestResult.item_index` are all positional.
- The walk must not recurse over `Fragment.children` before it processes untrusted documents.
  `ae-render-tree`'s walk is iterative for exactly that reason; the paint walk is still
  recursive and must be converted to an explicit stack (D9) no later than the lane that adds the
  exit hook.

### 3.4 Cache surface (DOM/handle domain, not fragment domain)

```rust
pub struct CacheVersion(pub u64);

pub struct CachedBoxDisplayItems {
    pub node: NodeSlot,
    pub version: CacheVersion,
    pub items: Vec<DisplayItem>,
}

impl DisplayListCache {
    #[must_use] pub fn new() -> Self;
    pub fn insert(&mut self, node: NodeSlot, items: Vec<DisplayItem>) -> CacheVersion;
    #[must_use] pub fn get(&self, node: NodeSlot) -> Option<&CachedBoxDisplayItems>;
    pub fn invalidate(&mut self, node: NodeSlot) -> bool;
    pub fn retain_live(&mut self, live_slots: &[NodeSlot]);
    #[must_use] pub fn build_display_list(&self, paint_order: &[NodeSlot]) -> DisplayList;
    #[must_use] pub fn len(&self) -> usize;
    #[must_use] pub fn is_empty(&self) -> bool;
}
```

Frozen behavior: `insert` drops items whose `node` differs from the key (cross-box poisoning is
refused); `get` is exact-key; `retain_live` is linear per entry; `build_display_list` emits
entries in caller order and silently skips missing keys. The cache is generational and keyed by
the DOM/layout-handle domain. It is **not** the fragment-domain cache: builder output carries
generation 0 and must not be inserted under DOM keys (M16, EP-8).

---

## 4. Identity model

### 4.1 `NodeSlot`

`ae_base::NodeSlot` is a generic generational handle:

```rust
pub struct NodeSlot { index: u32, generation: u32 }
pub const fn new(index: u32, generation: u32) -> Self;
pub const fn raw_index(self) -> u32;
pub const fn index(self) -> usize;
pub const fn generation(self) -> u32;
```

Equality and hashing cover both fields. `Debug` prints `NodeSlot(index@generation)`.

### 4.2 DOM identity domain

`ae_dom::Document` allocates every node, including the document node, through
`ae_base::SlotAllocator`:

- First allocation of an index returns generation **1**.
- `release` bumps the generation and returns the index to the free list.
- At `u32::MAX` the index is retired with generation **0** and never reallocated.

Therefore every live DOM slot has `generation >= 1`. The placeholder `NodeSlot::new(0, 0)` in
`Document::with_config` is overwritten by the allocated root before the document escapes.
`ae-html`'s fragment builder has an unreachable exhaustion fallback that also produces
`new(0, 0)`; it cannot trigger with an empty allocator (see X9).

### 4.3 Fragment identity domain

`ae_paint::fragment_slot(i)` is always `NodeSlot::new(i, 0)`: generation zero, index = the
fragment's pre-order position in the `FragmentTree` that is being painted.

Properties:

- **Snapshot-scoped.** The key is stable only while the tree is unchanged. Any relayout,
  insertion, or style change invalidates every key. Never persist a fragment slot across
  frames, across documents, or in a cache that outlives the snapshot.
- **Structural.** The key names a position, not an element. A split box (fragmentation, inline
  content across lines) produces several fragments; each gets its own key.
- **Complete.** Every fragment consumes an index, including ones that never paint.
- **Bounded.** `walk` increments with `saturating_add`, so indices are unique for at most 2^32
  fragments; the next increment saturates at `u32::MAX` and every later fragment reuses that key
  (see X10 for the proposed fix).

### 4.4 Domain disjointness

The two domains are disjoint **by construction**: live DOM slots carry `generation >= 1`,
fragment slots carry `generation == 0`. Consequences:

- A wrong-domain lookup is a **miss**, never an alias. It fails closed.
- The type system does not help: both domains use the same `NodeSlot` type.
- A wrong-domain map therefore produces a blank paint with
  `unstyled_fragments == fragments`, not a corruption.

This safety property is the reason `generation == 0` is frozen for fragment identity. No lane
may use generation 0 for a DOM-derived key.

### 4.5 The dangerous cast

`ae_render_tree::StyleMap::map()` returns `&HashMap<NodeSlot, Arc<ComputedStyle>>`, which is
**exactly** `ae_paint::StyleMap`. Therefore this compiles and is always wrong:

```rust
// WRONG: DOM keys, generation >= 1. Every fragment lookup misses.
let paint_styles: ae_paint::StyleMap = render_styles.map().clone();
build_display_list(&fragment_tree, &paint_styles);
```

The builder cannot detect it: the map type is legal, the keys are legal, the lookups simply
miss. The only signal is `unstyled_fragments == fragments`. The pipeline must never pass
`map()` or a clone of it to `ae-paint`. It must re-key through §5.

### 4.6 Bridge table

The only supported relation between the domains is a table produced by the pipeline for one
snapshot:

| Fragment pre-order index | Governing DOM slot | Paint key | Paint value |
| --- | --- | --- | --- |
| `i` | `Option<NodeSlot>` (element domain) | `fragment_slot(i)` | `Arc::clone(styles.style(node)?)` |

Producing that table requires the fragment to know its governing element. The landed fragment
tree does not carry this (GAP-1, X1). Until D1 lands, only test-grade projections are legal.

---

## 5. Style-map keying and projection

### 5.1 Two maps, one source of truth

- `ae_render_tree::StyleMap` is the **only** authoritative computed-style source. Do not
  recompute style in the pipeline, and do not construct `ComputedStyle` values in production
  code (tests may).
- `ae_paint::StyleMap` is a derived, disposable projection. It owns no policy and must be
  dropped with the frame.

### 5.2 Normative projection

For one snapshot `(document, styles, fragment_tree)`:

1. Walk the fragment tree in **exactly** the builder's pre-order: visit self, consume index
   `i`, then children in vector order. `i` starts at 0 for `tree.root`.
2. For each fragment with a governing element `node`, look up `styles.style(node)` and, when it
   is `Some`, insert `fragment_slot(i) -> Arc::clone(style)`. No style is invented for a miss.
3. Fragments with no governing element get no entry.
4. Mirror the builder on index overflow: the projection stops inserting at `u32::MAX`; it never
   wraps.

The projection is O(fragments) pointer copies. It must not clone `ComputedStyle` values, and
must not inspect or rewrite them.

### 5.3 Forbidden projections

- Cloning or passing `render_styles.map()` (§4.5).
- Zipping a DOM pre-order walk with a fragment pre-order walk. Layout inserts anonymous
  blocks, line boxes, text runs, and table wrappers; the sequences do not align for inline
  content, floats, flex/grid reordering, or fragmentation.
- Matching by rectangle, tag name, or depth. Geometry is not identity.
- Reusing one map across two snapshots or two documents.
- Writing a style entry for a fragment that has no governing element in order to "fill" the
  index space.
- Persisting fragment-keyed styles in `DisplayListCache` or any long-lived cache.

### 5.4 Lifetime and sharing

- The projection borrows nothing: it holds `Arc` clones, so the render-tree map may be dropped
  after projection, but the `Arc<ComputedStyle>` values stay alive.
- `DisplayListBuilder<'a>` borrows the tree and the projection for `'a`. The returned
  `DisplayList` owns only geometry and ids; it keeps no style borrow.
- Relayout invalidates the projection. Rebuild both; do not patch keys.

---

## 6. Diagnostics and unsupported policy

### 6.1 Counter meanings (current)

| Counter | Exact meaning |
| --- | --- |
| `fragments` | Fragments visited by `walk`. Equals the total pre-order size. |
| `styled_fragments` | Visited fragments whose `fragment_slot` had an entry. |
| `unstyled_fragments` | `fragments - styled_fragments`. |
| `background_items` | `SolidRect` background items emitted. |
| `unresolved_backgrounds` | Box fragments skipped because `background-clip` was not `border-box`, or `background-color` was not a resolved color/keyword. Both causes share this counter today (see X6). |
| `invalid_rects` | Box fragments whose `PhysicalRect` could not be represented as a finite, non-negative `Rect`. |
| `empty_backgrounds` | Box fragments with a valid but zero-area paint rect. |

### 6.2 Invariants

- `fragments == styled_fragments + unstyled_fragments` (by construction).
- `background_items <= styled_fragments`.
- Every counter is reset by `build()` and is monotone within one build.
- `build_display_list` exposes none of them. A test that needs counters must use
  `DisplayListBuilder::new(..).build()` then `diagnostics()`.

### 6.3 What `unstyled_fragments` is not

In a real document most fragments are layout-generated (`Line`, `Text`, `AnonymousBlock`,
`MathRule`) and legitimately have no style entry. A large `unstyled_fragments` is expected and
is **not** a coverage or gap metric. A gap is specifically: a fragment that has a governing
element but no style entry. Landed code cannot distinguish these. D4 adds
`governing_elements` and `unstyled_governing_elements` to make the distinction observable.

### 6.4 Extension rules for counters

- Add one counter per distinct cause; never overload an existing counter with a new meaning.
  In particular, do not increment `background_items` for borders, outlines, or text.
- Keep `BuildDiagnostics: Copy`. No `Vec`, `String`, or typed error list inside it. Typed
  reasons belong in the fallible lowering layer (`PaintError`), not in per-frame counters.
- Adding a field is allowed and expected. `BuildDiagnostics` is exhaustive, so adding a field
  breaks struct literals. The only literal in the workspace is in
  `crates/ae-paint/tests/builder.rs`; update it in the same commit with
  `..BuildDiagnostics::default()`. Do not mark the struct `#[non_exhaustive]`: integration
  tests are external crates and would lose the literal.
- A new item kind must update `DisplayItemKind::local_bounds`, `lower_display_list`, and
  `hit_test` in the same change. Exhaustive `match` is the enforcement mechanism; do not add a
  catch-all arm.

### 6.5 Unsupported policy

- The build layer never fails and never approximates. A value that cannot be painted exactly is
  skipped and counted.
- A recognized-but-unimplemented feature class gets a counter that increments per occurrence.
  A zero counter is then an honest statement that the class was not present, and a non-zero
  counter quantifies exactly how much was skipped.
- Invalid input (non-finite geometry, out-of-range color) is counted separately from
  unsupported features. It is never clamped into a different paint result.
- Forbidden approximations, by name: rounded clip → rectangular clip; outline → border;
  missing glyph → `.notdef` or another face; unsupported `background-clip` → border box;
  unsupported `background-color` → `currentcolor`; transformed text → unrotated text;
  unsupported filter → no filter with pixels still emitted.
- Lowering and hit testing reject before emitting anything wrong. A multi-item opacity group,
  and an `invert()` that covers several paint items, are isolated to an offscreen layer and
  composited with source-over. A single paint item's `invert()` is a color transfer applied
  before opacity. A single-item opacity group with no filter stays an alpha scale. `blur()` and
  any other filter return `Unsupported` before commands are kept. `invert()` on a replaced image
  returns `Unsupported` rather than painting the image unfiltered. A mid-loop `Unsupported`
  returns `Err` and the partial command vector is dropped.

---

## 7. Ownership and lifetime rules

1. `RenderTree::build*` is a pure function of `(&Document, &[Arc<Stylesheet>], MediaEnvironment)`.
   It retains no state and no borrow of the document.
2. The returned `StyleMap` owns `Arc<ComputedStyle>` values and is independent of later DOM
   mutation, but it is a **snapshot**: it does not track changes. Resolve again after mutation.
3. `ae_paint::StyleMap` is a plain owned `HashMap`. It is disposable and must not be shared
   between frames.
4. `DisplayListBuilder<'a>` borrows the tree and styles for `'a`; `build()` returns an owned
   `DisplayList`. The builder may be reused for repeated builds over the same snapshot.
5. `DisplayList` and its items contain no borrows and no style. They are safe to move, clone,
   cache within a frame, and send to a renderer thread if the contained raster types are.
6. Property-tree ids are meaningful only with the exact `PaintPropertyTrees` they were created
   from. Never carry an id across frames, documents, or a tree rebuild.
7. No global/interning state may be introduced in either crate. Style sharing is per-resolver,
   per-build.
8. Both APIs are immutable-reader APIs over the document. Nothing in the render path mutates
   the DOM; mutation between resolve and paint is a caller bug that produces a mixed snapshot.

---

## 8. Extension points

Only these seams may be used. A lane that needs a different seam must amend this document
first.

| ID | Seam | Kind | Owner |
| --- | --- | --- | --- |
| EP-1 | Per-fragment enter/exit emission step in `DisplayListBuilder::build` (`walk`) | internal restructure, frozen signature | A6, A7 |
| EP-2 | `DisplayItemKind` new variants + `local_bounds`/`lower`/`hit_test` arms | additive enum | A6, A7 |
| EP-3 | `BuildDiagnostics` new counters | additive struct field | A6, A7, A8 |
| EP-4 | `DisplayItem` property-tree ids (`transform`, `clip`, `effect`, `scroll`) | existing fields | A8 |
| EP-4b | Additive entry point that returns `(DisplayList, PaintPropertyTrees)` | new function, not a signature change | A8 |
| EP-5 | Projection + snapshot assembly (`ae-runtime`/new pipeline crate) | new module/crate | A4, A10 |
| EP-6 | Lowering: `DisplayItemKind` → `DisplayCommand` | existing function, new arms | A10, A11 |
| EP-7 | Hit testing: `DisplayItemKind` → hit result | existing function, new arms | A11 |
| EP-8 | Incremental cache in the fragment identity domain | new type; `DisplayListCache` stays DOM-domain | A10, A11 |
| EP-9 | Layout → paint identity table (`Fragment.node` + `layout_with_identity`) | proposed additive API (D1, D2) | A10, approved by integrator |

### 8.1 Lane obligations

Briefs as dispatched in the wave-3 ledger; obligations are stated in terms of the API, so a
renumbered lane inherits them by capability.

**A6 — box decoration** (`crates/ae-paint/src/builder/box_decoration.rs`, minimal `builder.rs`
wiring)

- Must: EP-1 (enter for background/border, exit for outline), EP-2 (border/outline items),
  EP-3 (per-cause counters), §3.3 phase order, and D9 (iterative walk) because the exit hook is
  the first phase that cannot be expressed by plain recursion.
- Must: read used border widths from layout, not from computed style, once D3 lands. Until
  then, computed widths are allowed only with a `border_geometry_mismatch` counter when they
  disagree with the fragment rect.
- Must: count `border-style` values not implemented in this phase (`double`, `groove`, `ridge`,
  `inset`, `outset`, `hidden` semantics), non-uniform `border-radius` corners, `border-image`,
  and collapsed-table edge conflicts. No approximation.
- Must not: touch property-tree ids, reorder items, change `build_display_list`, emit a
  full-rect fill for a rounded background, or paint table borders twice for shared edges.

**A7 — text painting** (`crates/ae-paint/src/builder/text.rs`, minimal wiring)

- Must: EP-1 (text visit), EP-2 (glyph-run item), EP-3 (missing-glyph and fallback counters),
  preserve pre-order and item positions relative to backgrounds.
- Must: use `PositionedGlyph` positions and advances verbatim. No re-shaping, no kerning fixup,
  no baseline recomputation, no glyph substitution.
- Must: resolve face/color/decorations from the governing element's computed style (D1/D2
  attach that identity to the fragment). `PositionedGlyph` carries glyph id, cluster, x, y,
  advance, and `missing` only; it does not carry a face or size (X7).
- Must not: emit selection geometry, caret geometry, or hit-test text. Those are later lanes.
- Must not: claim a fallback face was used when it was not. If the face cannot be identified
  exactly, count it and emit the run with the primary computed face only if that is provably the
  face layout used; otherwise skip the run and count it.

**A8 — effects** (`crates/ae-paint/src/builder/effects.rs`, minimal wiring)

- Must: EP-3, EP-4, EP-4b. Keep `build_display_list` emitting root/`None` ids exactly as today;
  the tree-carrying path is the additive entry point.
- Must: create one effect node per element whose computed opacity is `< 1`, and one clip node
  per clipping box (`overflow` other than `visible`), parented to the nearest ancestor node.
  Identity inputs must reuse the root (elide), not insert identity nodes.
- Must: leave item colors unmodified when attaching an effect id. `lower_display_list` already
  multiplies by composed opacity; pre-multiplying double-applies it.
- Must: respect the `ClipTree` asymmetry: no reserved root, the first inserted clip is id 0
  (which equals `ClipNodeId::ROOT`); use `clip: None` for no clip and never a defaulted
  `ROOT`.
- Must not: implement stacking contexts, z-index ordering, blending, or filters. Filters stay
  modelled-but-rejected (`PaintError::Unsupported` at lowering).

**A10 — pipeline assembly** (brief pending; role fixed by the ledger's `A10 needs A1-A7`)

- Must: EP-5 and EP-9. Own the single snapshot: resolve style, build the layout arena, lay out,
  project, build, lower. Nothing else may assemble the chain.
- Must: obtain identity from layout (D1/D2). If D1/D2 are not merged, A10 may only claim
  rendering for trees whose pre-order mapping the caller explicitly owns, and must say so in
  its report.
- Must: pass one `MediaEnvironment`/viewport to style and one matching `ConstraintSpace` to
  layout. Mismatched viewports produce styles and geometry that disagree.
- Must not: add a second style resolver, a second element projection, or a second glyph shaper.

**A11 — frame submission / compositor hand-off** (brief pending; role fixed by `A11 needs A10`)

- Must: consume `(DisplayList, PaintPropertyTrees)` and call `lower_display_list`; handle every
  `DisplayItemKind` arm.
- Must: EP-6/EP-7 for any new item kind; EP-8 if caching.
- Must not: renumber or re-derive fragment slots, mix DOM and fragment caches, or drop items
  whose `clip`/`effect` is non-root.

A12 inherits the A10/A11 rules by capability.

### 8.2 File ownership

To keep parallel work mergeable:

| Lane | File |
| --- | --- |
| A5 | `crates/ae-paint/src/builder.rs` (frozen base) |
| A6 | `crates/ae-paint/src/builder/box_decoration.rs` |
| A7 | `crates/ae-paint/src/builder/text.rs` |
| A8 | `crates/ae-paint/src/builder/effects.rs` |
| A10 | pipeline crate/module |
| A11 | frame/compositor module |

`builder.rs` edits are limited to `mod` wiring and the enter/exit call sites. Two lanes must
not edit the same region of `builder.rs` in parallel; the integrator merges wiring last.

---

## 9. Additive change protocol

1. A frozen signature in §2 or §3 may not change. Add a new function with a new name instead.
2. A new `DisplayItemKind` variant must ship with `local_bounds`, `lower_display_list`,
   `hit_test`, and tests in the same commit.
3. A new diagnostic counter must ship with its exact meaning added to §6.1 and the test
   literal updated.
4. A new identity domain must use generation 0 and be documented here first.
5. A new crate that joins the chain must be listed in the lane report with its workspace diff.
6. If a lane cannot comply without changing a frozen item, it stops and amends this document;
   it does not fork the API or add a parallel type.

---

## 10. Usage example

Test-grade today (the caller owns the tree and knows the mapping), no unwraps:

```rust
use std::sync::Arc;
use ae_base::NodeSlot;
use ae_dom::Document;
use ae_layout::FragmentTree;
use ae_paint::{StyleMap as PaintStyleMap, build_display_list, fragment_slot};
use ae_render_tree::RenderTree;

fn paint_root(
    document: &Document,
    root_element: NodeSlot,
    tree: &FragmentTree,
) -> Vec<ae_paint::DisplayItem> {
    let styles = RenderTree::build(document);

    let mut paint_styles = PaintStyleMap::new();
    // Legal only because this caller built `tree` itself and knows fragment 0 is
    // `root_element`. Production code needs the identity table (GAP-1, D1/D2).
    if let Some(style) = styles.style(root_element) {
        paint_styles.insert(fragment_slot(0), Arc::clone(style));
    }

    build_display_list(tree, &paint_styles).items
}
```

Production projection target, after D1/D2:

```rust
use std::sync::Arc;
use ae_layout::Fragment;
use ae_paint::{StyleMap as PaintStyleMap, fragment_slot};
use ae_render_tree::StyleMap as RenderStyleMap;

fn project(tree: &ae_layout::FragmentTree, styles: &RenderStyleMap) -> PaintStyleMap {
    let mut out = PaintStyleMap::new();
    let mut index = 0u32;
    project_fragment(&tree.root, styles, &mut index, &mut out);
    out
}

fn project_fragment(
    fragment: &Fragment,
    styles: &RenderStyleMap,
    index: &mut u32,
    out: &mut PaintStyleMap,
) {
    if let Some(node) = fragment.node            // D1: governing element
        && let Some(style) = styles.style(node)  // snapshot lookup, DOM domain
    {
        out.insert(fragment_slot(*index), Arc::clone(style));
    }
    *index = index.saturating_add(1);            // mirrors walk(): every fragment
    for child in &fragment.children {
        project_fragment(child, styles, index, out);
    }
}
```

Note the order: visit self, insert, increment, then recurse. It must match `walk` exactly.

---

## 11. Mismatch register

### 11.1 A1 vs A5 (the adjudicated set)

| ID | A1 assumption | A5 assumption | Observed at `ea451bdce` | Adjudication |
| --- | --- | --- | --- | --- |
| **M1** | Keys are live DOM element slots with real generations. | Keys are fragment pre-order indices, generation 0. | Same `NodeSlot` type, two disjoint domains. No bridge exists. | Both are correct inside their domain. The domains stay separate; a projection is mandatory. `DisplayItem.node` is fragment-domain. Generation 0 is reserved for structural identity. |
| **M2** | `map()` is the whole DOM-keyed table. | A `StyleMap` is any `HashMap<NodeSlot, Arc<ComputedStyle>>`. | `render.map().clone()` type-checks as `ae_paint::StyleMap` and always misses. | Forbidden cast, called out in §4.5. The pipeline must re-key. |
| **M3** | Type name `StyleMap`. | Type name `StyleMap`. | Same name, different shapes (struct vs alias). | Import-alias at least one; never glob-import both. |
| **M4** | The caller can look up by a slot it already holds. | "The caller must key StyleMap with exactly that value" (builder docs). | The caller does not and cannot know a fragment's pre-order index; layout decides anonymous blocks, line breaks, and text runs. | Documentation circularity. Frozen key stays; layout must supply the identity (GAP-1, D1/D2). Until then, only caller-owned trees are legal. |
| **M5** | One entry per element. | One entry per styled fragment. | A split element needs N fragment keys for one `ComputedStyle`. | Allowed and expected: project one `Arc` to N `fragment_slot` keys. `styled_fragments` counts fragments, never elements. |
| **M6** | Absence means "not an element" (text/comment). | Absence means "anonymous/line/text **or caller gap**". | The builder cannot tell a legitimate gap from a bug. | Not a semantic conflict, a diagnostics hole. D4 adds governing-element counters. |
| **M7** | Per-document counters (`traversal_errors`, `shadow_roots_skipped`). | Per-fragment counters. | Not comparable, not aggregatable. | Never sum one into the other. Report them in separate sections. |
| **M8** | Style is keyed by identity the DOM owns. | Generation is ignored "by construction"; the snapshot is immutable. | True for one fragment tree, false the moment layout reruns. | Fragment keys are snapshot-scoped (§4.3). No cross-frame persistence. |
| **M9** | `StyleMap` is produced only by the resolver. | `StyleMap` is freely constructible. | Any caller can fabricate keys. | Only the projection may construct a paint map in production. Tests may fabricate. |
| **M10** | Style snapshot is independent of later mutation. | The fragment tree is the single source of truth. | If the DOM mutates between resolve and paint, style and geometry disagree. | One snapshot rule (§7.8). The pipeline must rebuild both or neither. |
| **M11** | Root element is the document element (`html`). | Fragment index 0 is the layout root. | Equal only when layout is invoked on the document element. | Pipeline must lay out the document element as root, or project relative to the laid-out subtree and document that root. |
| **M12** | Shadow/template subtrees have no styles. | Every fragment consumes an index. | The layout arena (A4) must skip exactly the same subtrees, or coverage drifts. | A4 and A10 must use the same render set as `ae-render-tree`; divergence is a counted gap, not a silent difference. |
| **M13** | No pseudo-element keys. | N/A. | A6/A7 may want `::before`/`::after`/`::marker`. | Forbidden until `StyleMap` gains an additive pseudo key. Do not synthesize a pseudo style. |
| **M14** | `build_display_list` is the entry point. | Diagnostics are per build. | The free function discards them. | Callers needing counters use the builder. Additive tree-returning entry point in D5. |
| **M15** | Traversal is iterative specifically so hostile tree depth cannot overflow the stack (`walk.rs`). | `walk` is recursive over `Fragment.children`. | Painter stack depth is proportional to fragment-tree depth; a hostile or fragmented tree can abort the process. | Freeze the requirement: the paint walk must be iterative before it processes untrusted documents. A6's exit hook is the natural point to introduce the explicit stack (D9). A depth cap that silently truncates is forbidden. |
| **M16** | A slot is a generational handle; a reclaimed slot can never alias. | `DisplayItem.node` is documented as a "Generational DOM/layout box handle", and `DisplayListCache` relies on generations for ABA safety. | The builder emits `NodeSlot(index, 0)` fragment keys and reuses index 0..n for every frame; generation carries no information. | Two cache domains, never one. `DisplayListCache` stays DOM/layout-handle keyed; builder output must not be inserted under DOM keys. A fragment-domain cache (EP-8) keys by pre-order and is cleared on relayout. `DisplayItem.node`'s doc must say "fragment identity" for builder output (A10 fixes the comment; the field type stays). |

### 11.2 Adjacent lanes (declared deliverables; not landed at `ea451bdce`)

| ID | Finding | Adjudication |
| --- | --- | --- |
| **X1** | `ae_layout::Fragment` has no DOM identity, and `ElementNode` carries none either. The projection cannot be computed from a real layout result. | GAP-1. D1 adds `Fragment.node`; D2 adds `layout_with_identity` (parallel pre-order slice). Paint stays unchanged. |
| **X2** | A1's `DomElement` is `pub(crate)`, so A2 cannot reuse it and will fork the projection. | One implementation only. A2 must reproduce §2.3 exactly, and the integration commit must delete one copy. Preferred: A2's adapter re-exports `ae_render_tree::DomElement` (promoted), because the bridge naturally belongs to `ae-render-tree` (it already depends on `ae-dom` + `ae-style`). |
| **X3** | A3 collects inline `style=` declarations per element, but A1 already applies the attribute from the DOM. | Inline declarations are authoritative at `ae-render-tree::style_attribute`. A3's per-element inline map is informational; it must not be merged into a sheet. |
| **X4** | A4's arena has no `NodeSlot` field to carry into layout. | Same as X1; A4 produces the pre-order identity slice that D2 consumes. |
| **X5** | A5 test `transparent_and_missing_styles_emit_nothing` asserts a two-fragment tree; real trees have many more layout-generated fragments. | Tests are valid but not representative of `unstyled_fragments` in production (§6.3). |
| **X6** | `unresolved_backgrounds` merges two causes: non-`border-box` clip and unresolvable color. | A6 splits into `unsupported_background_clips` and `unresolved_background_colors`; keep the old counter as the sum for compatibility. |
| **X7** | `PositionedGlyph` has no face id, font size, or variation coordinates, but A7 must emit face identity. | A7 may emit the computed primary face only when it provably matches layout's choice; otherwise count and skip. Long term, layout records a face handle per run. Adding it is a layout change, not a paint change. |
| **X8** | A8 must wire property ids, but `build_display_list` returns only `DisplayList`, which is unlowerable without the matching trees. | EP-4b: additive `(DisplayList, PaintPropertyTrees)` entry point. `build_display_list` keeps root-only ids. |
| **X9** | `ae-html`'s unreachable allocator-exhaustion fallback constructs `NodeSlot::new(0, 0)`. | Cannot trigger with an empty allocator, but it is a latent generation-0 key. Do not rely on it; a follow-up should return a typed error instead. |
| **X10** | Pre-order index uses `saturating_add`; once it reaches `u32::MAX`, every later fragment reuses that key. | Practical bound: a fragment is > 100 bytes, so 2^32 fragments exceed 400 GiB. Record the bound; optionally replace with `checked_add` + `index_overflow` counter. |
| **X11** | Table borders: `Fragment` exposes no collapsed-border edge data, and `border`/`scrollport` are `pub(crate)`. | A6 cannot paint collapsed table borders exactly from the landed API. Count them; D3 exposes used border widths and the scrollport flag so A6/A8 do not re-derive geometry from style. |

---

## 12. Proposed diffs (not applied)

Each diff is minimal and additive. Files outside the proposer's allowlist must be listed in the
lane report when applied.

### D1 — `ae-layout`: governing element on fragments

```diff
--- a/crates/ae-layout/src/fragment.rs
+++ b/crates/ae-layout/src/fragment.rs
@@
 use crate::exclusion::FloatSide;
+use ae_base::NodeSlot;
@@ pub struct Fragment {
     pub kind: FragmentKind,
     pub rect: PhysicalRect,
     pub children: Vec<Fragment>,
     pub glyphs: Vec<PositionedGlyph>,
+    /// DOM element whose computed style governs this fragment.
+    ///
+    /// Set on element boxes and on the line/text fragments they generate.
+    /// `None` only for fragments with no governing element (synthetic trees,
+    /// or layout-internal boxes the caller did not derive from an element).
+    pub node: Option<NodeSlot>,
     pub(crate) sticky: Option<StickyInsets>,
@@ impl Fragment {
-    pub(crate) fn new(kind: FragmentKind, rect: PhysicalRect) -> Self {
+    pub(crate) fn new(
+        kind: FragmentKind,
+        rect: PhysicalRect,
+        node: Option<NodeSlot>,
+    ) -> Self {
         Self {
             kind,
             rect,
             children: Vec::new(),
             glyphs: Vec::new(),
+            node,
             sticky: None,
```

`ae-layout` does not depend on `ae-base` yet, so this diff also adds
`ae-base.workspace = true` to `crates/ae-layout/Cargo.toml`. `Fragment::new` is crate-private,
so no external call site breaks, but every internal call site must pass the governing node
(usually the current identity-slice entry; `None` for synthetic boxes and anonymous wrappers).
`Fragment` is `Clone + PartialEq`; the new field participates in both, which is correct.

### D2 — `ae-layout`: identity table as an additive layout input

```diff
--- a/crates/ae-layout/src/tree.rs
+++ b/crates/ae-layout/src/tree.rs
@@ pub fn layout(
     root: &ElementNode<'_>,
     fonts: &FontSet,
     constraint: &ConstraintSpace,
 ) -> Result<LayoutResult, LayoutError> {
     layout_with_break(root, fonts, constraint, None)
 }
+
+/// Lays out `root` with a pre-order identity table for its element tree.
+///
+/// `identity[i]` is the DOM slot of the i-th element node of `root` in
+/// pre-order (root is index 0). An empty slice means "no identity": every
+/// fragment gets `None`. A non-empty slice whose length differs from the
+/// element-node count is a typed error, never a partial mapping.
+///
+/// # Errors
+/// Same as [`layout`], plus `LayoutError::IdentityLength` when the slice
+/// length differs from the element-node count.
+pub fn layout_with_identity(
+    root: &ElementNode<'_>,
+    fonts: &FontSet,
+    constraint: &ConstraintSpace,
+    identity: &[Option<NodeSlot>],
+) -> Result<LayoutResult, LayoutError> { .. }
```

The mismatch needs a typed error, so the same diff adds one variant plus its `Display` arm:

```diff
--- a/crates/ae-layout/src/error.rs
+++ b/crates/ae-layout/src/error.rs
@@ pub enum LayoutError {
+    /// The identity table does not match the element-node count.
+    IdentityLength {
+        /// Element nodes the arena contains.
+        expected: usize,
+        /// Entries the caller supplied.
+        found: usize,
+    },
     Unsupported { .. },
```

Existing matches are all specific `LayoutError::Unsupported { .. }` patterns, so no test breaks.

Why not a field on `ElementNode`: a new public field breaks every struct literal, including
`crates/ae-layout/tests/geometry.rs`, the unit-test modules in `block.rs`, `multicol.rs`,
`ruby.rs`, `anchor.rs`, and the two literals in `crates/ae-paint/tests/builder.rs`. A parallel
slice is additive, leaves every literal intact, and keeps the "layout never invents identity"
rule: an empty or mismatched slice is a typed error, not a guess. A4 builds the slice while it
builds the arena, so the two orders cannot drift.

### D3 — `ae-layout`: expose used geometry paint already needs

```diff
--- a/crates/ae-layout/src/fragment.rs
+++ b/crates/ae-layout/src/fragment.rs
@@
+/// Used physical border widths, in CSS pixels.
+#[derive(Debug, Clone, Copy, PartialEq, Default)]
+pub struct BorderWidths {
+    pub top: f64,
+    pub right: f64,
+    pub bottom: f64,
+    pub left: f64,
+}
+
 impl Fragment {
+    /// Used border widths. Layout owns the used value; paint must not re-derive it.
+    #[must_use]
+    pub fn border_widths(&self) -> BorderWidths {
+        BorderWidths {
+            top: self.border.top,
+            right: self.border.right,
+            bottom: self.border.bottom,
+            left: self.border.left,
+        }
+    }
+
+    /// Whether this fragment is a scrollport (`overflow` other than `visible`).
+    #[must_use]
+    pub fn clips_overflow(&self) -> bool {
+        self.scrollport
+    }
```

Rationale: A6 must not paint borders from computed style when layout holds the used value;
A8 must not guess whether layout made a scrollport. Both are one-line reads.

### D4 — `ae-paint`: governing-element diagnostics

```diff
--- a/crates/ae-paint/src/builder.rs
+++ b/crates/ae-paint/src/builder.rs
@@ pub struct BuildDiagnostics {
     pub fragments: usize,
     pub styled_fragments: usize,
     pub unstyled_fragments: usize,
+    /// Fragments that name a governing DOM element (`fragment.node.is_some()`).
+    pub governing_elements: usize,
+    /// Governing-element fragments with no style entry. The only real gap signal.
+    pub unstyled_governing_elements: usize,
     pub background_items: usize,
```

Frozen invariants become:

- `fragments == styled_fragments + unstyled_fragments`
- `unstyled_governing_elements <= governing_elements <= fragments`

And the one struct literal:

```diff
--- a/crates/ae-paint/tests/builder.rs
+++ b/crates/ae-paint/tests/builder.rs
@@
         BuildDiagnostics {
             fragments: all.len(),
             styled_fragments: 1,
             unstyled_fragments: all.len() - 1,
             background_items: 0,
             unresolved_backgrounds: 1,
             invalid_rects: 0,
             empty_backgrounds: 0,
+            ..BuildDiagnostics::default()
         }
```

### D5 — `ae-paint`: tree-carrying build entry point

```diff
--- a/crates/ae-paint/src/builder.rs
+++ b/crates/ae-paint/src/builder.rs
-use crate::display::{DisplayItem, DisplayItemKind, DisplayList};
+use crate::display::{DisplayItem, DisplayItemKind, DisplayList, PaintPropertyTrees};
@@ impl<'a> DisplayListBuilder<'a> {
+    /// Builds the list and the property trees its ids refer to.
+    ///
+    /// [`build`](Self::build) stays the frozen styles-only entry point and emits
+    /// root/`None` ids. This entry point is additive: item ids are meaningful
+    /// only with the returned trees.
+    #[must_use]
+    pub fn build_with_trees(&mut self) -> (DisplayList, PaintPropertyTrees) {
+        let list = self.build();
+        let trees = PaintPropertyTrees::new();
+        (list, trees)
+    }
+
     #[must_use]
     pub fn build(&mut self) -> DisplayList { .. }
 }
```

A8 fills in the tree construction. `build_display_list` is untouched and keeps its contract.

### D6 — `ae-paint`: split the unresolved-background counter

```diff
@@ pub struct BuildDiagnostics {
     pub unresolved_backgrounds: usize,
+    /// Box fragments skipped because `background-clip` was not `border-box`.
+    pub unsupported_background_clips: usize,
+    /// Box fragments whose `background-color` was not a resolved color.
+    pub unresolved_background_colors: usize,
```

Keep `unresolved_backgrounds` as the exact sum so existing tests and reports stay comparable.

### D7 — `ae-paint`: checked pre-order index

```diff
-    *index = index.saturating_add(1);
+    let Some(next) = index.checked_add(1) else {
+        diagnostics.index_overflow += 1;
+        return;
+    };
+    *index = next;
```

Only worth applying if a future streaming/fragmented pipeline can approach 2^32 fragments;
today the memory bound makes it unreachable. Recorded rather than required.

### D8 — one element projection (architectural, no code block)

Promote `ae_render_tree::DomElement` to public (or move it unchanged to a `pub mod element`
re-export), and make A2's `ae-runtime` adapter a thin wrapper over it. Delete the duplicate
implementation in the same integration commit that wires the pipeline. Acceptance test: the
§2.3 behavior table, executed against a parsed document.

### D9 — `ae-paint`: iterative walk with enter/exit frames

```diff
-    let mut items = Vec::new();
-    let mut index = 0_u32;
-    walk(&self.fragments.root, &mut index, self.styles, &mut self.diagnostics, &mut items);
+    let mut items = Vec::new();
+    let mut index = 0_u32;
+    // Explicit stack: pre-order index allocation plus an exit frame for outlines.
+    // Depth is bounded by heap, not by the native stack.
+    let mut stack = vec![(Frame::Enter(&self.fragments.root), 0_u32)];
+    while let Some((frame, depth)) = stack.pop() { .. }
```

Exact frame shape is an A6 implementation decision; the frozen requirements are: pre-order index
allocation is unchanged, every fragment still consumes exactly one index, exit hooks fire after
all children, and no recursion over `Fragment.children` remains. Existing tests must pass
unchanged.

---

## 13. Verification record (E1)

- `cargo check -p ae-render-tree -p ae-paint --offline` at `ea451bdce` (and again on the
  committed lane head), worktree `/tmp/wave3-E1`, `CARGO_TARGET_DIR=/tmp/wave3-target-E1`:
  **exit 0**.
- `cargo test -p ae-render-tree -p ae-paint --offline`: **exit 0**. Measured results:
  `ae-render-tree` 19/19 integration tests plus 1/1 doctest; `ae-paint` 6/6 unit tests plus
  15/15 integration tests.
- No source file changed. Only this document is added.
- Markdown lint is not required for this lane.

---

## 14. Gap list (explicit, not approximated)

| Gap | Status | Owner |
| --- | --- | --- |
| G1 Fragment → DOM identity (styles cannot be projected from a real layout result) | Blocking; D1/D2 | integrator + A10 |
| G2 Stacking contexts, z-index, positioned-descendant ordering | Not implemented | A10/A11 |
| G3 Canvas background propagation (CSS 2.2 §14.2) | Not implemented | A6 |
| G4 Inline element backgrounds/borders (no inline box fragment in `FragmentKind`) | Not representable; must be counted | A6 |
| G5 Border-radius geometry and rounded clips | Partly modelled (`ClipShape::RoundedRect`), rejected at lowering/hit test | A6/A8 |
| G6 Text glyph runs and decorations | Not implemented; `PositionedGlyph` exists | A7 |
| G7 Per-run face identity | Not representable; computed primary face only | A7 + layout |
| G8 Transforms/opacity/overflow clips on items | Not wired; property trees exist | A8 |
| G9 Filters, blending, backdrop-filter | Modelled, rejected with `Unsupported` | A8/A10 |
| G10 Fragmentation split boxes and `BreakToken` resumption in paint | Not implemented | A10 |
| G11 Incremental display-list cache in the fragment domain | Not implemented; `DisplayListCache` is DOM-domain | A10/A11 |
| G12 Pseudo-element styles | No key in `StyleMap` | later style lane |
| G13 Shadow tree and `<template>` rendering | Not traversed; counted | later style/layout lane |
