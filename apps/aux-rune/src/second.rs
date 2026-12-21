//! A second Rune window that can hold a tab moved out of the first one.
//!
//! The window shares the engine model with the first one (`Rc<RefCell<Shell>>`) but owns no
//! engine state of its own beyond the native attachments it presents. It draws a tab strip and
//! the page, and drives only the tabs selected for it.

#![deny(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use rune::tok::{self, type_};
use rune::{Cx, El, Tx, col, el, row, text};

use crate::host::Attachment;
use crate::shell::{Effect, Shell, TabId};

/// Window index this state serves inside the shared model.
const WINDOW: usize = 1;

/// The second window's state.
pub struct Second {
    shell: Rc<RefCell<Shell>>,
    attachments: BTreeMap<TabId, Attachment>,
    scale: f64,
}

impl std::fmt::Debug for Second {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Second")
            .field("attachments", &self.attachments.len())
            .finish()
    }
}

impl Second {
    /// Builds the window state over the shared model.
    #[must_use]
    pub fn new(shell: Rc<RefCell<Shell>>) -> Self {
        shell.borrow_mut().set_window(WINDOW);
        Self {
            shell,
            attachments: BTreeMap::new(),
            scale: 2.0,
        }
    }

    /// One frame of the second window.
    pub fn pump(&mut self, _tx: &mut Tx) -> bool {
        self.shell.borrow_mut().set_window(WINDOW);
        let stepped = self.shell.borrow_mut().step();
        for effect in stepped.effects {
            self.perform(effect);
        }
        let active = self.shell.borrow().active();
        if let Some(tab) = active
            && self.shell.borrow().awaiting_attach(tab)
            && !self.attachments.contains_key(&tab)
        {
            self.attach(tab);
        }
        self.sync_geometry();
        stepped.dirty
    }

    fn perform(&mut self, effect: Effect) {
        match effect {
            Effect::Attach { tab } => self.attach(tab),
            Effect::Detach { tab } => {
                if let Some(mut attachment) = self.attachments.remove(&tab) {
                    attachment.detach();
                }
            }
            Effect::Blit { tab } => {
                let data = {
                    let shell = self.shell.borrow();
                    shell.pane(tab).map(|pane| {
                        let (bytes, extent, damage) = pane.bitmap();
                        (bytes.to_vec(), extent, damage)
                    })
                };
                if let (Some(attachment), Some((bytes, extent, damage))) =
                    (self.attachments.get(&tab), data)
                {
                    attachment.blit(&bytes, extent, damage);
                }
            }
            Effect::A11y { tab } => {
                let handles = self
                    .shell
                    .borrow()
                    .pane(tab)
                    .map(|pane| pane.a11y().to_vec());
                if let (Some(attachment), Some(handles)) = (self.attachments.get(&tab), handles) {
                    attachment.set_a11y(&handles);
                }
            }
            Effect::Paint { tab } => {
                let content = self
                    .shell
                    .borrow()
                    .pane(tab)
                    .map(|pane| pane.content().clone());
                if let (Some(attachment), Some(content)) = (self.attachments.get(&tab), content) {
                    attachment.show(content);
                }
            }
            Effect::FocusPage { tab } => {
                if let Some(attachment) = self.attachments.get(&tab) {
                    let _ = attachment.focus_host();
                }
            }
        }
    }

    #[allow(unsafe_code)]
    fn attach(&mut self, tab: TabId) {
        let Some(native) = self
            .shell
            .borrow()
            .pane(tab)
            .map(|pane| pane.native().clone())
        else {
            return;
        };
        if let Some(mut existing) = self.attachments.remove(&tab) {
            existing.detach();
        }
        // SAFETY: `poll` runs on the AppKit main thread inside Rune's own frame.
        let attached = unsafe { Attachment::attach(&native) };
        let Ok(attachment) = attached else {
            return;
        };
        let bounds = attachment.container_bounds();
        let scale = attachment
            .window()
            .map(crate::host::backing_scale)
            .filter(|scale| *scale > 0.0)
            .unwrap_or(self.scale);
        self.scale = scale;
        let bound =
            self.shell
                .borrow_mut()
                .attached(tab, bounds[2] as f32, bounds[3] as f32, scale);
        if bound.is_ok() {
            if let Some(window) = attachment.window() {
                crate::host::make_key(window);
            }
            if let Some(content) = self
                .shell
                .borrow()
                .pane(tab)
                .map(|pane| pane.content().clone())
            {
                attachment.show(content);
            }
            self.attachments.insert(tab, attachment);
        }
    }

    fn sync_geometry(&mut self) {
        let sizes: Vec<(TabId, f32, f32, f64)> = self
            .attachments
            .iter()
            .map(|(tab, attachment)| {
                let bounds = attachment.container_bounds();
                (*tab, bounds[2] as f32, bounds[3] as f32, self.scale)
            })
            .collect();
        for (tab, width, height, scale) in sizes {
            if width > 0.0 && height > 0.0 {
                self.shell.borrow_mut().resized(tab, width, height, scale);
            }
        }
    }
}

impl Drop for Second {
    fn drop(&mut self) {
        for (_, mut attachment) in std::mem::take(&mut self.attachments) {
            attachment.detach();
        }
    }
}

/// The second window's view.
pub fn view(state: &Second, _: &mut Cx<Second>) -> El {
    let theme = tok::theme(true);
    let shell = state.shell.borrow();
    let mut strip = row().w_full().h(30.0).gap(6.0).px(8.0).fill(theme.bg);
    for pane in shell.tabs() {
        let id = pane.id();
        let strip_label = if pane.committed_origin().is_empty() {
            "untitled".to_owned()
        } else {
            pane.committed_origin().to_owned()
        };
        let active = shell.active() == Some(id);
        strip = strip.child(
            row()
                .key(format!("moved-{}", id.raw()))
                .size(200.0, 20.0)
                .px(6.0)
                .radius(5.0)
                .fill(if active {
                    theme.card
                } else {
                    theme.control_off
                })
                .child(
                    text(format!("moved: {strip_label}"))
                        .font(type_::LABEL)
                        .color(theme.text),
                ),
        );
    }

    let mut stage = el()
        .key("moved-stage")
        .grow(1.0)
        .padding(10.0)
        .fill(theme.bg);
    if let Some(pane) = shell.active_pane() {
        stage = stage.child(
            el().key("moved-host")
                .size(640.0, 420.0)
                .radius(8.0)
                .fill(theme.card)
                .native_view(pane.native()),
        );
    } else {
        stage = stage.child(text("no tab").font(type_::LABEL).color(theme.text));
    }

    col()
        .w_full()
        .h_full()
        .fill(theme.bg)
        .child(strip)
        .child(stage)
}

/// The second window's frame hook.
pub fn poll(state: &mut Second, _dt: f64, tx: &mut Tx) -> bool {
    let dirty = state.pump(tx);
    if state.shell.borrow().work_immediate() {
        tx.request_poll();
    } else if state.shell.borrow().wants_display_frame() {
        tx.wake_after(std::time::Duration::ZERO);
    } else {
        tx.request_poll();
    }
    dirty
}
