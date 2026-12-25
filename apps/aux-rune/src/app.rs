//! A window's state: its address field, its page's size, and the commands the
//! chrome, the keyboard and the page give the model.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use ae_embed::async_sdk::{LoadEvent, SemanticTree, ViewInput};
use rune::{Ime, KeyEvent, Tx};

use crate::automation::Automation;
use crate::engine::{Engine, Mailbox, Message};
use crate::input::{Command, key_input, shortcut};
use crate::page_view::page_key;
use crate::shell::{Extent, Notice, Shell, TabId, ViewKey, Views as _};

/// Key of the address field.
pub const FIELD_KEY: &str = "omnibox";

/// What the windows share.
pub struct Core {
    /// The model.
    pub shell: Shell,
    /// The views.
    pub engine: Engine,
    /// What the engine has said and not yet been read.
    pub mail: Arc<Mailbox>,
    /// Semantic trees of the pages, for accessibility.
    pub trees: BTreeMap<ViewKey, SemanticTree>,
    /// The journey runner's channel, when one was asked for.
    pub automation: Option<Automation>,
    /// A page size the journey runner fixed, whatever the window's.
    pub fixed_extent: Option<Extent>,
    /// The second window, while it is open.
    pub second: Option<rune::WindowHandle>,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Core")
            .field("shell", &self.shell)
            .finish_non_exhaustive()
    }
}

impl Core {
    /// Reads the engine's messages into the model.
    fn read_mail(&mut self) -> bool {
        let messages = self.mail.take();
        let changed = !messages.is_empty();
        for message in messages {
            match message {
                Message::Engine(notice) => {
                    // The tree of the document being replaced describes nothing now.
                    if let Notice::Load(view, LoadEvent::Committed { .. }) = &notice {
                        self.trees.remove(view);
                    }
                    self.shell.handle(&mut self.engine, notice);
                }
                Message::Tree(view, tree) => {
                    self.trees.insert(view, tree);
                }
            }
        }
        self.trees
            .retain(|view, _| self.shell.tabs().iter().any(|tab| tab.view == *view));
        changed
    }
}

/// One window.
#[derive(Debug)]
pub struct Window {
    /// What the windows share.
    pub core: Rc<RefCell<Core>>,
    /// 0 for the first window, 1 for the one a tab was moved to.
    pub index: usize,
    /// The address field's text and caret.
    pub field: rune::TextEdit,
    field_focused: bool,
}

impl Window {
    /// A window over `core`.
    #[must_use]
    pub fn new(core: Rc<RefCell<Core>>, index: usize) -> Self {
        Self {
            core,
            index,
            field: rune::TextEdit::default(),
            field_focused: false,
        }
    }

    /// One frame's bookkeeping.
    pub fn pump(&mut self, tx: &mut Tx) -> bool {
        let mut changed = self.core.borrow_mut().read_mail();
        if self.index == 0 {
            changed |= crate::automation::serve(self, tx);
        }
        let field = tx.focused() == Some(FIELD_KEY);
        if field && !self.field_focused {
            self.field.anchor = 0;
            self.field.focus = self.field.text.len();
        }
        self.field_focused = field;
        let rewrite = self.core.borrow_mut().shell.take_rewrite(self.index);
        if let Some(forced) = rewrite
            && (forced || !field)
        {
            let url = self
                .core
                .borrow()
                .shell
                .active(self.index)
                .map(|tab| tab.url.clone())
                .unwrap_or_default();
            if self.field.text != url {
                self.field.anchor = url.len();
                self.field.focus = url.len();
                self.field.text = url;
                changed = true;
            }
        }
        changed
    }

    /// Loads what the address field holds, and hands the keyboard to the page.
    pub fn submit(&mut self, tx: &mut Tx) {
        let typed = self.field.text.clone();
        let mut core = self.core.borrow_mut();
        let Core { shell, engine, .. } = &mut *core;
        shell.submit(engine, self.index, &typed);
        if let Some(tab) = shell.active(self.index) {
            tx.focus(page_key(tab), false);
        }
    }

    /// The page area was laid out.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn laid_out(&mut self, width: f32, height: f32, scale: f32) {
        let mut core = self.core.borrow_mut();
        let extent = core.fixed_extent.unwrap_or(Extent {
            width: width.max(1.0).floor() as u32,
            height: height.max(1.0).floor() as u32,
            scale: f64::from(scale),
        });
        let Core { shell, engine, .. } = &mut *core;
        shell.resize(engine, self.index, extent);
    }

    /// Gives the window's page an input event.
    pub fn input(&mut self, input: ViewInput) {
        let core = self.core.borrow();
        if let Some(tab) = core.shell.active(self.index) {
            // Nobody waits to hear what the page did with it.
            drop(core.engine.send_input(tab.view, input));
        }
    }

    /// A key while the page has the keyboard. Returns whether it was taken.
    pub fn key(&mut self, event: &KeyEvent, down: bool, tx: &mut Tx) -> bool {
        if let Some(command) = shortcut(event) {
            if down {
                self.run(command, tx);
            }
            return true;
        }
        match key_input(event, down) {
            Some(input) => {
                self.input(input);
                true
            }
            None => false,
        }
    }

    /// What an input method composed for the page.
    pub fn ime(&mut self, event: &Ime) -> bool {
        if self.field_focused {
            return false;
        }
        let input = match event {
            Ime::Preedit(text, ..) => ViewInput::Preedit(text.clone()),
            Ime::Commit(text) => ViewInput::Commit(text.clone()),
            Ime::Disabled => ViewInput::CancelComposition,
            _ => return false,
        };
        self.input(input);
        true
    }

    /// Runs a command.
    pub fn run(&mut self, command: Command, tx: &mut Tx) {
        if command == Command::FocusAddress {
            tx.focus(FIELD_KEY, true);
            self.field.anchor = 0;
            self.field.focus = self.field.text.len();
            return;
        }
        if command == Command::MoveTab {
            self.move_tab();
            return;
        }
        let mut core = self.core.borrow_mut();
        let Core { shell, engine, .. } = &mut *core;
        match command {
            Command::NewTab => {
                if shell.open(engine, self.index, None).is_some() {
                    tx.focus(FIELD_KEY, true);
                    self.field.text.clear();
                    self.field.anchor = 0;
                    self.field.focus = 0;
                }
            }
            Command::CloseTab => {
                if let Some(id) = shell.active(self.index).map(|tab| tab.id) {
                    shell.close(engine, id);
                }
            }
            Command::Back => shell.back(engine, self.index),
            Command::Forward => shell.forward(engine, self.index),
            Command::Reload => shell.reload(engine, self.index),
            Command::Stop => shell.stop(engine, self.index),
            Command::FocusAddress | Command::MoveTab => {}
        }
    }

    /// Selects a tab of this window.
    pub fn select(&mut self, id: TabId) {
        let mut core = self.core.borrow_mut();
        let Core { shell, engine, .. } = &mut *core;
        shell.select(engine, id);
    }

    /// Closes a tab.
    pub fn close(&mut self, id: TabId) {
        let mut core = self.core.borrow_mut();
        let Core { shell, engine, .. } = &mut *core;
        shell.close(engine, id);
    }

    /// Moves this window's tab to the other one, opening it if need be.
    fn move_tab(&mut self) {
        let target = 1 - self.index;
        {
            let mut core = self.core.borrow_mut();
            let Core { shell, engine, .. } = &mut *core;
            let Some(id) = shell.active(self.index).map(|tab| tab.id) else {
                return;
            };
            shell.move_to(engine, id, target);
        }
        let open = self
            .core
            .borrow()
            .second
            .as_ref()
            .is_some_and(|window| !window.is_closed());
        if target == 1 && !open {
            let handle = rune::open_window(crate::chrome::second_window(Window::new(
                Rc::clone(&self.core),
                1,
            )));
            self.core.borrow_mut().second = Some(handle);
        }
        self.core.borrow().mail.wake();
    }

    /// This window is closing: its tabs go with it.
    pub fn closed(&mut self) {
        let mut core = self.core.borrow_mut();
        let Core { shell, engine, .. } = &mut *core;
        let tabs: Vec<TabId> = shell.tabs_in(self.index).map(|tab| tab.id).collect();
        for id in tabs {
            shell.close(engine, id);
        }
        if shell.tabs().is_empty() {
            engine.shutdown();
        }
        if self.index == 1 {
            core.second = None;
        }
    }

    /// Hides or shows the window's page with the window.
    pub fn visibility(&mut self, visible: bool) {
        let mut core = self.core.borrow_mut();
        let Core { shell, engine, .. } = &mut *core;
        if let Some(view) = shell.active(self.index).map(|tab| tab.view) {
            engine.set_visible(view, visible);
        }
    }
}
