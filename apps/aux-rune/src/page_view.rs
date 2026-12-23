//! The page: a Rune element that draws a view's surface, and what its input
//! means to the page. There is no native child view: frames are a Rune surface,
//! so menus and overlays draw over the page like over anything else.

#![forbid(unsafe_code)]

use ae_embed::async_sdk::{PointerPhase, SemanticTree};
use rune::{El, Mods, NativeSurface, Phase, PointerButton, SurfaceFit, el};

use crate::app::Window;
use crate::input::{Command, pointer_input, wheel_input};
use crate::shell::Tab;

/// The window's name for one of the engine's accessibility roles.
fn role(engine: &str) -> &'static str {
    const ROLES: [&str; 68] = [
        "alert",
        "alertdialog",
        "application",
        "article",
        "banner",
        "blockquote",
        "button",
        "cell",
        "checkbox",
        "code",
        "columnheader",
        "combobox",
        "complementary",
        "contentinfo",
        "definition",
        "dialog",
        "document",
        "feed",
        "figure",
        "form",
        "grid",
        "gridcell",
        "heading",
        "image",
        "link",
        "list",
        "listbox",
        "listitem",
        "log",
        "main",
        "mark",
        "menu",
        "menubar",
        "menuitem",
        "menuitemcheckbox",
        "menuitemradio",
        "meter",
        "navigation",
        "note",
        "option",
        "paragraph",
        "progressbar",
        "radio",
        "radiogroup",
        "region",
        "row",
        "rowgroup",
        "rowheader",
        "scrollbar",
        "search",
        "searchbox",
        "separator",
        "slider",
        "spinbutton",
        "status",
        "switch",
        "tab",
        "table",
        "tablist",
        "tabpanel",
        "term",
        "textbox",
        "timer",
        "toolbar",
        "tooltip",
        "tree",
        "treegrid",
        "treeitem",
    ];
    ROLES
        .iter()
        .find(|&&role| role == engine)
        .copied()
        .unwrap_or("group")
}

/// The accessibility elements of the page's semantic tree, placed over what
/// they describe. They take no pointer input.
fn accessibility(el_: El, tab: &Tab, tree: &SemanticTree) -> El {
    let (scroll_x, scroll_y) = (tab.scroll.0 as f32, tab.scroll.1 as f32);
    tree.nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| !node.name.is_empty() && node.width > 0.0 && node.height > 0.0)
        .fold(el_, |page, (index, node)| {
            page.child(
                el().key(format!("ax-{}-{index}", tab.view.0))
                    .role(role(&node.role))
                    .label(node.name.clone())
                    .absolute(node.x - scroll_x, node.y - scroll_y)
                    .size(node.width, node.height),
            )
        })
}

/// The key of a tab's page element.
#[must_use]
pub fn page_key(tab: &Tab) -> String {
    format!("page-{}", tab.view.0)
}

/// The page element of `tab`.
pub fn page(tab: &Tab, surface: &NativeSurface, tree: Option<&SemanticTree>) -> El {
    let mut page = el()
        .key(page_key(tab))
        .label(tab.label().to_owned())
        .focusable(true)
        .grow(1.0)
        .w_full()
        .native_surface(surface, SurfaceFit::Fill)
        .on_layout_tx(|window: &mut Window, [_, _, width, height], tx| {
            window.laid_out(width, height, tx.scale());
        })
        .on_drag(|window: &mut Window, drag, _| {
            let phase = match drag.phase {
                Phase::Down => PointerPhase::Down,
                Phase::Move => PointerPhase::Move,
                Phase::Up => PointerPhase::Up,
            };
            // A cancelled gesture releases the button and clicks nothing.
            let clicks = if drag.cancelled() {
                0
            } else {
                u8::try_from(drag.clicks).unwrap_or(u8::MAX)
            };
            window.input(pointer_input(
                phase,
                (drag.x, drag.y),
                0,
                clicks,
                drag.press_mods,
            ));
        })
        .on_pointer_move_local(|window: &mut Window, at, tx| {
            // A held button is reported by the drag.
            if !at.pressing {
                window.input(pointer_input(
                    PointerPhase::Move,
                    (at.x, at.y),
                    0,
                    0,
                    Mods::NONE,
                ));
            }
            tx.live_only();
        })
        .on_secondary_press_local(|window: &mut Window, at, _| {
            for phase in [PointerPhase::Down, PointerPhase::Up] {
                window.input(pointer_input(phase, (at.x, at.y), 2, 1, Mods::NONE));
            }
        })
        .on_button(|window: &mut Window, button, tx| match button {
            PointerButton::Back => {
                window.run(Command::Back, tx);
                true
            }
            PointerButton::Forward => {
                window.run(Command::Forward, tx);
                true
            }
            _ => false,
        })
        .on_wheel(|window: &mut Window, wheel, _| {
            window.input(wheel_input(
                (wheel.x, wheel.y),
                (wheel.dx, wheel.dy),
                wheel.mods,
            ));
            true
        })
        .on_key(|window: &mut Window, event, tx| window.key(event, true, tx))
        .on_key_up(|window: &mut Window, event, tx| window.key(event, false, tx));
    // While a text control has the page's focus, input methods compose into it.
    if tab.accepts_text {
        page = page.child(
            el().key(format!("ime-{}", tab.view.0))
                .absolute(8.0, 8.0)
                .size(1.0, 16.0)
                .ime_cursor(),
        );
    }
    match tree {
        Some(tree) => accessibility(page, tab, tree),
        None => page,
    }
}
