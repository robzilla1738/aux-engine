//! HTML-AAM element-to-role mappings and the ARIA `role` attribute.
//!
//! Spec: HTML-AAM §3 (`w3c.github.io/html-aam/#html-element-role-mappings`)
//! for the native element rows, and WAI-ARIA 1.2 §5.4 for explicit role
//! tokens.
//!
//! [`mapped_role`] is context-free: it cannot apply rules that need ancestors
//! or sibling documents, so it does not resolve `header`/`footer`/`aside`
//! scoping (HTML-AAM rows `el-header`/`el-footer`/`el-aside`), does not verify
//! that an `input` `list` attribute points at a `datalist`, and does not apply
//! the accessible-name condition on `section`, `form`, and scoped `aside`.
//! It also cannot run the HTML table header-cell inference, so a `th` without
//! `scope` maps to `columnheader` here while [`role_in_context`] refines it to
//! `rowheader`, `cell`, or `gridcell` from its row/column position.
//! [`crate::tree::accessibility_tree`] applies those refinements; see
//! [`crate::role_in_context`].

use crate::snapshot::{Forest, SnapshotNode, attribute, flat, local_eq};

/// Mapped accessibility role.
///
/// Variants follow the ARIA 1.2 §5.4 role names. `Image` serializes as
/// `image` (the ARIA 1.3 spelling; HTML-AAM maps `img` to "image or img").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `button`, or `input` of type `button`, `submit`, `reset`, or `image`,
    /// or the `summary` disclosure control of a `details` element.
    Button,
    /// `a` or `area` with `href`, or `role="link"`.
    Link,
    /// `h1`–`h6`, or `role="heading"`.
    Heading {
        /// 1 for `h1`, through 6 for `h6`. `role="heading"` defaults to 2.
        level: u8,
    },
    /// The `html` document element, or `role="document"` (HTML-AAM
    /// §3.5.43 `el-html`).
    ///
    /// The document object is the exposed ancestor WAI-ARIA 1.2 §7.3 needs
    /// for the text of generic content: a document whose content is only
    /// `p`/`div`/`span` text has no other object to carry it, and without
    /// this node the page text would be dropped instead of flattened. The
    /// role takes a name from author sources only, so a parsed document never
    /// invents one from its contents.
    Document,
    /// `textarea`, or a text-like `input` other than `search`.
    Textbox,
    /// `input type="search"` without a suggestions source, or
    /// `role="searchbox"`.
    Searchbox,
    /// `img`, or `role="img"`/`role="image"`.
    Image,
    /// `input type="checkbox"`, or `role="checkbox"`.
    Checkbox,
    /// `input type="radio"`, or `role="radio"`.
    Radio,
    /// A drop-down `select`, a text-like `input` with a `list` suggestions
    /// source, or `role="combobox"`.
    Combobox,
    /// A list-box `select`, or `role="listbox"`.
    Listbox,
    /// `option`, or `role="option"`.
    Option,
    /// `input type="range"`, or `role="slider"`.
    Slider,
    /// `input type="number"`, or `role="spinbutton"`.
    SpinButton,
    /// `ul`, `ol`, `menu`, `dir`, or `dl`, or `role="list"`.
    List,
    /// `li`, or `role="listitem"`.
    ListItem,
    /// `table`, or `role="table"`.
    Table,
    /// `tr`, or `role="row"`.
    Row,
    /// `thead`, `tbody`, or `tfoot`, or `role="rowgroup"`.
    RowGroup,
    /// `td`, or a `th` that is not a header cell, or `role="cell"`.
    Cell,
    /// A column-header `th`, or `role="columnheader"`.
    ColumnHeader,
    /// A row-header `th`, or `role="rowheader"`.
    RowHeader,
    /// `table` with an explicit `role="grid"` (HTML-AAM §3.5.127 grid row).
    Grid,
    /// `table` with an explicit `role="treegrid"`.
    TreeGrid,
    /// `td`, or a non-header `th`, inside a `grid` or `treegrid` table.
    GridCell,
    /// `caption` or `figcaption`, or `role="caption"`. Name prohibited.
    Caption,
    /// `code`, or `role="code"`. Name prohibited.
    Code,
    /// `del`, or `role="deletion"`. Name prohibited.
    Deletion,
    /// `em`, or `role="emphasis"`. Name prohibited.
    Emphasis,
    /// `role="generic"`; native generic containers stay transparent. Name
    /// prohibited.
    Generic,
    /// `ins`, or `role="insertion"`. Name prohibited.
    Insertion,
    /// `role="paragraph"`; the native `p` element stays transparent in this
    /// model. Name prohibited.
    Paragraph,
    /// `strong`, or `role="strong"`. Name prohibited.
    Strong,
    /// `sub`, or `role="subscript"`. Name prohibited.
    Subscript,
    /// `sup`, or `role="superscript"`. Name prohibited.
    Superscript,
    /// `fieldset`, `details`, `hgroup`, `address`, or `optgroup`, or
    /// `role="group"`.
    Group,
    /// `figure`, or `role="figure"`.
    Figure,
    /// `dialog`, or `role="dialog"`.
    Dialog,
    /// `hr`, or `role="separator"`.
    Separator,
    /// `output`, or `role="status"`.
    Status,
    /// `progress`, or `role="progressbar"`.
    Progressbar,
    /// `meter`, or `role="meter"`.
    Meter,
    /// `main`, or `role="main"`.
    Main,
    /// `nav`, or `role="navigation"`.
    Navigation,
    /// `header` scoped to the `body` element, or `role="banner"`.
    Banner,
    /// `footer` scoped to the `body` element, or `role="contentinfo"`.
    ContentInfo,
    /// `aside` scoped to `body` or `main`, or `role="complementary"`.
    Complementary,
    /// `section` with an accessible name, or `role="region"`.
    Region,
    /// `form` with an accessible name, or `role="form"`.
    Form,
    /// `search`, or `role="search"`.
    Search,
    /// `article`, or `role="article"`.
    Article,
    /// `header` scoped to `main` or a sectioning content element, or
    /// `role="sectionheader"`.
    SectionHeader,
    /// `footer` scoped to `main` or a sectioning content element, or
    /// `role="sectionfooter"`.
    SectionFooter,
    /// `role="alert"` (WAI-ARIA 1.2 §5.4).
    Alert,
    /// `role="alertdialog"`.
    AlertDialog,
    /// `role="application"`.
    Application,
    /// `blockquote`, or `role="blockquote"`.
    Blockquote,
    /// `role="comment"`.
    Comment,
    /// `dd`, or `role="definition"`.
    Definition,
    /// `role="feed"`.
    Feed,
    /// `svg` root element, or `role="graphics-document"` (SVG-AAM §6.2).
    GraphicsDocument,
    /// SVG graphics element (`circle`, `rect`, `path`, ...) or
    /// `role="graphics-symbol"` (SVG-AAM §6.2).
    GraphicsSymbol,
    /// `role="log"`.
    Log,
    /// `mark`, or `role="mark"`.
    Mark,
    /// `role="marquee"`.
    Marquee,
    /// `role="math"`.
    Math,
    /// `role="menu"`.
    Menu,
    /// `role="menubar"`.
    Menubar,
    /// `role="menuitem"`.
    Menuitem,
    /// `role="menuitemcheckbox"`.
    MenuitemCheckbox,
    /// `role="menuitemradio"`.
    MenuitemRadio,
    /// `role="note"`.
    Note,
    /// `role="radiogroup"`.
    Radiogroup,
    /// `role="scrollbar"`.
    Scrollbar,
    /// `input type="checkbox" switch`, or `role="switch"`.
    Switch,
    /// `role="tab"`.
    Tab,
    /// `role="tablist"`.
    Tablist,
    /// `role="tabpanel"`.
    Tabpanel,
    /// `dt`/`dfn`, or `role="term"`.
    Term,
    /// `time`, or `role="time"`.
    Time,
    /// `role="timer"`.
    Timer,
    /// `role="toolbar"`.
    Toolbar,
    /// `role="tooltip"`.
    Tooltip,
    /// `role="tree"`.
    Tree,
    /// `role="treeitem"`.
    TreeItem,
    /// HTML-AAM proposed HTML-only `cite` role spelling.
    HtmlCite,
}

enum Explicit {
    Absent,
    Presentational,
    Role(Role),
}

impl Role {
    /// ARIA role name used in the devtools JSON panel.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Role::Button => "button",
            Role::Link => "link",
            Role::Heading { .. } => "heading",
            Role::Document => "document",
            Role::Textbox => "textbox",
            Role::Searchbox => "searchbox",
            Role::Image => "image",
            Role::Checkbox => "checkbox",
            Role::Radio => "radio",
            Role::Combobox => "combobox",
            Role::Listbox => "listbox",
            Role::Option => "option",
            Role::Slider => "slider",
            Role::SpinButton => "spinbutton",
            Role::List => "list",
            Role::ListItem => "listitem",
            Role::Table => "table",
            Role::Row => "row",
            Role::RowGroup => "rowgroup",
            Role::Cell => "cell",
            Role::ColumnHeader => "columnheader",
            Role::RowHeader => "rowheader",
            Role::Grid => "grid",
            Role::TreeGrid => "treegrid",
            Role::GridCell => "gridcell",
            Role::Caption => "caption",
            Role::Code => "code",
            Role::Deletion => "deletion",
            Role::Emphasis => "emphasis",
            Role::Generic => "generic",
            Role::Insertion => "insertion",
            Role::Paragraph => "paragraph",
            Role::Strong => "strong",
            Role::Subscript => "subscript",
            Role::Superscript => "superscript",
            Role::Group => "group",
            Role::Figure => "figure",
            Role::Dialog => "dialog",
            Role::Separator => "separator",
            Role::Status => "status",
            Role::Progressbar => "progressbar",
            Role::Meter => "meter",
            Role::Main => "main",
            Role::Navigation => "navigation",
            Role::Banner => "banner",
            Role::ContentInfo => "contentinfo",
            Role::Complementary => "complementary",
            Role::Region => "region",
            Role::Form => "form",
            Role::Search => "search",
            Role::Article => "article",
            Role::SectionHeader => "sectionheader",
            Role::SectionFooter => "sectionfooter",
            Role::Alert => "alert",
            Role::AlertDialog => "alertdialog",
            Role::Application => "application",
            Role::Blockquote => "blockquote",
            Role::Comment => "comment",
            Role::Definition => "definition",
            Role::Feed => "feed",
            Role::GraphicsDocument => "graphics-document",
            Role::GraphicsSymbol => "graphics-symbol",
            Role::Log => "log",
            Role::Mark => "mark",
            Role::Marquee => "marquee",
            Role::Math => "math",
            Role::Menu => "menu",
            Role::Menubar => "menubar",
            Role::Menuitem => "menuitem",
            Role::MenuitemCheckbox => "menuitemcheckbox",
            Role::MenuitemRadio => "menuitemradio",
            Role::Note => "note",
            Role::Radiogroup => "radiogroup",
            Role::Scrollbar => "scrollbar",
            Role::Switch => "switch",
            Role::Tab => "tab",
            Role::Tablist => "tablist",
            Role::Tabpanel => "tabpanel",
            Role::Term => "term",
            Role::Time => "time",
            Role::Timer => "timer",
            Role::Toolbar => "toolbar",
            Role::Tooltip => "tooltip",
            Role::Tree => "tree",
            Role::TreeItem => "treeitem",
            Role::HtmlCite => "html-cite",
        }
    }

    /// Heading level, or `None` for non-heading roles.
    #[must_use]
    pub fn level(self) -> Option<u8> {
        match self {
            Role::Heading { level } => Some(level),
            _ => None,
        }
    }

    /// Whether the role is a WAI-ARIA 1.2 §5.3.4 landmark role.
    #[must_use]
    pub fn is_landmark(self) -> bool {
        matches!(
            self,
            Role::Banner
                | Role::Complementary
                | Role::ContentInfo
                | Role::Form
                | Role::Main
                | Role::Navigation
                | Role::Region
                | Role::Search
        )
    }

    /// Whether the role carries a user-editable value or selection for
    /// `AccName` step 2C (`accname-1.2` §4.3.2 step 3 "Embedded Control").
    pub(crate) fn is_embedded_value_control(self) -> bool {
        matches!(
            self,
            Role::Textbox
                | Role::Searchbox
                | Role::Combobox
                | Role::Listbox
                | Role::Slider
                | Role::SpinButton
        )
    }

    /// Whether the ARIA role allows name from content per WAI-ARIA 1.2
    /// §5.2.8.5. Host-language rules can still override this per element.
    pub(crate) fn allows_name_from_content(self) -> bool {
        matches!(
            self,
            Role::Button
                | Role::Cell
                | Role::Checkbox
                | Role::ColumnHeader
                | Role::GridCell
                | Role::Heading { .. }
                | Role::Link
                | Role::Menuitem
                | Role::MenuitemCheckbox
                | Role::MenuitemRadio
                | Role::Option
                | Role::Radio
                | Role::Row
                | Role::RowHeader
                | Role::Switch
                | Role::Tab
                | Role::Tooltip
                | Role::TreeItem
        )
    }

    /// Whether naming is prohibited at the root per WAI-ARIA 1.2 §5.2.8.6 and
    /// `AccName` §4.3.2 step 1. Prohibition never applies inside a traversal.
    pub(crate) fn prohibits_naming(self) -> bool {
        matches!(
            self,
            Role::Caption
                | Role::Code
                | Role::Deletion
                | Role::Emphasis
                | Role::Generic
                | Role::Insertion
                | Role::Paragraph
                | Role::Strong
                | Role::Subscript
                | Role::Superscript
        )
    }

    /// Whether this is one of the HTML-AAM generic/minimum-role elements whose
    /// generic mapping upgrades to `group` when a minimum-role attribute is
    /// present (HTML-AAM "Minimum Role" / WPT roles-minimum).
    pub(crate) fn is_generic_family(self) -> bool {
        matches!(self, Role::Generic | Role::Paragraph)
    }
}

/// Context-free role for `node`.
///
/// An explicit ARIA role wins over the HTML local name. `presentation` and
/// `none` remove the node. An `img` whose `alt` trims to the empty string is
/// presentational (HTML-AAM row `el-img-empty-alt`). See the module docs for
/// the context-dependent rules this function cannot apply.
#[must_use]
pub fn mapped_role(node: &SnapshotNode) -> Option<Role> {
    match explicit_role(node) {
        Explicit::Role(role) => Some(role),
        Explicit::Presentational => None,
        Explicit::Absent => native_role(node),
    }
}

/// Full contextual mapping used by the tree builder. [`mapped_role`] is the
/// context-free result for the same node.
///
/// An explicit ARIA `role` wins over every host-language rule below (WAI-ARIA
/// 1.2 §8.5 conflict resolution). Without one, applies, per HTML-AAM:
/// - `input` with a `list` attribute is only a combobox when a `datalist`
///   with that id exists (`el-input-text` rows: "with a suggestions source
///   element"); otherwise it falls back to its text-like role.
/// - `header`/`footer` scoped to `main` or a sectioning content element map
///   to `sectionheader`/`sectionfooter`; scoped to `body` they map to
///   `banner`/`contentinfo`; scoped to any other sectioning root they have no
///   landmark mapping.
/// - `aside` scoped to a sectioning content element is only complementary
///   when it has an accessible name; the caller decides because the name is
///   not yet computed here. `aside` scoped to `body` or `main` is always
///   complementary.
/// - `th` without an explicit `scope` runs the header-cell inference: first
///   row is a column header, first column is a row header, every other data
///   cell is a `cell` (or a `gridcell` inside a grid/treegrid).
/// - `td` in a `grid`/`treegrid` table is a `gridcell`.
pub(crate) fn role_in_context(forest: &Forest<'_>, id: u32) -> Option<Role> {
    let node = forest.node(id)?;
    match explicit_role_in_context(forest, node) {
        Explicit::Role(role) => return Some(role),
        Explicit::Presentational => return None,
        Explicit::Absent => {}
    }
    let local = node.local_name.to_ascii_lowercase();
    if local == "summary" {
        return summary_role_in_context(forest, id);
    }
    if local == "img" {
        return img_role_in_context(forest, node, id);
    }
    if local == "li" {
        return li_role_in_context(forest, id, node);
    }
    if local == "svg" {
        return Some(Role::GraphicsDocument);
    }
    if in_svg_context(forest, id) {
        return svg_role(forest, id, node);
    }
    let mapped = native_role(node)?;
    if local_eq(node, "input") && matches!(mapped, Role::Combobox) && !has_datalist(forest, node) {
        return Some(text_like_fallback(node));
    }
    if local_eq(node, "header") && matches!(mapped, Role::Banner) {
        return header_footer_role(forest, id, Role::Banner, Role::SectionHeader);
    }
    if local_eq(node, "footer") && matches!(mapped, Role::ContentInfo) {
        return header_footer_role(forest, id, Role::ContentInfo, Role::SectionFooter);
    }
    if local_eq(node, "th") {
        return Some(th_role_in_context(forest, id));
    }
    if local_eq(node, "td") && grid_table(forest, id) {
        return Some(Role::GridCell);
    }
    Some(mapped)
}

fn header_footer_role(
    forest: &Forest<'_>,
    id: u32,
    body_scoped: Role,
    section_scoped: Role,
) -> Option<Role> {
    match nearest_scope(forest, id) {
        Scope::Body => Some(body_scoped),
        Scope::Main | Scope::SectioningContent => Some(section_scoped),
        Scope::OtherRoot => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// No sectioning ancestor, or the nearest one is `body`/`html`.
    Body,
    /// Nearest sectioning ancestor is `main`.
    Main,
    /// Nearest sectioning ancestor is a sectioning content element
    /// (`article`, `aside`, `nav`, `section`).
    SectioningContent,
    /// Nearest sectioning root is `blockquote`, `details`, `dialog`,
    /// `fieldset`, `figure`, or `td`.
    OtherRoot,
}

/// Nearest sectioning scope of `id`, per the HTML sectioning content and
/// sectioning root categories (WHATWG HTML §3.2.5.2.6/§3.2.5.2.7). `main` is
/// not sectioning content, but HTML-AAM's `header`/`footer`/`aside` rows
/// treat it as a scope of its own, so it is reported separately.
pub(crate) fn nearest_scope(forest: &Forest<'_>, id: u32) -> Scope {
    let mut cursor = forest.parent_of(id);
    while let Some(ancestor) = cursor {
        let Some(node) = forest.node(ancestor) else {
            break;
        };
        if local_eq(node, "main") {
            return Scope::Main;
        }
        if local_eq(node, "article")
            || local_eq(node, "aside")
            || local_eq(node, "nav")
            || local_eq(node, "section")
        {
            return Scope::SectioningContent;
        }
        if local_eq(node, "blockquote")
            || local_eq(node, "details")
            || local_eq(node, "dialog")
            || local_eq(node, "fieldset")
            || local_eq(node, "figure")
            || local_eq(node, "td")
        {
            return Scope::OtherRoot;
        }
        if local_eq(node, "body") || local_eq(node, "html") {
            return Scope::Body;
        }
        cursor = forest.parent_of(ancestor);
    }
    Scope::Body
}

/// Whether `id` is an `aside` scoped to a sectioning content element, which
/// HTML-AAM makes complementary only when the aside has an accessible name.
/// An `aside` scoped to `body` or `main` never needs a name.
pub(crate) fn aside_needs_name(forest: &Forest<'_>, id: u32) -> bool {
    matches!(nearest_scope(forest, id), Scope::SectioningContent)
}

fn has_datalist(forest: &Forest<'_>, node: &SnapshotNode) -> bool {
    let Some(list) = attribute(node, "list") else {
        return false;
    };
    if list.is_empty() {
        return false;
    }
    forest
        .element_id(list)
        .and_then(|target| forest.node(target))
        .is_some_and(|target| local_eq(target, "datalist"))
}

fn text_like_fallback(node: &SnapshotNode) -> Role {
    if input_state(input_type(node).as_deref().unwrap_or_default()) == "search" {
        Role::Searchbox
    } else {
        Role::Textbox
    }
}

/// HTML-AAM rows `el-th-columnheader`, `el-th-rowheader`, and the
/// `el-th-cell` fallback. An explicit `scope` wins; `row`/`rowgroup` are row
/// headers, `col`/`colgroup` (the implicit value for an invalid or missing
/// `scope`) are column headers.
fn th_role_in_context(forest: &Forest<'_>, id: u32) -> Role {
    let Some(node) = forest.node(id) else {
        return Role::ColumnHeader;
    };
    match attribute(node, "scope")
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("row" | "rowgroup") => Role::RowHeader,
        Some("col" | "colgroup") => Role::ColumnHeader,
        _ => infer_th_role(forest, id),
    }
}

/// The HTML table header-cell inference (`scope="auto"`), simplified to the
/// first-row/first-column rule HTML-AAM relies on: a `th` in the first row of
/// its table is a column header, a `th` in the first column of a later row is
/// a row header, and any other `th` is a plain data cell.
fn infer_th_role(forest: &Forest<'_>, id: u32) -> Role {
    let Some(row) = ancestor_named(forest, id, &["tr"]) else {
        return Role::ColumnHeader;
    };
    if nearest_table(forest, id).is_none() {
        return Role::ColumnHeader;
    }
    if is_first_row(forest, row) {
        return Role::ColumnHeader;
    }
    if is_first_cell(forest, id) {
        return Role::RowHeader;
    }
    if grid_table(forest, id) {
        Role::GridCell
    } else {
        Role::Cell
    }
}

fn ancestor_named(forest: &Forest<'_>, id: u32, names: &[&str]) -> Option<u32> {
    let mut cursor = forest.parent_of(id);
    while let Some(ancestor) = cursor {
        let node = forest.node(ancestor)?;
        if names.iter().any(|name| local_eq(node, name)) {
            return Some(ancestor);
        }
        cursor = forest.parent_of(ancestor);
    }
    None
}

fn nearest_table(forest: &Forest<'_>, id: u32) -> Option<u32> {
    ancestor_named(forest, id, &["table"])
}

/// Whether `row` is the first `tr` of its table, looking through a
/// `thead`/`tbody`/`tfoot` wrapper and ignoring nested tables.
fn is_first_row(forest: &Forest<'_>, row: u32) -> bool {
    let Some(table) = nearest_table(forest, row) else {
        return true;
    };
    let mut stack: Vec<u32> = forest.child_ids(table).iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        let Some(node) = forest.node(id) else {
            continue;
        };
        if local_eq(node, "table") {
            continue;
        }
        if local_eq(node, "tr") {
            return id == row;
        }
        for child in forest.child_ids(id).iter().rev() {
            stack.push(*child);
        }
    }
    true
}

/// Whether `cell` is the first `td`/`th` of its row.
fn is_first_cell(forest: &Forest<'_>, cell: u32) -> bool {
    let Some(row) = forest.parent_of(cell) else {
        return true;
    };
    if !forest.node(row).is_some_and(|node| local_eq(node, "tr")) {
        return true;
    }
    for sibling in forest.child_ids(row) {
        if *sibling == cell {
            return true;
        }
        if forest
            .node(*sibling)
            .is_some_and(|node| local_eq(node, "td") || local_eq(node, "th"))
        {
            return false;
        }
    }
    true
}

/// Whether the nearest ancestor `table` has an explicit `grid`/`treegrid`
/// role, which turns its data cells into `gridcell`s.
fn grid_table(forest: &Forest<'_>, id: u32) -> bool {
    nearest_table(forest, id)
        .and_then(|table| forest.node(table))
        .is_some_and(|table| {
            matches!(
                explicit_role(table),
                Explicit::Role(Role::Grid | Role::TreeGrid)
            )
        })
}

enum RoleToken {
    Presentational,
    Role(Role),
    Invalid,
}

fn role_token(token: &str, node: &SnapshotNode) -> RoleToken {
    let role = match token.to_ascii_lowercase().as_str() {
        "button" => Role::Button,
        "link" => Role::Link,
        "heading" => Role::Heading {
            level: aria_level(node, 2),
        },
        "document" => Role::Document,
        "textbox" => Role::Textbox,
        "searchbox" => Role::Searchbox,
        "img" | "image" => Role::Image,
        "checkbox" => Role::Checkbox,
        "radio" => Role::Radio,
        "combobox" => Role::Combobox,
        "listbox" => Role::Listbox,
        "option" => Role::Option,
        "slider" => Role::Slider,
        "spinbutton" => Role::SpinButton,
        "list" | "directory" => Role::List,
        "listitem" => Role::ListItem,
        "table" => Role::Table,
        "row" => Role::Row,
        "rowgroup" => Role::RowGroup,
        "cell" => Role::Cell,
        "columnheader" => Role::ColumnHeader,
        "rowheader" => Role::RowHeader,
        "grid" => Role::Grid,
        "treegrid" => Role::TreeGrid,
        "gridcell" => Role::GridCell,
        "caption" => Role::Caption,
        "code" => Role::Code,
        "deletion" => Role::Deletion,
        "emphasis" => Role::Emphasis,
        "generic" => Role::Generic,
        "insertion" => Role::Insertion,
        "paragraph" => Role::Paragraph,
        "strong" => Role::Strong,
        "subscript" => Role::Subscript,
        "superscript" => Role::Superscript,
        "group" => Role::Group,
        "figure" => Role::Figure,
        "dialog" => Role::Dialog,
        "separator" => Role::Separator,
        "status" => Role::Status,
        "progressbar" => Role::Progressbar,
        "meter" => Role::Meter,
        "main" => Role::Main,
        "navigation" => Role::Navigation,
        "banner" => Role::Banner,
        "contentinfo" => Role::ContentInfo,
        "complementary" => Role::Complementary,
        "region" => Role::Region,
        "form" => Role::Form,
        "search" => Role::Search,
        "article" => Role::Article,
        "sectionheader" => Role::SectionHeader,
        "sectionfooter" => Role::SectionFooter,
        "alert" => Role::Alert,
        "alertdialog" => Role::AlertDialog,
        "application" => Role::Application,
        "blockquote" => Role::Blockquote,
        "comment" => Role::Comment,
        "definition" => Role::Definition,
        "feed" => Role::Feed,
        "graphics-document" => Role::GraphicsDocument,
        "graphics-symbol" => Role::GraphicsSymbol,
        "log" => Role::Log,
        "mark" => Role::Mark,
        "marquee" => Role::Marquee,
        "math" => Role::Math,
        "menu" => Role::Menu,
        "menubar" => Role::Menubar,
        "menuitem" => Role::Menuitem,
        "menuitemcheckbox" => Role::MenuitemCheckbox,
        "menuitemradio" => Role::MenuitemRadio,
        "note" => Role::Note,
        "radiogroup" => Role::Radiogroup,
        "scrollbar" => Role::Scrollbar,
        "switch" => Role::Switch,
        "tab" => Role::Tab,
        "tablist" => Role::Tablist,
        "tabpanel" => Role::Tabpanel,
        "term" => Role::Term,
        "time" => Role::Time,
        "timer" => Role::Timer,
        "toolbar" => Role::Toolbar,
        "tooltip" => Role::Tooltip,
        "tree" => Role::Tree,
        "treeitem" => Role::TreeItem,
        "presentation" | "none" => return RoleToken::Presentational,
        _ => return RoleToken::Invalid,
    };
    RoleToken::Role(role)
}

fn explicit_role(node: &SnapshotNode) -> Explicit {
    let Some(raw) = attribute(node, "role") else {
        return Explicit::Absent;
    };
    for token in raw.split_ascii_whitespace() {
        match role_token(token, node) {
            RoleToken::Role(role) => return Explicit::Role(role),
            RoleToken::Presentational => return Explicit::Presentational,
            RoleToken::Invalid => {}
        }
    }
    Explicit::Absent
}

/// Resolve the `role` token list with the WAI-ARIA §5.4 fallback that skips a
/// `region` or `form` token when the element has no author-provided name.
fn explicit_role_in_context(forest: &Forest<'_>, node: &SnapshotNode) -> Explicit {
    let Some(raw) = attribute(node, "role") else {
        return Explicit::Absent;
    };
    for token in raw.split_ascii_whitespace() {
        match role_token(token, node) {
            RoleToken::Role(role) => {
                if !matches!(role, Role::Region | Role::Form) || has_author_name(forest, node) {
                    return Explicit::Role(role);
                }
            }
            RoleToken::Presentational => return Explicit::Presentational,
            RoleToken::Invalid => {}
        }
    }
    Explicit::Absent
}

/// Whether `id` has an explicit contextual role equal to `role`.
pub(crate) fn explicit_role_is(forest: &Forest<'_>, id: u32, role: Role) -> bool {
    let Some(node) = forest.node(id) else {
        return false;
    };
    matches!(
        explicit_role_in_context(forest, node),
        Explicit::Role(explicit) if explicit == role
    )
}

/// Author-provided naming sources used by the conditional `region` role.
fn has_author_name(forest: &Forest<'_>, node: &SnapshotNode) -> bool {
    non_empty_attribute(node, "aria-label")
        || non_empty_attribute(node, "title")
        || labelledby_has_text(forest, node)
}

fn native_role(node: &SnapshotNode) -> Option<Role> {
    let name = node.local_name.to_ascii_lowercase();
    match name.as_str() {
        // HTML-AAM row `el-summary`: the summary of a details element is a
        // disclosure button, so it takes its name from the subtree.
        "button" | "summary" => Some(Role::Button),
        "a" | "area" => link_role(node),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            heading_tag_level(&name).map(|level| Role::Heading { level })
        }
        "textarea" => Some(Role::Textbox),
        "input" => input_role(node),
        "img" | "image" => img_role(node),
        "select" => Some(select_role(node)),
        "option" => Some(Role::Option),
        "optgroup" | "fieldset" | "details" | "hgroup" | "address" => Some(Role::Group),
        "ul" | "ol" | "menu" | "dir" | "dl" => Some(Role::List),
        "li" => Some(Role::ListItem),
        "table" => Some(Role::Table),
        "tr" => Some(Role::Row),
        "thead" | "tbody" | "tfoot" => Some(Role::RowGroup),
        "td" => Some(Role::Cell),
        "th" => Some(th_role(node)),
        "caption" | "figcaption" => Some(Role::Caption),
        "figure" => Some(Role::Figure),
        "dialog" => Some(Role::Dialog),
        "hr" => Some(Role::Separator),
        "output" => Some(Role::Status),
        "progress" => Some(Role::Progressbar),
        "meter" => Some(Role::Meter),
        "main" => Some(Role::Main),
        "nav" => Some(Role::Navigation),
        "header" => Some(Role::Banner),
        "footer" => Some(Role::ContentInfo),
        "aside" => Some(Role::Complementary),
        "section" => Some(Role::Region),
        "form" => Some(Role::Form),
        "search" => Some(Role::Search),
        "article" => Some(Role::Article),
        // HTML-AAM `el-html`: the document element is the document object.
        "html" => Some(Role::Document),
        // HTML-AAM document-structure roles whose naming is prohibited at the
        // root (WAI-ARIA 1.2 §5.2.8.6).
        "code" => Some(Role::Code),
        "del" | "s" => Some(Role::Deletion),
        "em" => Some(Role::Emphasis),
        "ins" => Some(Role::Insertion),
        "p" => Some(Role::Paragraph),
        "strong" => Some(Role::Strong),
        "sub" => Some(Role::Subscript),
        "sup" => Some(Role::Superscript),
        "blockquote" => Some(Role::Blockquote),
        "dd" => Some(Role::Definition),
        "dfn" | "dt" => Some(Role::Term),
        "mark" => Some(Role::Mark),
        "time" => Some(Role::Time),
        "cite" => Some(Role::HtmlCite),
        "svg" => Some(Role::GraphicsDocument),
        _ => None,
    }
}

fn link_role(node: &SnapshotNode) -> Option<Role> {
    // HTML-AAM rows `el-a`/`el-area`: the element is a link when the `href`
    // attribute is present. `href=""` is the document's own URL (WHATWG HTML
    // §4.6.5), not a missing link, so an empty value still maps to `link`.
    // SVG `a` may also carry the legacy `xlink:href` attribute.
    (attribute(node, "href").is_some() || attribute(node, "xlink:href").is_some())
        .then_some(Role::Link)
}

/// HTML-AAM `el-summary`: only the first `summary` child of a `details`
/// element is the disclosure control; an orphan or later summary is generic.
fn summary_role_in_context(forest: &Forest<'_>, id: u32) -> Option<Role> {
    let parent = forest.parent_of(id)?;
    let parent_node = forest.node(parent)?;
    if !local_eq(parent_node, "details") {
        return None;
    }
    let first = forest.child_ids(parent).iter().copied().find(|child| {
        forest
            .node(*child)
            .is_some_and(|node| local_eq(node, "summary"))
    });
    (first == Some(id)).then_some(Role::Button)
}

/// HTML-AAM `el-li`: a list item maps to `listitem` only inside a list
/// context (`ul`/`ol`/`menu`/`dir`/`dl` or an explicit `list` role), or when
/// owned by such a context through `aria-owns`. Otherwise it is generic.
fn li_role_in_context(forest: &Forest<'_>, id: u32, node: &SnapshotNode) -> Option<Role> {
    let mut cursor = forest.parent_of(id);
    while let Some(ancestor) = cursor {
        if let Some(ancestor_node) = forest.node(ancestor)
            && is_list_context(ancestor_node)
        {
            return Some(Role::ListItem);
        }
        cursor = forest.parent_of(ancestor);
    }
    let id_value = attribute(node, "id").filter(|value| !value.is_empty())?;
    for owner in &forest.order {
        let Some(owner_node) = forest.node(*owner) else {
            continue;
        };
        if !is_list_context(owner_node) {
            continue;
        }
        let Some(raw) = attribute(owner_node, "aria-owns") else {
            continue;
        };
        if raw.split_ascii_whitespace().any(|token| token == id_value) {
            return Some(Role::ListItem);
        }
    }
    None
}

fn is_list_context(node: &SnapshotNode) -> bool {
    match explicit_role(node) {
        Explicit::Role(role) => matches!(role, Role::List),
        Explicit::Presentational => false,
        Explicit::Absent => {
            let local = node.local_name.to_ascii_lowercase();
            matches!(local.as_str(), "ul" | "ol" | "menu" | "dir" | "dl")
        }
    }
}

/// Whether `id` is an SVG element or has an `svg` ancestor.
pub(crate) fn in_svg_context(forest: &Forest<'_>, id: u32) -> bool {
    let mut cursor = Some(id);
    while let Some(current) = cursor {
        let Some(node) = forest.node(current) else {
            break;
        };
        if local_eq(node, "svg") {
            return true;
        }
        cursor = forest.parent_of(current);
    }
    false
}

/// Whether `node` has an SVG-AAM §8.1 accessible name source (author name or
/// a `title` child/`xlink:title`), used to decide whether a container or
/// graphics element is included in the accessibility tree.
fn svg_has_accessible_name(forest: &Forest<'_>, id: u32, node: &SnapshotNode) -> bool {
    if has_author_name(forest, node) || non_empty_attribute(node, "xlink:title") {
        return true;
    }
    let title = forest.child_ids(id).iter().copied().find(|child| {
        forest
            .node(*child)
            .is_some_and(|child_node| local_eq(child_node, "title"))
    });
    title.is_some_and(|title| {
        let mut raw = String::new();
        let mut stack = vec![title];
        while let Some(current) = stack.pop() {
            if let Some(current_node) = forest.node(current) {
                if crate::snapshot::is_text(current_node) {
                    raw.push_str(&current_node.text);
                    continue;
                }
                for child in forest.child_ids(current).iter().rev() {
                    stack.push(*child);
                }
            }
        }
        !flat(&raw).is_empty()
    })
}

/// SVG-AAM §6.2 element role mapping for elements inside an `svg`.
fn svg_role(forest: &Forest<'_>, id: u32, node: &SnapshotNode) -> Option<Role> {
    let name = node.local_name.to_ascii_lowercase();
    match name.as_str() {
        "a" => link_role(node),
        "g" => svg_has_accessible_name(forest, id, node).then_some(Role::Group),
        "image" => {
            // SVG-AAM role-img: an explicit empty `title` child makes the
            // image generic; a missing title child leaves the image role.
            let empty_title = forest.child_ids(id).iter().copied().find(|child| {
                forest
                    .node(*child)
                    .is_some_and(|child| local_eq(child, "title"))
            });
            if let Some(title) = empty_title {
                let mut raw = String::new();
                let mut stack = vec![title];
                while let Some(current) = stack.pop() {
                    if let Some(current_node) = forest.node(current) {
                        if crate::snapshot::is_text(current_node) {
                            raw.push_str(&current_node.text);
                            continue;
                        }
                        for child in forest.child_ids(current).iter().rev() {
                            stack.push(*child);
                        }
                    }
                }
                if flat(&raw).is_empty()
                    && attribute(node, "aria-label").is_none_or(|value| flat(value).is_empty())
                {
                    return None;
                }
            }
            Some(Role::Image)
        }
        "svg" => Some(Role::GraphicsDocument),
        "circle" | "ellipse" | "line" | "path" | "polygon" | "polyline" | "rect" | "use" => {
            svg_has_accessible_name(forest, id, node).then_some(Role::GraphicsSymbol)
        }
        _ => None,
    }
}

fn non_empty_attribute(node: &SnapshotNode, name: &str) -> bool {
    attribute(node, name).is_some_and(|value| !flat(value).is_empty())
}

/// Whether resource attributes make an `img` render an image.
fn img_has_source(node: &SnapshotNode) -> bool {
    ["src", "srcset"]
        .iter()
        .any(|name| attribute(node, name).is_some_and(|value| !value.trim().is_empty()))
}

/// Whether any `aria-labelledby` token resolves to an element whose flat text
/// or author name is non-empty.
fn labelledby_has_text(forest: &Forest<'_>, node: &SnapshotNode) -> bool {
    let Some(raw) = attribute(node, "aria-labelledby") else {
        return false;
    };
    raw.split_ascii_whitespace().any(|token| {
        forest.element_id(token).is_some_and(|target| {
            let mut stack = vec![target];
            while let Some(id) = stack.pop() {
                let Some(candidate) = forest.node(id) else {
                    continue;
                };
                if !flat(&candidate.text).is_empty() || non_empty_attribute(candidate, "aria-label")
                {
                    return true;
                }
                for child in forest.child_ids(id) {
                    stack.push(*child);
                }
            }
            false
        })
    })
}

/// HTML-AAM `el-img` / `el-img-empty-alt`: the element role, considering
/// rendered-source attributes and whether an empty `alt` is rescued by an
/// author naming source.
fn img_role_in_context(forest: &Forest<'_>, node: &SnapshotNode, _id: u32) -> Option<Role> {
    let alt_empty = attribute(node, "alt").is_some_and(|alt| flat(alt).is_empty());
    if alt_empty {
        if non_empty_attribute(node, "aria-label") || labelledby_has_text(forest, node) {
            return Some(Role::Image);
        }
        return None;
    }
    if attribute(node, "alt").is_some() || img_has_source(node) {
        return Some(Role::Image);
    }
    if non_empty_attribute(node, "title")
        || non_empty_attribute(node, "aria-label")
        || labelledby_has_text(forest, node)
    {
        return Some(Role::Image);
    }
    None
}

fn input_role(node: &SnapshotNode) -> Option<Role> {
    // HTML §4.10.5.1.2: the type attribute is an enumerated attribute whose
    // value is matched ASCII case-insensitively; a missing, empty, or
    // unrecognized value is the Text state. Canonicalizing first means an
    // invalid type still gets the text state's suggestions/combobox mapping.
    let state = input_state(input_type(node).as_deref().unwrap_or_default());
    match state {
        "button" | "submit" | "reset" | "image" => Some(Role::Button),
        "checkbox" => {
            if attribute(node, "switch").is_some() {
                Some(Role::Switch)
            } else {
                Some(Role::Checkbox)
            }
        }
        "radio" => Some(Role::Radio),
        "range" => Some(Role::Slider),
        "number" => Some(Role::SpinButton),
        // HTML-AAM maps these states to "no corresponding role" and this
        // model exposes that as no accessible object.
        "hidden" | "color" | "date" | "datetime-local" | "month" | "time" | "week" | "file" => None,
        // HTML-AAM also says password has no corresponding role, but every
        // platform mapping is a protected single-line text field, so the
        // closest ARIA projection is `textbox`.
        "password" => Some(Role::Textbox),
        text_state => {
            if has_suggestions(node) {
                Some(Role::Combobox)
            } else if text_state == "search" {
                Some(Role::Searchbox)
            } else {
                Some(Role::Textbox)
            }
        }
    }
}

/// Canonical HTML `input` state keyword, with every invalid value mapped to
/// the Text state.
fn input_state(raw: &str) -> &'static str {
    match raw {
        "hidden" => "hidden",
        "search" => "search",
        "tel" => "tel",
        "url" => "url",
        "email" => "email",
        "password" => "password",
        "date" => "date",
        "month" => "month",
        "week" => "week",
        "time" => "time",
        "datetime-local" => "datetime-local",
        "number" => "number",
        "range" => "range",
        "color" => "color",
        "checkbox" => "checkbox",
        "radio" => "radio",
        "file" => "file",
        "submit" => "submit",
        "image" => "image",
        "reset" => "reset",
        "button" => "button",
        _ => "text",
    }
}

fn has_suggestions(node: &SnapshotNode) -> bool {
    attribute(node, "list").is_some_and(|list| !list.is_empty())
}

fn input_type(node: &SnapshotNode) -> Option<String> {
    attribute(node, "type").map(str::to_ascii_lowercase)
}

/// HTML-AAM rows `el-select-listbox`/`el-select-combobox`: a `select` with a
/// `multiple` attribute or a `size` greater than 1 renders as a list box.
fn select_role(node: &SnapshotNode) -> Role {
    if attribute(node, "multiple").is_some() {
        return Role::Listbox;
    }
    let listbox = attribute(node, "size")
        .and_then(|size| size.trim().parse::<u32>().ok())
        .is_some_and(|size| size > 1);
    if listbox {
        Role::Listbox
    } else {
        Role::Combobox
    }
}

/// HTML-AAM rows `el-th-columnheader`/`el-th-rowheader`, context-free form.
/// Without a `scope` attribute a `th` is treated as a column header;
/// [`role_in_context`] runs the simplified first-row/first-column inference
/// instead.
fn th_role(node: &SnapshotNode) -> Role {
    let scope = attribute(node, "scope").map(str::to_ascii_lowercase);
    if matches!(scope.as_deref(), Some("row" | "rowgroup")) {
        Role::RowHeader
    } else {
        Role::ColumnHeader
    }
}

/// HTML-AAM rows `el-img` and `el-img-empty-alt`: an `img` whose `alt`
/// trims to the empty string is presentational unless an author name source
/// rescues it. The contextual form resolves `aria-labelledby` targets.
fn img_role(node: &SnapshotNode) -> Option<Role> {
    let alt_empty = attribute(node, "alt").is_some_and(|alt| flat(alt).is_empty());
    if alt_empty {
        if non_empty_attribute(node, "aria-label")
            || attribute(node, "aria-labelledby")
                .is_some_and(|raw| raw.split_ascii_whitespace().next().is_some())
        {
            return Some(Role::Image);
        }
        return None;
    }
    if attribute(node, "alt").is_some() || img_has_source(node) {
        return Some(Role::Image);
    }
    if non_empty_attribute(node, "title")
        || non_empty_attribute(node, "aria-label")
        || attribute(node, "aria-labelledby")
            .is_some_and(|raw| raw.split_ascii_whitespace().next().is_some())
    {
        return Some(Role::Image);
    }
    None
}

fn heading_tag_level(local_name: &str) -> Option<u8> {
    match local_name {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

fn aria_level(node: &SnapshotNode, default: u8) -> u8 {
    attribute(node, "aria-level")
        .and_then(|raw| raw.parse::<u8>().ok())
        .filter(|level| *level > 0)
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::{Role, aside_needs_name, mapped_role, role_in_context};
    use crate::snapshot::{Attribute, Forest, Snapshot, SnapshotNode};
    use crate::tree::accessibility_tree;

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
                .map(|(name, value)| Attribute {
                    name: (*name).to_owned(),
                    value: (*value).to_owned(),
                })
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

    fn role_at(nodes: &[SnapshotNode], id: u32) -> Option<Role> {
        let snapshot = Snapshot::new(nodes.to_vec()).ok()?;
        let forest = Forest::index(&snapshot);
        role_in_context(&forest, id)
    }

    fn aside_needs_name_at(nodes: &[SnapshotNode], id: u32) -> Option<bool> {
        let snapshot = Snapshot::new(nodes.to_vec()).ok()?;
        let forest = Forest::index(&snapshot);
        Some(aside_needs_name(&forest, id))
    }

    fn tree_of(nodes: Vec<SnapshotNode>) -> Vec<crate::AccessibleNode> {
        match Snapshot::new(nodes) {
            Ok(snapshot) => accessibility_tree(&snapshot),
            Err(_) => Vec::new(),
        }
    }

    fn role_and_name(tree: &[crate::AccessibleNode]) -> Option<(Role, String)> {
        tree.first().map(|node| (node.role, node.name.clone()))
    }

    // --- HTML-AAM el-html and document-structure roles ---

    #[test]
    fn document_element_maps_to_the_document_role() {
        assert_eq!(
            mapped_role(&element(1, None, "html", &[])),
            Some(Role::Document)
        );
        // The explicit token wins, on any element and over the native row.
        assert_eq!(
            mapped_role(&element(1, None, "div", &[("role", "document")])),
            Some(Role::Document)
        );
        assert_eq!(
            mapped_role(&element(1, None, "html", &[("role", "generic")])),
            Some(Role::Generic)
        );
    }

    // --- input type states (HTML-AAM §3.5.58-§3.5.80) ---

    #[test]
    fn input_type_keywords_are_matched_case_insensitively() {
        let cases = [
            ("CHECKBOX", Some(Role::Checkbox)),
            ("Range", Some(Role::Slider)),
            ("EMAIL", Some(Role::Textbox)),
            ("Submit", Some(Role::Button)),
            // HTML enumerated attributes do not trim, so a padded keyword is
            // invalid and takes the Text state.
            (" Search", Some(Role::Textbox)),
            ("bogus", Some(Role::Textbox)),
        ];
        for (kind, expected) in cases {
            let node = element(1, None, "input", &[("type", kind)]);
            assert_eq!(mapped_role(&node), expected, "type={kind}");
        }
    }

    #[test]
    fn invalid_input_type_keeps_the_text_state_suggestions_mapping() {
        // A `list` attribute adds the combobox mapping regardless of whether
        // the type value is a valid text-state keyword.
        for kind in ["bogus", "", "text", "search", "tel", "url", "email"] {
            let node = element(1, None, "input", &[("type", kind), ("list", "dl")]);
            assert_eq!(mapped_role(&node), Some(Role::Combobox), "type={kind}");
        }
        // Missing type is the Text state too.
        let listed = element(1, None, "input", &[("list", "dl")]);
        assert_eq!(mapped_role(&listed), Some(Role::Combobox));
        // States HTML-AAM maps to no corresponding role ignore `list`.
        for kind in ["file", "hidden", "color", "date"] {
            let node = element(1, None, "input", &[("type", kind), ("list", "dl")]);
            assert_eq!(mapped_role(&node), None, "type={kind}");
        }
        // Password is projected as a protected textbox; a suggestions source
        // does not apply to it.
        let password = element(1, None, "input", &[("type", "password"), ("list", "dl")]);
        assert_eq!(mapped_role(&password), Some(Role::Textbox));
    }

    #[test]
    fn input_combobox_only_when_the_datalist_exists() {
        let nodes = vec![
            element(
                1,
                None,
                "input",
                &[("id", "q"), ("type", "email"), ("list", "dl")],
            ),
            element(2, None, "datalist", &[("id", "dl")]),
            element(3, None, "input", &[("type", "search"), ("list", "missing")]),
            element(4, None, "input", &[("type", "bogus"), ("list", "missing")]),
            element(5, None, "input", &[("type", "text"), ("list", "div")]),
            element(6, None, "div", &[("id", "div")]),
        ];
        assert_eq!(role_at(&nodes, 1), Some(Role::Combobox));
        assert_eq!(role_at(&nodes, 3), Some(Role::Searchbox));
        assert_eq!(role_at(&nodes, 4), Some(Role::Textbox));
        // A non-datalist target is not a suggestions source.
        assert_eq!(role_at(&nodes, 5), Some(Role::Textbox));
    }

    // --- explicit roles beat host-language refinements (WAI-ARIA §8.5) ---

    #[test]
    fn explicit_role_wins_over_context_rules() {
        let nodes = vec![
            element(
                1,
                None,
                "input",
                &[("type", "text"), ("list", "missing"), ("role", "combobox")],
            ),
            element(2, None, "article", &[]),
            element(3, Some(2), "header", &[("role", "banner")]),
            element(4, None, "table", &[("role", "grid")]),
            element(5, Some(4), "tr", &[]),
            element(6, Some(5), "td", &[("role", "cell")]),
            element(7, Some(5), "th", &[("role", "cell")]),
        ];
        assert_eq!(role_at(&nodes, 1), Some(Role::Combobox));
        assert_eq!(role_at(&nodes, 3), Some(Role::Banner));
        assert_eq!(role_at(&nodes, 6), Some(Role::Cell));
        assert_eq!(role_at(&nodes, 7), Some(Role::Cell));
    }

    // --- table roles and header-cell inference (HTML-AAM §3.5.127-§3.5.141) ---

    #[test]
    fn th_scope_keywords_select_the_header_axis() {
        let cases = [
            ("col", Role::ColumnHeader),
            ("colgroup", Role::ColumnHeader),
            ("row", Role::RowHeader),
            ("rowgroup", Role::RowHeader),
            // `auto` and invalid values are the automatic inference default,
            // which is a column header without table context.
            ("auto", Role::ColumnHeader),
            ("bogus", Role::ColumnHeader),
        ];
        for (scope, expected) in cases {
            let node = element(1, None, "th", &[("scope", scope)]);
            assert_eq!(mapped_role(&node), Some(expected), "scope={scope}");
        }
    }

    #[test]
    fn table_header_inference_uses_row_and_column_position() {
        let nodes = vec![
            element(1, None, "table", &[]),
            element(2, Some(1), "tbody", &[]),
            element(3, Some(2), "tr", &[]),
            element(4, Some(3), "th", &[]),
            element(5, Some(3), "td", &[]),
            element(6, Some(2), "tr", &[]),
            element(7, Some(6), "th", &[]),
            element(8, Some(6), "td", &[]),
            element(9, Some(6), "td", &[]),
            element(10, Some(6), "th", &[]),
        ];
        // First row: th is a column header, td is a data cell.
        assert_eq!(role_at(&nodes, 4), Some(Role::ColumnHeader));
        assert_eq!(role_at(&nodes, 5), Some(Role::Cell));
        // Later row: leading th is a row header.
        assert_eq!(role_at(&nodes, 7), Some(Role::RowHeader));
        assert_eq!(role_at(&nodes, 8), Some(Role::Cell));
        // A th that is neither in the first row nor the first column is not a
        // header cell.
        assert_eq!(role_at(&nodes, 10), Some(Role::Cell));
        // A leading thead consumes the first row, so the first tbody row's
        // leading th is a row header rather than a column header.
        let headed = vec![
            element(1, None, "table", &[]),
            element(2, Some(1), "thead", &[]),
            element(3, Some(2), "tr", &[]),
            element(4, Some(3), "th", &[]),
            element(5, Some(1), "tbody", &[]),
            element(6, Some(5), "tr", &[]),
            element(7, Some(6), "th", &[]),
            element(8, Some(6), "td", &[]),
        ];
        assert_eq!(role_at(&headed, 4), Some(Role::ColumnHeader));
        assert_eq!(role_at(&headed, 7), Some(Role::RowHeader));
    }

    #[test]
    fn grid_and_treegrid_data_cells_are_gridcells() {
        for table_role in ["grid", "treegrid"] {
            let nodes = vec![
                element(1, None, "table", &[("role", table_role)]),
                element(2, Some(1), "tr", &[]),
                element(3, Some(2), "th", &[]),
                element(4, Some(2), "td", &[]),
                element(5, Some(1), "tr", &[]),
                element(6, Some(5), "th", &[]),
                element(7, Some(5), "td", &[]),
                element(8, Some(5), "td", &[]),
            ];
            assert_eq!(role_at(&nodes, 3), Some(Role::ColumnHeader), "{table_role}");
            assert_eq!(role_at(&nodes, 4), Some(Role::GridCell), "{table_role}");
            assert_eq!(role_at(&nodes, 6), Some(Role::RowHeader), "{table_role}");
            assert_eq!(role_at(&nodes, 7), Some(Role::GridCell), "{table_role}");
            assert_eq!(role_at(&nodes, 8), Some(Role::GridCell), "{table_role}");
        }
        // An implicit table keeps `cell` for its data cells.
        let implicit = vec![
            element(1, None, "table", &[]),
            element(2, Some(1), "tr", &[]),
            element(3, Some(2), "th", &[]),
            element(4, Some(2), "td", &[]),
        ];
        assert_eq!(role_at(&implicit, 4), Some(Role::Cell));
    }

    #[test]
    fn gridcell_name_characteristics_and_names() {
        assert!(Role::GridCell.allows_name_from_content());
        assert!(!Role::Grid.allows_name_from_content());
        assert!(!Role::TreeGrid.allows_name_from_content());
        assert!(!Role::Paragraph.allows_name_from_content());
        assert_eq!(Role::Grid.name(), "grid");
        assert_eq!(Role::TreeGrid.name(), "treegrid");
        assert_eq!(Role::GridCell.name(), "gridcell");
        assert_eq!(Role::Subscript.name(), "subscript");
        assert_eq!(Role::Superscript.name(), "superscript");
    }

    // --- landmark and sectioning scopes (HTML-AAM §3.5.9-§3.5.52) ---

    #[test]
    fn landmark_roles_and_their_scopes() {
        let cases = [
            ("main", Role::Main),
            ("nav", Role::Navigation),
            ("search", Role::Search),
            ("form", Role::Form),
            ("section", Role::Region),
            ("header", Role::Banner),
            ("footer", Role::ContentInfo),
            ("aside", Role::Complementary),
        ];
        for (local, role) in cases {
            let node = element(1, None, local, &[]);
            assert_eq!(mapped_role(&node), Some(role), "element {local}");
            assert!(role.is_landmark(), "role {}", role.name());
        }
        for role in [
            Role::Button,
            Role::Dialog,
            Role::SectionHeader,
            Role::SectionFooter,
            Role::Grid,
            Role::Generic,
        ] {
            assert!(!role.is_landmark(), "role {}", role.name());
        }
    }

    #[test]
    fn header_and_footer_scope_to_main_and_sectioning_content() {
        let nodes = vec![
            element(1, None, "body", &[]),
            element(2, Some(1), "header", &[]),
            element(3, Some(1), "footer", &[]),
            element(4, Some(1), "main", &[]),
            element(5, Some(4), "header", &[]),
            element(6, Some(4), "footer", &[]),
            element(7, Some(1), "article", &[]),
            element(8, Some(7), "header", &[]),
            element(9, Some(7), "footer", &[]),
            element(10, Some(1), "blockquote", &[]),
            element(11, Some(10), "header", &[]),
            element(12, Some(10), "footer", &[]),
        ];
        assert_eq!(role_at(&nodes, 2), Some(Role::Banner));
        assert_eq!(role_at(&nodes, 3), Some(Role::ContentInfo));
        // main is its own HTML-AAM scope: sectionheader/sectionfooter.
        assert_eq!(role_at(&nodes, 5), Some(Role::SectionHeader));
        assert_eq!(role_at(&nodes, 6), Some(Role::SectionFooter));
        // Sectioning content behaves the same way.
        assert_eq!(role_at(&nodes, 8), Some(Role::SectionHeader));
        assert_eq!(role_at(&nodes, 9), Some(Role::SectionFooter));
        // Other sectioning roots have no landmark mapping.
        assert_eq!(role_at(&nodes, 11), None);
        assert_eq!(role_at(&nodes, 12), None);
    }

    #[test]
    fn aside_scoped_to_main_or_body_never_needs_a_name() {
        let nodes = vec![
            element(1, None, "body", &[]),
            element(2, Some(1), "main", &[]),
            element(3, Some(2), "aside", &[]),
            element(4, Some(1), "article", &[]),
            element(5, Some(4), "aside", &[]),
            element(6, Some(1), "aside", &[]),
            element(7, Some(1), "blockquote", &[]),
            element(8, Some(7), "aside", &[]),
        ];
        assert_eq!(aside_needs_name_at(&nodes, 3), Some(false));
        assert_eq!(aside_needs_name_at(&nodes, 5), Some(true));
        assert_eq!(aside_needs_name_at(&nodes, 6), Some(false));
        assert_eq!(aside_needs_name_at(&nodes, 8), Some(false));
        // In the tree an unnamed aside inside main stays complementary.
        let tree = tree_of(vec![
            element(1, None, "main", &[]),
            element(2, Some(1), "aside", &[]),
        ]);
        let aside = tree
            .first()
            .and_then(|main| main.children.iter().find(|node| node.id == 2));
        assert_eq!(aside.map(|node| node.role), Some(Role::Complementary));
    }

    // --- name-prohibited roles (WAI-ARIA 1.2 §5.2.8.6) ---

    #[test]
    fn link_and_summary_follow_the_html_aam_element_rows() {
        // HTML-AAM rows `el-a`/`el-area`: any `href` makes a link, including
        // the empty URL that addresses the document itself (WHATWG HTML
        // §4.6.5). WPT `accname/name/comp_label.html` "label valid on link
        // element" uses `href=""`.
        let nodes = vec![element(
            1,
            None,
            "a",
            &[("href", ""), ("aria-label", "label")],
        )];
        assert_eq!(role_at(&nodes, 1), Some(Role::Link));
        let area = vec![element(1, None, "area", &[("href", "")])];
        assert_eq!(role_at(&area, 1), Some(Role::Link));
        // A missing `href` stays a non-link anchor.
        let anchor = vec![element(1, None, "a", &[("aria-label", "label")])];
        assert_eq!(role_at(&anchor, 1), None);
        // HTML-AAM row `el-summary`: the details disclosure control is a
        // button, so it takes its name from the subtree.
        let nodes = vec![
            element(1, None, "details", &[]),
            element(2, Some(1), "summary", &[("title", "title")]),
            text(3, 2, "contents"),
        ];
        assert_eq!(role_at(&nodes, 2), Some(Role::Button));
        let tree = tree_of(nodes);
        let summary = tree
            .first()
            .and_then(|details| details.children.iter().find(|node| node.id == 2));
        assert_eq!(
            summary.map(|node| (node.role, node.name.as_str())),
            Some((Role::Button, "contents"))
        );
    }

    #[test]
    fn native_name_prohibited_elements_reject_the_name() {
        let cases = [
            ("code", Role::Code),
            ("del", Role::Deletion),
            ("em", Role::Emphasis),
            ("ins", Role::Insertion),
            ("strong", Role::Strong),
            ("sub", Role::Subscript),
            ("sup", Role::Superscript),
        ];
        for (local, role) in cases {
            let tree = tree_of(vec![element(
                1,
                None,
                local,
                &[("aria-label", "ignored"), ("title", "ignored")],
            )]);
            assert_eq!(
                role_and_name(&tree),
                Some((role, String::new())),
                "element {local}"
            );
        }
        // A normal control still takes the same sources.
        let kept = tree_of(vec![element(1, None, "button", &[("aria-label", "kept")])]);
        assert_eq!(
            role_and_name(&kept),
            Some((Role::Button, "kept".to_owned()))
        );
    }

    #[test]
    fn explicit_name_prohibited_roles_reject_the_name() {
        let cases = [
            ("caption", Role::Caption),
            ("code", Role::Code),
            ("deletion", Role::Deletion),
            ("emphasis", Role::Emphasis),
            ("generic", Role::Generic),
            ("insertion", Role::Insertion),
            ("paragraph", Role::Paragraph),
            ("strong", Role::Strong),
            ("subscript", Role::Subscript),
            ("superscript", Role::Superscript),
        ];
        for (token, role) in cases {
            // AccName §4.3.2 step 1: prohibition precedes every name source,
            // so `aria-labelledby` and `title` are rejected as well.
            let tree = tree_of(vec![
                element(
                    1,
                    None,
                    "div",
                    &[
                        ("role", token),
                        ("aria-label", "ignored"),
                        ("aria-labelledby", "ref"),
                        ("title", "ignored"),
                    ],
                ),
                element(2, None, "span", &[("id", "ref")]),
                text(3, 2, "referenced"),
            ]);
            assert_eq!(
                role_and_name(&tree),
                Some((role, String::new())),
                "role={token}"
            );
        }
    }

    #[test]
    fn name_prohibited_set_matches_aria_1_2() {
        let prohibited = [
            Role::Caption,
            Role::Code,
            Role::Deletion,
            Role::Emphasis,
            Role::Generic,
            Role::Insertion,
            Role::Paragraph,
            Role::Strong,
            Role::Subscript,
            Role::Superscript,
        ];
        for role in prohibited {
            assert!(role.prohibits_naming(), "role {}", role.name());
        }
        let named = [
            Role::Button,
            Role::Cell,
            Role::ColumnHeader,
            Role::GridCell,
            Role::Heading { level: 2 },
            Role::Image,
            Role::Link,
            Role::Row,
            Role::RowHeader,
            Role::Table,
            Role::Region,
            Role::Grid,
        ];
        for role in named {
            assert!(!role.prohibits_naming(), "role {}", role.name());
        }
    }
}
