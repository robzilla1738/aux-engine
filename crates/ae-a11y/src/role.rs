//! Role map for the five roles this crate exposes.
//!
//! Spec: HTML-AAM for `button`, `a` with `href`, `h1`–`h6`, `input`/`textarea`,
//! and `img`, plus ARIA `button`, `link`, `heading`, `textbox`, and `img`.
//! The public role for `img` is `image`.

use crate::snapshot::{SnapshotNode, attribute, flat, local_eq};

/// Mapped accessibility role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `button`, or `input` of type `button`, `submit`, or `reset`.
    Button,
    /// `a` with `href`, or `role="link"`.
    Link,
    /// `h1`–`h6`, or `role="heading"`.
    Heading {
        /// 1 for `h1`, through 6 for `h6`. `role="heading"` defaults to 2.
        level: u8,
    },
    /// `textarea`, or a text-like `input`.
    Textbox,
    /// `img`, or `role="img"`.
    Image,
}

enum Explicit {
    Absent,
    Presentational,
    Role(Role),
}

/// Role for `node`, if it is one of button, link, heading, textbox, or image.
///
/// An explicit ARIA role wins over the HTML local name. `presentation` and
/// `none` remove the node. An `img` with `alt=""` and no author name is
/// presentational.
#[must_use]
pub fn mapped_role(node: &SnapshotNode) -> Option<Role> {
    match explicit_role(node) {
        Explicit::Role(role) => Some(role),
        Explicit::Presentational => None,
        Explicit::Absent => native_role(node),
    }
}

pub(crate) fn role_name(role: Role) -> &'static str {
    match role {
        Role::Button => "button",
        Role::Link => "link",
        Role::Heading { .. } => "heading",
        Role::Textbox => "textbox",
        Role::Image => "image",
    }
}

pub(crate) fn role_level(role: Role) -> u8 {
    match role {
        Role::Heading { level } => level,
        Role::Button | Role::Link | Role::Textbox | Role::Image => 0,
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
            "img" | "image" => Role::Image,
            "presentation" | "none" => return Explicit::Presentational,
            _ => continue,
        };
        return Explicit::Role(role);
    }
    Explicit::Absent
}

fn native_role(node: &SnapshotNode) -> Option<Role> {
    if local_eq(node, "button") {
        return Some(Role::Button);
    }
    if local_eq(node, "a") && attribute(node, "href").is_some_and(|href| !href.is_empty()) {
        return Some(Role::Link);
    }
    if let Some(level) = heading_tag_level(&node.local_name) {
        return Some(Role::Heading { level });
    }
    if local_eq(node, "textarea") {
        return Some(Role::Textbox);
    }
    if local_eq(node, "input") {
        return input_role(node);
    }
    if local_eq(node, "img") {
        return img_role(node);
    }
    None
}

fn input_role(node: &SnapshotNode) -> Option<Role> {
    let kind = attribute(node, "type")
        .unwrap_or("text")
        .to_ascii_lowercase();
    match kind.as_str() {
        "button" | "submit" | "reset" => Some(Role::Button),
        "" | "text" | "search" | "email" | "tel" | "url" | "password" => Some(Role::Textbox),
        _ => None,
    }
}

fn img_role(node: &SnapshotNode) -> Option<Role> {
    if attribute(node, "alt") == Some("") && !has_author_name(node) {
        None
    } else {
        Some(Role::Image)
    }
}

fn has_author_name(node: &SnapshotNode) -> bool {
    attribute(node, "aria-label").is_some_and(|value| !flat(value).is_empty())
        || attribute(node, "aria-labelledby")
            .is_some_and(|value| value.split_ascii_whitespace().next().is_some())
}

fn heading_tag_level(local_name: &str) -> Option<u8> {
    match local_name.to_ascii_lowercase().as_str() {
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
