//! The window's chrome: tab strip, toolbar, address field, banner and status.
//! Everything shown comes from the model, which only changes from what the
//! engine says; the address field alone holds what the user is still typing.

#![forbid(unsafe_code)]

use rune::tok::{self, type_};
use rune::{AppSpec, Cx, El, TextStyle, Tx, col, el, row, text};

use crate::app::{FIELD_KEY, Window};
use crate::input::Command;
use crate::shell::{Phase, Tab};

/// A toolbar button; greyed out, it does nothing.
fn button(
    label: &'static str,
    key: &'static str,
    help: &'static str,
    enabled: bool,
    command: Command,
) -> El {
    let theme = tok::theme(true);
    let button = el()
        .key(key)
        .role("button")
        .label(label)
        .help(help)
        .focusable(enabled)
        .size(60.0, 24.0)
        .radius(6.0)
        .center()
        .child(text(label).font(type_::LABEL).color(if enabled {
            theme.text
        } else {
            theme.text_secondary
        }));
    if enabled {
        button
            .fill(theme.control_off)
            .on_press(move |window: &mut Window, tx: &mut Tx| window.run(command, tx))
    } else {
        button.fill(theme.bg)
    }
}

fn tab_chip(tab: &Tab, active: bool) -> El {
    let theme = tok::theme(true);
    let id = tab.id;
    row()
        .key(format!("tab-{}", id.0))
        .role("tab")
        .label(tab.label().to_owned())
        .help(tab.url.clone())
        .focusable(true)
        .size(180.0, 22.0)
        .radius(5.0)
        .gap(6.0)
        .px(8.0)
        .clip_x()
        .fill(if active {
            theme.card
        } else {
            theme.control_off
        })
        .on_press(move |window: &mut Window, _: &mut Tx| window.select(id))
        .child(
            text(tab.label().to_owned())
                .font(type_::LABEL)
                .color(theme.text)
                .grow(1.0),
        )
        .child(
            el().key(format!("close-{}", id.0))
                .role("button")
                .label("Close tab")
                .size(16.0, 16.0)
                .radius(8.0)
                .center()
                .fill(theme.bg)
                .on_press(move |window: &mut Window, _: &mut Tx| window.close(id))
                .child(text("x").font(type_::LABEL).color(theme.text_secondary)),
        )
}

/// What went wrong with the page, and the way back.
fn banner(tab: &Tab) -> Option<El> {
    let theme = tok::theme(true);
    let (message, label, command) = match &tab.phase {
        Phase::Failed(reason) => (
            format!("Could not load {}: {reason}", tab.requested),
            "Retry",
            Command::Reload,
        ),
        Phase::Crashed(detail) => (
            format!("This page's process ended: {detail}"),
            "Reload",
            Command::Reload,
        ),
        _ if !tab.responsive => (
            "The page is not responding".to_owned(),
            "Stop",
            Command::Stop,
        ),
        _ => return None,
    };
    Some(
        row()
            .key("banner")
            .role("alert")
            .label(message.clone())
            .w_full()
            .h(30.0)
            .gap(10.0)
            .px(8.0)
            .fill(theme.card)
            .child(
                text(message)
                    .font(type_::LABEL)
                    .color(theme.text_secondary)
                    .grow(1.0),
            )
            .child(button(label, "banner-action", label, true, command)),
    )
}

/// The whole window.
pub fn view(window: &Window, _: &mut Cx<Window>) -> El {
    let theme = tok::theme(true);
    let core = window.core.borrow();
    let shell = &core.shell;
    let active = shell.active(window.index);

    let mut strip = row().w_full().h(32.0).gap(6.0).px(8.0).fill(theme.bg);
    for tab in shell.tabs_in(window.index) {
        strip = strip.child(tab_chip(
            tab,
            active.is_some_and(|shown| shown.id == tab.id),
        ));
    }
    strip = strip.child(button(
        "New",
        "new-tab",
        "New tab (⌘T)",
        true,
        Command::NewTab,
    ));
    if active.is_some() && (window.index == 1 || shell.tabs_in(0).nth(1).is_some()) {
        strip = strip.child(button(
            "Move",
            "move-tab",
            "Move tab to the other window (⇧⌘M)",
            true,
            Command::MoveTab,
        ));
    }

    let field = rune::text_input(&window.field, TextStyle::new(13.0, 400.0))
        .key(FIELD_KEY)
        .label("Address")
        .single_line()
        .h(24.0)
        .radius(6.0)
        .px(8.0)
        .fill(theme.card)
        .on_edit(|window: &mut Window| &mut window.field)
        .on_submit(|window: &mut Window, tx: &mut Tx| window.submit(tx));

    let history = active.map(|tab| tab.history).unwrap_or_default();
    let loading = active.is_some_and(|tab| tab.phase == Phase::Loading);
    let loaded = active.is_some_and(|tab| !tab.url.is_empty() || !tab.requested.is_empty());
    let toolbar = row()
        .w_full()
        .h(40.0)
        .gap(6.0)
        .padding(8.0)
        .fill(theme.bg)
        .child(button(
            "Back",
            "back",
            "Back (⌘[)",
            history.can_go_back,
            Command::Back,
        ))
        .child(button(
            "Forward",
            "forward",
            "Forward (⌘])",
            history.can_go_forward,
            Command::Forward,
        ))
        .child(button(
            "Reload",
            "reload",
            "Reload (⌘R)",
            loaded && !loading,
            Command::Reload,
        ))
        .child(button("Stop", "stop", "Stop (⌘.)", loading, Command::Stop))
        .child(el().grow(1.0).h(24.0).child(field));

    let mut root = col()
        .w_full()
        .h_full()
        .fill(theme.bg)
        .child(strip)
        .child(toolbar);
    if let Some(banner) = active.and_then(banner) {
        root = root.child(banner);
    }
    let stage = match active.and_then(|tab| Some((tab, core.engine.output(tab.view)?))) {
        Some((tab, output)) => {
            crate::page_view::page(tab, &output.surface, core.trees.get(&tab.view))
        }
        None => el().key("no-page").grow(1.0).w_full().center().child(
            text("No tab")
                .font(type_::LABEL)
                .color(theme.text_secondary),
        ),
    };
    root.child(stage).child(status(window, active))
}

fn status(window: &Window, active: Option<&Tab>) -> El {
    let theme = tok::theme(true);
    let core = window.core.borrow();
    let line = active.map_or_else(
        || core.shell.error().unwrap_or("ready").to_owned(),
        |tab| {
            let pid = core
                .engine
                .renderer_pid(tab.view)
                .map_or_else(|| "-".to_owned(), |pid| pid.to_string());
            let problem = core
                .engine
                .output(tab.view)
                .and_then(|output| output.problem())
                .or_else(|| core.shell.error().map(str::to_owned))
                .map_or_else(String::new, |problem| format!("  ·  {problem}"));
            format!("{}  ·  renderer {pid}{problem}", tab.phase.label())
        },
    );
    row()
        .key("status")
        .w_full()
        .h(22.0)
        .px(8.0)
        .fill(theme.bg)
        .child(text(line).font(type_::LABEL).color(theme.text_secondary))
}

/// The window a tab is moved to.
#[must_use]
pub fn second_window(state: Window) -> rune::WindowSpec<Window> {
    rune::WindowSpec::new(
        "aux-rune-second",
        AppSpec {
            scenes: &[],
            poll: Some(poll),
            on_key: Some(on_key),
            setup: Some(setup),
            ..AppSpec::without_init("Aux (moved tab)", (900.0, 640.0), view)
        },
    )
    .on_ime(|window, event, _| window.ime(event))
    .on_close(|window, _| window.closed())
    .on_visibility(|window, visible, _| window.visibility(visible))
    .state(state)
}

/// Each frame reads what the engine said.
pub fn poll(window: &mut Window, _dt: f64, tx: &mut Tx) -> bool {
    window.pump(tx)
}

/// Shortcuts typed while the page does not have the keyboard.
pub fn on_key(window: &mut Window, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    match crate::input::shortcut(event) {
        Some(command) => {
            window.run(command, tx);
            true
        }
        None => false,
    }
}

/// Lets the engine wake this window.
pub fn setup(window: &mut Window, waker: rune::Waker) {
    window.core.borrow().mail.add_waker(waker);
}
