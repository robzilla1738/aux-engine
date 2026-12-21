//! Host-side decoding of child-reported accessibility roles.
//!
//! The child owns the document, so it computes the `ae-a11y` tree and ships
//! `Role::name()` strings on the wire. Rebuilding the host's typed [`Role`]
//! from that name keeps the role vocabulary one closed set without coupling the
//! wire schema to `ae-a11y`.

use ae_a11y::Role;

/// Decodes a child-reported ARIA/HTML-AAM role name and heading level.
///
/// Returns `None` for names outside the engine's role vocabulary instead of
/// inventing a role.
#[must_use]
pub(super) fn role_from_wire(name: &str, level: u8) -> Option<Role> {
    let role = match name {
        "button" => Role::Button,
        "link" => Role::Link,
        "heading" => Role::Heading {
            level: if (1..=6).contains(&level) { level } else { 2 },
        },
        "document" => Role::Document,
        "textbox" => Role::Textbox,
        "searchbox" => Role::Searchbox,
        "image" => Role::Image,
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
        "html-cite" => Role::HtmlCite,
        _ => return None,
    };
    Some(role)
}

#[cfg(test)]
mod tests {
    use ae_a11y::Role;

    use super::role_from_wire;

    #[test]
    #[allow(clippy::too_many_lines)]
    fn every_role_name_decodes_and_round_trips() {
        let roles = [
            (Role::Button, 0),
            (Role::Link, 0),
            (Role::Heading { level: 1 }, 1),
            (Role::Heading { level: 6 }, 6),
            (Role::Document, 0),
            (Role::Textbox, 0),
            (Role::Searchbox, 0),
            (Role::Image, 0),
            (Role::Checkbox, 0),
            (Role::Radio, 0),
            (Role::Combobox, 0),
            (Role::Listbox, 0),
            (Role::Option, 0),
            (Role::Slider, 0),
            (Role::SpinButton, 0),
            (Role::List, 0),
            (Role::ListItem, 0),
            (Role::Table, 0),
            (Role::Row, 0),
            (Role::RowGroup, 0),
            (Role::Cell, 0),
            (Role::ColumnHeader, 0),
            (Role::RowHeader, 0),
            (Role::Grid, 0),
            (Role::TreeGrid, 0),
            (Role::GridCell, 0),
            (Role::Caption, 0),
            (Role::Code, 0),
            (Role::Deletion, 0),
            (Role::Emphasis, 0),
            (Role::Generic, 0),
            (Role::Insertion, 0),
            (Role::Paragraph, 0),
            (Role::Strong, 0),
            (Role::Subscript, 0),
            (Role::Superscript, 0),
            (Role::Group, 0),
            (Role::Figure, 0),
            (Role::Dialog, 0),
            (Role::Separator, 0),
            (Role::Status, 0),
            (Role::Progressbar, 0),
            (Role::Meter, 0),
            (Role::Main, 0),
            (Role::Navigation, 0),
            (Role::Banner, 0),
            (Role::ContentInfo, 0),
            (Role::Complementary, 0),
            (Role::Region, 0),
            (Role::Form, 0),
            (Role::Search, 0),
            (Role::Article, 0),
            (Role::SectionHeader, 0),
            (Role::SectionFooter, 0),
            (Role::Alert, 0),
            (Role::AlertDialog, 0),
            (Role::Application, 0),
            (Role::Blockquote, 0),
            (Role::Comment, 0),
            (Role::Definition, 0),
            (Role::Feed, 0),
            (Role::GraphicsDocument, 0),
            (Role::GraphicsSymbol, 0),
            (Role::Log, 0),
            (Role::Mark, 0),
            (Role::Marquee, 0),
            (Role::Math, 0),
            (Role::Menu, 0),
            (Role::Menubar, 0),
            (Role::Menuitem, 0),
            (Role::MenuitemCheckbox, 0),
            (Role::MenuitemRadio, 0),
            (Role::Note, 0),
            (Role::Radiogroup, 0),
            (Role::Scrollbar, 0),
            (Role::Switch, 0),
            (Role::Tab, 0),
            (Role::Tablist, 0),
            (Role::Tabpanel, 0),
            (Role::Term, 0),
            (Role::Time, 0),
            (Role::Timer, 0),
            (Role::Toolbar, 0),
            (Role::Tooltip, 0),
            (Role::Tree, 0),
            (Role::TreeItem, 0),
            (Role::HtmlCite, 0),
        ];
        for (role, level) in roles {
            let decoded = role_from_wire(role.name(), level);
            assert_eq!(decoded, Some(role), "role name {}", role.name());
        }
        assert_eq!(role_from_wire("not-a-role", 0), None);
        assert_eq!(
            role_from_wire("heading", 0),
            Some(Role::Heading { level: 2 })
        );
        assert_eq!(
            role_from_wire("heading", 9),
            Some(Role::Heading { level: 2 })
        );
    }
}
