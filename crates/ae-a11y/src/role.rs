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
//! [`crate::tree::accessibility_tree`] applies those refinements; see
//! [`crate::role_in_context`].

use crate::snapshot::{Forest, SnapshotNode, attribute, flat, local_eq};

/// Mapped accessibility role.
///
/// Variants follow the ARIA 1.2 §5.4 role names. `Image` serializes as
/// `image` (the ARIA 1.3 spelling; HTML-AAM maps `img` to "image or img").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `button`, or `input` of type `button`, `submit`, `reset`, or `image`.
    Button,
    /// `a` or `area` with `href`, or `role="link"`.
    Link,
    /// `h1`–`h6`, or `role="heading"`.
    Heading {
        /// 1 for `h1`, through 6 for `h6`. `role="heading"` defaults to 2.
        level: u8,
    },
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
    /// `caption` or `figcaption`, or `role="caption"`. Name prohibited.
    Caption,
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
            Role::Caption => "caption",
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
                | Role::Heading { .. }
                | Role::Link
                | Role::Option
                | Role::Radio
                | Role::Row
                | Role::RowHeader
        )
    }

    /// Whether naming is prohibited at the root per WAI-ARIA 1.2 §5.2.8.6 and
    /// `AccName` §4.3.2 step 1. Prohibition never applies inside a traversal.
    pub(crate) fn prohibits_naming(self) -> bool {
        matches!(self, Role::Caption)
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

/// Full contextual mapping used by the tree builder. `mapped` is the
/// context-free result for the same node.
///
/// Applies, per HTML-AAM:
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
pub(crate) fn role_in_context(forest: &Forest<'_>, id: u32) -> Option<Role> {
    let node = forest.node(id)?;
    let mapped = mapped_role(node)?;
    if local_eq(node, "input") && matches!(mapped, Role::Combobox) && !has_datalist(forest, node) {
        return Some(text_like_fallback(node));
    }
    if local_eq(node, "header") && matches!(mapped, Role::Banner) {
        return header_footer_role(forest, id, Role::Banner, Role::SectionHeader);
    }
    if local_eq(node, "footer") && matches!(mapped, Role::ContentInfo) {
        return header_footer_role(forest, id, Role::ContentInfo, Role::SectionFooter);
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
        Scope::MainOrSectioning => Some(section_scoped),
        Scope::OtherRoot => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// No sectioning ancestor, or the nearest one is `body`/`html`.
    Body,
    /// Nearest sectioning ancestor is `main` or sectioning content
    /// (`article`, `aside`, `nav`, `section`).
    MainOrSectioning,
    /// Nearest sectioning root is `blockquote`, `details`, `dialog`,
    /// `fieldset`, `figure`, or `td`.
    OtherRoot,
}

/// Nearest sectioning scope of `id`, per the HTML sectioning content and
/// sectioning root categories (WHATWG HTML §3.2.5.2.6/§3.2.5.2.7).
pub(crate) fn nearest_scope(forest: &Forest<'_>, id: u32) -> Scope {
    let mut cursor = forest.parent_of(id);
    while let Some(ancestor) = cursor {
        let Some(node) = forest.node(ancestor) else {
            break;
        };
        if local_eq(node, "main")
            || local_eq(node, "article")
            || local_eq(node, "aside")
            || local_eq(node, "nav")
            || local_eq(node, "section")
        {
            return Scope::MainOrSectioning;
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
pub(crate) fn aside_needs_name(forest: &Forest<'_>, id: u32) -> bool {
    matches!(nearest_scope(forest, id), Scope::MainOrSectioning)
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
    if input_type(node).as_deref() == Some("search") {
        Role::Searchbox
    } else {
        Role::Textbox
    }
}

fn explicit_role(node: &SnapshotNode) -> Explicit {
    let Some(raw) = attribute(node, "role") else {
        return Explicit::Absent;
    };
    for token in raw.split_ascii_whitespace() {
        let token = token.to_ascii_lowercase();
        let role = match token.as_str() {
            "button" => Role::Button,
            "link" => Role::Link,
            "heading" => Role::Heading {
                level: aria_level(node, 2),
            },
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
            "list" => Role::List,
            "listitem" => Role::ListItem,
            "table" => Role::Table,
            "row" => Role::Row,
            "rowgroup" => Role::RowGroup,
            "cell" => Role::Cell,
            "columnheader" => Role::ColumnHeader,
            "rowheader" => Role::RowHeader,
            "caption" => Role::Caption,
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
            "presentation" | "none" => return Explicit::Presentational,
            _ => continue,
        };
        return Explicit::Role(role);
    }
    Explicit::Absent
}

fn native_role(node: &SnapshotNode) -> Option<Role> {
    let name = node.local_name.to_ascii_lowercase();
    match name.as_str() {
        "button" => Some(Role::Button),
        "a" | "area" => link_role(node),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            heading_tag_level(&name).map(|level| Role::Heading { level })
        }
        "textarea" => Some(Role::Textbox),
        "input" => input_role(node),
        "img" => img_role(node),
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
        _ => None,
    }
}

fn link_role(node: &SnapshotNode) -> Option<Role> {
    if attribute(node, "href").is_some_and(|href| !href.is_empty()) {
        Some(Role::Link)
    } else {
        None
    }
}

fn input_role(node: &SnapshotNode) -> Option<Role> {
    let kind = input_type(node).unwrap_or_else(|| "text".to_owned());
    match kind.as_str() {
        "button" | "submit" | "reset" | "image" => Some(Role::Button),
        "checkbox" => Some(Role::Checkbox),
        "radio" => Some(Role::Radio),
        "range" => Some(Role::Slider),
        "number" => Some(Role::SpinButton),
        "hidden" | "color" | "date" | "datetime-local" | "month" | "time" | "week" | "file" => None,
        text_like => {
            let combobox_candidate =
                matches!(text_like, "" | "text" | "search" | "tel" | "url" | "email")
                    && attribute(node, "list").is_some_and(|list| !list.is_empty());
            if combobox_candidate {
                Some(Role::Combobox)
            } else if text_like == "search" {
                Some(Role::Searchbox)
            } else {
                // HTML §4.10.5.1.2: a missing, empty, or invalid type value
                // is the Text state.
                Some(Role::Textbox)
            }
        }
    }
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

/// HTML-AAM rows `el-th-columnheader`/`el-th-rowheader`. Without a `scope`
/// attribute a `th` is treated as a column header; the full HTML table
/// header-cell inference algorithm (WHATWG HTML §4.9.12.3) is not
/// implemented.
fn th_role(node: &SnapshotNode) -> Role {
    let scope = attribute(node, "scope").map(str::to_ascii_lowercase);
    if matches!(scope.as_deref(), Some("row" | "rowgroup")) {
        Role::RowHeader
    } else {
        Role::ColumnHeader
    }
}

/// HTML-AAM rows `el-img` and `el-img-empty-alt`: an `img` whose `alt`
/// trims to the empty string is presentational.
fn img_role(node: &SnapshotNode) -> Option<Role> {
    let alt_empty = attribute(node, "alt").is_some_and(|alt| flat(alt).is_empty());
    if alt_empty { None } else { Some(Role::Image) }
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
