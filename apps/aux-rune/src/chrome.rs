//! The window's chrome: tab strip, toolbar, address field, recovery banner and status.
//!
//! Every value here comes from [`App`]'s shell, and the shell only changes from host events. The
//! field is the one exception by design: it holds the user's pending text until a terminal event
//! replaces it with the committed origin.

#![forbid(unsafe_code)]

use rune::tok::{self, type_};
use rune::{Cx, El, TextStyle, col, el, row, text};

use crate::app::App;
use crate::shell::Phase;

/// Key of the address field. Focus on this key means the page must not take keys.
pub const FIELD_KEY: &str = "omnibox";

/// A toolbar button that greys out when the command has no target.
fn command(label: &'static str, key: &'static str, help: &'static str, enabled: bool) -> El {
    let theme = tok::theme(true);
    let el = button(label, key, help);
    if enabled {
        el
    } else {
        el.fill(theme.bg)
            .child(text(label).font(type_::LABEL).color(theme.text_secondary))
    }
}

fn button(label: &'static str, key: &'static str, help: &'static str) -> El {
    let theme = tok::theme(true);
    el().key(key)
        .role("button")
        .label(label)
        .help(help)
        .focusable(true)
        .size(58.0, 24.0)
        .radius(6.0)
        .fill(theme.control_off)
        .center()
        .child(text(label).font(type_::LABEL).color(theme.text))
}

/// The whole window.
pub fn view(app: &App, cx: &mut Cx<App>) -> El {
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        eprintln!("  view build");
    }
    // The view context is the only place the window's full-screen state is readable.
    app.set_full_screen(cx.is_full_screen());
    let size = cx.window_size();
    app.set_view_size(size.0, size.1);
    let (window_w, window_h) = app.view_size();
    let theme = tok::theme(true);
    let shell = app.shell();

    let mut strip = row().w_full().h(32.0).gap(6.0).px(8.0).fill(theme.bg);
    for pane in shell.tabs() {
        let id = pane.id();
        let label = if pane.committed_origin().is_empty() {
            "untitled".to_owned()
        } else {
            pane.committed_origin().to_owned()
        };
        let active = shell.active() == Some(id);
        let mut chip = row()
            .key(format!("tab-{}", id.raw()))
            .role("button")
            .label(label.clone())
            .help(label)
            .focusable(true)
            .size(180.0, 22.0)
            .radius(5.0)
            .gap(6.0)
            .px(8.0)
            .fill(if active {
                theme.card
            } else {
                theme.control_off
            })
            .on_press(move |app: &mut App, _tx: &mut rune::Tx| app.shell_mut().select(id));
        chip = chip.child(
            text(format!(
                "{} {}",
                id.raw(),
                tab_title(pane.committed_origin())
            ))
            .font(type_::LABEL)
            .color(theme.text),
        );
        chip = chip.child(
            el().key(format!("close-{}", id.raw()))
                .role("button")
                .label("Close tab")
                .size(16.0, 16.0)
                .radius(8.0)
                .center()
                .fill(theme.bg)
                .on_press(move |app: &mut App, _tx: &mut rune::Tx| app.shell_mut().close(id))
                .child(text("x").font(type_::LABEL).color(theme.text_secondary)),
        );
        strip = strip.child(chip);
    }

    let field = rune::text_input(app.field(), TextStyle::new(13.0, 400.0))
        .key(FIELD_KEY)
        .label("Address")
        .single_line()
        .h(24.0)
        .radius(6.0)
        .px(8.0)
        .fill(theme.card)
        .on_edit(|app: &mut App| app.field_mut())
        .on_submit(|app: &mut App, _tx: &mut rune::Tx| {
            let typed = app.field().text.clone();
            app.shell_mut().submit_field(&typed);
        });

    let toolbar = row()
        .w_full()
        .h(40.0)
        .gap(6.0)
        .padding(8.0)
        .fill(theme.bg)
        .child(
            command("Back", "back", "Back", shell.can_back())
                .on_press(|app: &mut App, _tx: &mut rune::Tx| app.shell_mut().back()),
        )
        .child(
            command("Forward", "forward", "Forward", shell.can_forward())
                .on_press(|app: &mut App, _tx: &mut rune::Tx| app.shell_mut().forward()),
        )
        .child(
            command("Reload", "reload", "Reload", shell.can_reload())
                .on_press(|app: &mut App, _tx: &mut rune::Tx| app.shell_mut().reload()),
        )
        .child(
            command("Stop", "stop", "Stop loading", !shell.can_reload())
                .on_press(|app: &mut App, _tx: &mut rune::Tx| app.shell_mut().stop()),
        )
        .child(el().grow(1.0).h(24.0).child(field))
        .child(button("New", "new-tab", "New tab").on_press(
            |app: &mut App, _tx: &mut rune::Tx| {
                let _ = app.shell_mut().open(crate::pages::BUSY_URL);
            },
        ));

    let mut root = col()
        .size((window_w - 20.0).max(320.0), (window_h - 120.0).max(200.0))
        .fill(theme.bg)
        .child(strip)
        .child(toolbar);
    root = root.child(banner(app));
    root = root.child(stage(app, window_w, window_h));
    // Status and the read-only operator strip share one row, so the page keeps its height.
    root.child(
        row()
            .w_full()
            .h(22.0)
            .gap(12.0)
            .px(8.0)
            .fill(theme.bg)
            .child(
                text(app.status())
                    .font(type_::LABEL)
                    .color(theme.text_secondary),
            ),
    )
}

/// Operator strip contents: what the host knows about each pane, from its own events.
fn operator_inline(app: &App) -> El {
    let theme = tok::theme(true);
    let shell = app.shell();
    let mut row = row().gap(10.0).grow(1.0);
    for pane in shell.tabs() {
        let identity = pane.view().map_or_else(
            || format!("t{} —", pane.id().raw()),
            |view| {
                format!(
                    "t{} v{}/{} pid {} f{} dmg {}",
                    pane.id().raw(),
                    view.view_id().raw(),
                    pane.generation(),
                    pane.owner_pid()
                        .map_or_else(|| "-".to_owned(), |pid| pid.to_string()),
                    pane.presented(),
                    pane.last_damage().map_or_else(
                        || "-".to_owned(),
                        |d| format!("{}x{}", d.width(), d.height())
                    )
                )
            },
        );
        row = row.child(
            text(identity)
                .font(type_::LABEL)
                .color(theme.text_secondary),
        );
    }
    row.child(
        text(format!(
            "req {} stale {} rej {} host-err {}",
            shell.frame_requests(),
            shell.stale_paints(),
            shell.rejected_frames(),
            shell.host_errors()
        ))
        .font(type_::LABEL)
        .color(theme.text_secondary),
    )
}

fn banner(app: &App) -> El {
    let theme = tok::theme(true);
    let shell = app.shell();
    let Some(pane) = shell.active_pane() else {
        return row().w_full().h(0.0);
    };
    let Phase::Recovering(cause) = pane.phase() else {
        return row().w_full().h(0.0);
    };
    let id = pane.id();
    row()
        .w_full()
        .h(30.0)
        .gap(10.0)
        .px(8.0)
        .fill(theme.card)
        .child(
            text(format!("{} — retry to recover", cause.detail()))
                .font(type_::LABEL)
                .color(theme.text_secondary),
        )
        .child(
            button("Retry", "retry", "Recover this tab")
                .on_press(move |app: &mut App, _tx: &mut rune::Tx| app.shell_mut().retry(id)),
        )
}

fn stage(app: &App, window_w: f32, window_h: f32) -> El {
    let theme = tok::theme(true);
    let shell = app.shell();
    let stage = el()
        .key("stage")
        .size(10.0, 10.0)
        .grow(1.0)
        .padding(10.0)
        .fill(theme.bg);
    let Some(pane) = shell.active_pane() else {
        return stage.child(text("no tab").font(type_::LABEL).color(theme.text));
    };
    // One stable element key: only the active pane is mounted, so the slot changes, not the row.
    let mut host = el()
        .key("host")
        // The pane fills the window under the chrome, so fullscreen changes its extent.
        .size((window_w - 20.0).max(320.0), (window_h - 120.0).max(200.0))
        .radius(8.0)
        .fill(theme.card)
        .native_view(pane.native());
    if pane.phase().is_recovering() {
        host = host.inert();
    }
    if std::env::var_os("AUX_RUNE_TRACE").is_some() {
        eprintln!(
            "  stage: tab={} slot={:?} in_window={} binding={} phase={}",
            pane.id().raw(),
            pane.slot(),
            pane.native().in_window(),
            pane.binding().is_some(),
            pane.phase().label()
        );
    }
    // Operator strip: an overlay in the stage, so it costs the page no height.
    let shown = stage.child(host).child(
        el().key("operator")
            .size((window_w - 40.0).max(200.0), 20.0)
            .absolute(10.0, 10.0)
            .child(operator_inline(app)),
    );
    if pane.binding().is_some() {
        shown
    } else {
        // The container is mounted but nothing is attached yet: say so instead of showing a void.
        shown.child(
            text("attaching page surface")
                .font(type_::LABEL)
                .color(theme.text_secondary),
        )
    }
}

/// A short human label for a tab: the host part of the origin.
fn tab_title(origin: &str) -> &str {
    let Some((_, rest)) = origin.split_once("://") else {
        return if origin.is_empty() { "" } else { origin };
    };
    rest.split('/').next().unwrap_or(rest)
}
