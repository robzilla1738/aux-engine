//! Spec: CSS 2.2 §17.2.1. Repair the projected child list after boxless
//! elements have been flattened and before layout measures table tracks.
//! The source DOM and its style map remain unchanged.

use super::{
    ComputedStyle, OwnedElement, OwnedNode, PropertyValue, anonymous_style, is_run_in_display,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Table,
    Group,
    Row,
    Cell,
    Caption,
    ColumnGroup,
    Column,
    Other,
}

impl Role {
    fn of(style: &ComputedStyle) -> Self {
        let Some(PropertyValue::Keyword(display)) = style.get("display") else {
            return Self::Other;
        };
        match display.as_str() {
            "table" | "inline-table" => Self::Table,
            "table-row-group" | "table-header-group" | "table-footer-group" => Self::Group,
            "table-row" => Self::Row,
            "table-cell" => Self::Cell,
            "table-caption" => Self::Caption,
            "table-column-group" => Self::ColumnGroup,
            "table-column" => Self::Column,
            _ => Self::Other,
        }
    }

    fn internal_or_caption(self) -> bool {
        !matches!(self, Self::Table | Self::Other)
    }

    fn tabular_container(self) -> bool {
        matches!(self, Self::Table | Self::Group | Self::Row)
    }

    fn proper_descendant(self, child: Self) -> bool {
        match self {
            Self::Table => child.internal_or_caption(),
            Self::Group => matches!(child, Self::Row | Self::Cell),
            Self::Row => child == Self::Cell,
            _ => false,
        }
    }

    /// Spec: CSS 2.2 §17.2.1 steps 2–3. A generated wrapper gets its own
    /// pass, so loose cells under a flow parent acquire both table and row.
    fn wraps(self, child: Self) -> bool {
        match self {
            Self::Table => !child.internal_or_caption() || child == Self::Cell,
            Self::Group => child != Self::Row,
            Self::Row => child != Self::Cell,
            _ => child.internal_or_caption(),
        }
    }
}

fn child_role(child: &OwnedNode) -> Role {
    let (OwnedNode::Element(element) | OwnedNode::Anonymous(element)) = child else {
        return Role::Other;
    };
    // Out-of-flow elements participate in fixup as zero-size inline boxes.
    if matches!(element.style.get("position"), Some(PropertyValue::Keyword(p)) if matches!(p.as_str(), "absolute" | "fixed"))
    {
        return Role::Other;
    }
    Role::of(&element.style)
}

fn whitespace(child: &OwnedNode) -> bool {
    matches!(child, OwnedNode::Text(text) if ae_layout::is_document_white_space(&text.data))
}

/// Spec: CSS 2.2 §17.2.1 step 1. Ignore only whitespace between table
/// parts or at a tabular boundary adjacent to a proper descendant. An
/// inline run of real text keeps its spaces, including nonbreaking spaces.
fn suppress_space(parent: Role, before: Option<Role>, after: Option<Role>) -> bool {
    if before.is_some_and(Role::internal_or_caption) && after.is_some_and(Role::internal_or_caption)
    {
        return true;
    }
    parent.tabular_container()
        && before.is_none_or(|role| parent.proper_descendant(role))
        && after.is_none_or(|role| parent.proper_descendant(role))
}

pub(super) fn normalize(parent: &mut OwnedElement) {
    let role = Role::of(&parent.style);
    match role {
        Role::Column => return parent.children.clear(),
        Role::ColumnGroup => {
            parent
                .children
                .retain(|child| child_role(child) == Role::Column);
            return;
        }
        _ => {}
    }
    if !role.tabular_container()
        && !parent
            .children
            .iter()
            .any(|child| child_role(child).internal_or_caption())
    {
        return;
    }

    let mut children = std::mem::take(&mut parent.children).into_iter().peekable();
    let mut run = Vec::new();
    let mut before = None;
    while let Some(child) = children.next() {
        if whitespace(&child) {
            let mut spaces = vec![child];
            while children.peek().is_some_and(whitespace) {
                spaces.extend(children.next());
            }
            if suppress_space(role, before, children.peek().map(child_role)) {
                continue;
            }
            if role.tabular_container() {
                run.extend(spaces);
            } else {
                flush(parent, role, &mut run);
                parent.children.extend(spaces);
            }
            continue;
        }
        let current = child_role(&child);
        if role.wraps(current) {
            run.push(child);
        } else {
            flush(parent, role, &mut run);
            parent.children.push(child);
        }
        before = Some(current);
    }
    flush(parent, role, &mut run);
}

fn flush(parent: &mut OwnedElement, role: Role, run: &mut Vec<OwnedNode>) {
    if run.is_empty() {
        return;
    }
    let display = match role {
        Role::Table | Role::Group => "table-row",
        Role::Row => "table-cell",
        _ if match parent.style.get("display") {
            None => true,
            Some(PropertyValue::Keyword(display)) => {
                display == "inline" || is_run_in_display(&parent.style)
            }
            Some(_) => false,
        } =>
        {
            "inline-table"
        }
        _ => "table",
    };
    // Row groups do not create a separate fragment. Keep the original
    // text owner for paint even when both row and cell are anonymous.
    if role == Role::Group {
        for child in run.iter_mut() {
            if let OwnedNode::Text(text) = child
                && text.inline.is_none()
            {
                text.inline = Some((parent.node, anonymous_style(&parent.style, "inline")));
            }
        }
    }
    let mut wrapper = OwnedElement {
        name: String::new(),
        style: anonymous_style(&parent.style, display),
        node: parent.node,
        first_line: None,
        marker: None,
        ran_in: false,
        children: std::mem::take(run),
    };
    normalize(&mut wrapper);
    parent.children.push(OwnedNode::Anonymous(wrapper));
}
