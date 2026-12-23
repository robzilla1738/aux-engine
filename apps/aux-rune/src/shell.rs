//! The browser model: tabs, the committed address of each, history controls,
//! focus of the page and recovery.
//!
//! Plain state with no Rune and no engine: the views are behind [`Views`], and
//! everything shown comes from the [`Notice`]s the engine sends about them.
//!
//! 1. **One view per tab.** A notice about a view no tab holds is dropped and
//!    counted.
//! 2. **State comes from the engine's notices.** Nothing is set optimistically
//!    when a command is issued.
//! 3. **Typed text is not the committed address.** A window shows a tab's
//!    committed URL; a failed navigation puts it back.
//! 4. **A tab nobody sees is hidden**, so its page draws nothing and its timers
//!    slow; selecting it shows it at the window's current size.
//! 5. **Recovery is explicit.** A crashed page keeps its last frame and offers a
//!    retry.

#![forbid(unsafe_code)]

use ae_embed::async_sdk::{HistoryState, LoadEvent, PageState};

/// Identity of one tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TabId(pub u32);

/// Identity of one engine view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewKey(pub u64);

/// The size of a page: CSS pixels, and device pixels per CSS pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Extent {
    /// Width in CSS pixels.
    pub width: u32,
    /// Height in CSS pixels.
    pub height: u32,
    /// Device pixels per CSS pixel.
    pub scale: f64,
}

impl Default for Extent {
    fn default() -> Self {
        Self {
            width: 1024,
            height: 640,
            scale: 1.0,
        }
    }
}

impl Extent {
    /// Width and height in device pixels.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn pixels(self) -> (u32, u32) {
        let device = |css: u32| (f64::from(css) * self.scale).round().max(1.0) as u32;
        (device(self.width), device(self.height))
    }
}

/// Something the engine said about a view.
#[derive(Debug, Clone)]
pub enum Notice {
    /// A step in the life of a navigation.
    Load(ViewKey, LoadEvent),
    /// The page's title, URL, focus or scroll changed.
    Page(ViewKey, PageState),
    /// The page asked for a new window.
    NewWindow(ViewKey, String),
    /// The page stopped answering, or answers again.
    Responsive(ViewKey, bool),
    /// The page's process ended.
    Crash(ViewKey, String),
}

/// The engine, as far as the model commands it.
pub trait Views {
    /// Creates the view `key` at `extent`.
    ///
    /// # Errors
    /// Returns why no view could be made.
    fn open(&mut self, key: ViewKey, extent: Extent) -> Result<(), String>;
    /// Destroys a view.
    fn close(&mut self, key: ViewKey);
    /// Loads `url`.
    fn navigate(&mut self, key: ViewKey, url: &str);
    /// Loads the current history entry again.
    fn reload(&mut self, key: ViewKey);
    /// Goes back one entry.
    fn back(&mut self, key: ViewKey);
    /// Goes forward one entry.
    fn forward(&mut self, key: ViewKey);
    /// Stops the load in flight.
    fn stop(&mut self, key: ViewKey);
    /// Says whether anybody sees the view.
    fn set_visible(&mut self, key: ViewKey, visible: bool);
    /// Lays the page out at `extent`.
    fn resize(&mut self, key: ViewKey, extent: Extent);
    /// Reads the semantic tree of a document that has loaded.
    fn read_tree(&mut self, key: ViewKey);
}

/// What a tab is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Nothing has been asked of it.
    Blank,
    /// A navigation is in flight.
    Loading,
    /// A document is loaded.
    Ready,
    /// The last navigation failed; the previous document stays.
    Failed(String),
    /// The page's process ended.
    Crashed(String),
}

impl Phase {
    /// One word for the status line.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Blank => "idle",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Failed(_) => "failed",
            Self::Crashed(_) => "crashed",
        }
    }
}

/// One tab.
#[derive(Debug, Clone)]
pub struct Tab {
    /// Its identity.
    pub id: TabId,
    /// Its view.
    pub view: ViewKey,
    /// The window holding it.
    pub window: usize,
    /// Committed URL; empty before the first commit.
    pub url: String,
    /// URL last asked for.
    pub requested: String,
    /// Document title.
    pub title: String,
    /// What it is doing.
    pub phase: Phase,
    /// Where its history can go.
    pub history: HistoryState,
    /// Whether the page is answering.
    pub responsive: bool,
    /// Whether the focused element takes typed text.
    pub accepts_text: bool,
    /// Scroll offset in CSS pixels.
    pub scroll: (i32, i32),
    /// Documents committed so far.
    pub commits: u64,
}

impl Tab {
    /// What a tab strip calls it.
    #[must_use]
    pub fn label(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.url.is_empty() {
            &self.url
        } else {
            "New tab"
        }
    }
}

/// The most windows the model holds: the first, and one a tab was moved to.
pub const WINDOWS: usize = 2;

/// The browser model.
#[derive(Debug, Default)]
pub struct Shell {
    tabs: Vec<Tab>,
    active: [Option<TabId>; WINDOWS],
    extent: [Extent; WINDOWS],
    /// Windows whose address field must show the committed URL again; `true`
    /// when even a field being typed in must.
    rewrite: [Option<bool>; WINDOWS],
    next_tab: u32,
    next_view: u64,
    stale: u64,
    error: Option<String>,
}

/// The URL an address field's text names.
#[must_use]
pub fn url_of(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let has_scheme = typed.contains("://")
        || ["about:", "data:"]
            .iter()
            .any(|scheme| typed.starts_with(scheme));
    if has_scheme {
        return Some(typed.to_owned());
    }
    let host = typed.split(['/', ':']).next().unwrap_or_default();
    let local = host == "localhost" || host.starts_with("127.") || host.ends_with(".localhost");
    let scheme = if local { "http" } else { "https" };
    Some(format!("{scheme}://{typed}"))
}

impl Shell {
    /// All tabs, in strip order.
    #[must_use]
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// The tabs of one window.
    pub fn tabs_in(&self, window: usize) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().filter(move |tab| tab.window == window)
    }

    /// A tab by id.
    #[must_use]
    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    /// The tab a window shows.
    #[must_use]
    pub fn active(&self, window: usize) -> Option<&Tab> {
        self.tab((*self.active.get(window)?)?)
    }

    /// Notices dropped because no tab held their view.
    #[must_use]
    pub fn stale(&self) -> u64 {
        self.stale
    }

    /// The last thing that could not be done, if anything could not.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Takes the request to show the committed URL in `window`'s field again.
    pub fn take_rewrite(&mut self, window: usize) -> Option<bool> {
        self.rewrite.get_mut(window)?.take()
    }

    fn ask_rewrite(&mut self, id: TabId, forced: bool) {
        let Some(window) = self.tab(id).map(|tab| tab.window) else {
            return;
        };
        if self.active[window] == Some(id) {
            let forced = forced || self.rewrite[window] == Some(true);
            self.rewrite[window] = Some(forced);
        }
    }

    /// Opens a tab in `window` and selects it; loads `url` when one is given.
    pub fn open(
        &mut self,
        views: &mut impl Views,
        window: usize,
        url: Option<&str>,
    ) -> Option<TabId> {
        let window = window.min(WINDOWS - 1);
        self.next_tab += 1;
        self.next_view += 1;
        let (id, view) = (TabId(self.next_tab), ViewKey(self.next_view));
        if let Err(error) = views.open(view, self.extent[window]) {
            self.error = Some(error);
            return None;
        }
        self.tabs.push(Tab {
            id,
            view,
            window,
            url: String::new(),
            requested: String::new(),
            title: String::new(),
            phase: Phase::Blank,
            history: HistoryState::default(),
            responsive: true,
            accepts_text: false,
            scroll: (0, 0),
            commits: 0,
        });
        self.select(views, id);
        if let Some(url) = url {
            self.load(views, id, url);
        }
        Some(id)
    }

    fn load(&mut self, views: &mut impl Views, id: TabId, url: &str) {
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        url.clone_into(&mut tab.requested);
        let view = tab.view;
        views.navigate(view, url);
    }

    /// Shows a tab in its window and hides the one that was there.
    pub fn select(&mut self, views: &mut impl Views, id: TabId) {
        let Some(tab) = self.tab(id) else {
            return;
        };
        let (window, view) = (tab.window, tab.view);
        let shown = self.active[window].replace(id);
        if let Some(hidden) = shown.filter(|&hidden| hidden != id)
            && let Some(hidden) = self.tab(hidden)
            && hidden.window == window
        {
            views.set_visible(hidden.view, false);
        }
        views.set_visible(view, true);
        views.resize(view, self.extent[window]);
        self.ask_rewrite(id, true);
    }

    /// The tab that takes over when `id` leaves its window.
    fn neighbour(&self, id: TabId) -> Option<TabId> {
        let window = self.tab(id)?.window;
        let order: Vec<TabId> = self.tabs_in(window).map(|tab| tab.id).collect();
        let at = order.iter().position(|&other| other == id)?;
        order
            .get(at + 1)
            .or_else(|| at.checked_sub(1).and_then(|before| order.get(before)))
            .copied()
    }

    /// Closes a tab and its view.
    pub fn close(&mut self, views: &mut impl Views, id: TabId) {
        let Some(tab) = self.tab(id) else {
            return;
        };
        let (window, view) = (tab.window, tab.view);
        let next = self.neighbour(id);
        self.tabs.retain(|tab| tab.id != id);
        views.close(view);
        if self.active[window] == Some(id) {
            self.active[window] = None;
            if let Some(next) = next {
                self.select(views, next);
            }
        }
    }

    /// Moves a tab to another window and selects it there.
    pub fn move_to(&mut self, views: &mut impl Views, id: TabId, window: usize) {
        let Some(from) = self.tab(id).map(|tab| tab.window) else {
            return;
        };
        if from == window || window >= WINDOWS {
            return;
        }
        let next = self.neighbour(id);
        if self.active[from] == Some(id) {
            self.active[from] = None;
        }
        if let Some(tab) = self.tab_mut(id) {
            tab.window = window;
        }
        self.select(views, id);
        if self.active[from].is_none()
            && let Some(next) = next
        {
            self.select(views, next);
        }
    }

    /// Lays `window`'s page out at `extent`.
    pub fn resize(&mut self, views: &mut impl Views, window: usize, extent: Extent) {
        let Some(current) = self.extent.get_mut(window) else {
            return;
        };
        if *current == extent {
            return;
        }
        *current = extent;
        if let Some(tab) = self.active(window) {
            views.resize(tab.view, extent);
        }
    }

    /// Loads what was typed into `window`'s address field.
    pub fn submit(&mut self, views: &mut impl Views, window: usize, typed: &str) {
        let Some(url) = url_of(typed) else {
            return;
        };
        match self.active(window).map(|tab| tab.id) {
            Some(id) => self.load(views, id, &url),
            None => {
                self.open(views, window, Some(&url));
            }
        }
    }

    /// Goes back in `window`'s tab, when it can.
    pub fn back(&mut self, views: &mut impl Views, window: usize) {
        if let Some(tab) = self.active(window).filter(|tab| tab.history.can_go_back) {
            views.back(tab.view);
        }
    }

    /// Goes forward in `window`'s tab, when it can.
    pub fn forward(&mut self, views: &mut impl Views, window: usize) {
        if let Some(tab) = self.active(window).filter(|tab| tab.history.can_go_forward) {
            views.forward(tab.view);
        }
    }

    /// Loads `window`'s page again: the way back from a crash, too.
    pub fn reload(&mut self, views: &mut impl Views, window: usize) {
        let Some(tab) = self.active(window) else {
            return;
        };
        match &tab.phase {
            // A failed load left the old document; try what failed again.
            Phase::Failed(_) => {
                let (id, url) = (tab.id, tab.requested.clone());
                self.load(views, id, &url);
            }
            _ if !tab.url.is_empty() => views.reload(tab.view),
            _ => {}
        }
    }

    /// Stops `window`'s load, or the script its page is stuck in.
    pub fn stop(&mut self, views: &mut impl Views, window: usize) {
        if let Some(tab) = self.active(window) {
            views.stop(tab.view);
        }
    }

    /// Takes in what the engine said.
    pub fn handle(&mut self, views: &mut impl Views, notice: Notice) {
        let view = match &notice {
            Notice::Load(view, _)
            | Notice::Page(view, _)
            | Notice::NewWindow(view, _)
            | Notice::Responsive(view, _)
            | Notice::Crash(view, _) => *view,
        };
        let Some(id) = self
            .tabs
            .iter()
            .find(|tab| tab.view == view)
            .map(|tab| tab.id)
        else {
            self.stale += 1;
            return;
        };
        match notice {
            Notice::Load(view, event) => {
                if event == LoadEvent::Finished {
                    views.read_tree(view);
                }
                self.loaded(id, event);
            }
            Notice::Page(_, state) => self.page(id, state),
            Notice::NewWindow(_, url) => {
                let window = self.tab(id).map_or(0, |tab| tab.window);
                self.open(views, window, Some(&url));
            }
            Notice::Responsive(_, responsive) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.responsive = responsive;
                }
            }
            Notice::Crash(_, detail) => {
                if let Some(tab) = self.tab_mut(id) {
                    tab.phase = Phase::Crashed(detail);
                }
            }
        }
    }

    fn loaded(&mut self, id: TabId, event: LoadEvent) {
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        match event {
            LoadEvent::Started { url } => {
                tab.requested = url;
                tab.phase = Phase::Loading;
                tab.responsive = true;
            }
            LoadEvent::Committed { url, history } => {
                tab.url = url;
                tab.history = history;
                tab.title.clear();
                tab.scroll = (0, 0);
                tab.accepts_text = false;
                tab.commits += 1;
                self.ask_rewrite(id, false);
            }
            LoadEvent::Finished => tab.phase = Phase::Ready,
            LoadEvent::Failed { url, reason } => {
                tab.requested = url;
                tab.phase = Phase::Failed(reason);
                self.ask_rewrite(id, true);
            }
            LoadEvent::Stopped => {
                tab.phase = if tab.url.is_empty() {
                    Phase::Blank
                } else {
                    Phase::Ready
                };
                self.ask_rewrite(id, false);
            }
        }
    }

    fn page(&mut self, id: TabId, state: PageState) {
        let Some(tab) = self.tab_mut(id) else {
            return;
        };
        tab.title = state.title;
        tab.scroll = state.scroll;
        tab.accepts_text = state.focused.is_some_and(|focused| focused.accepts_text);
        // A change within the document, such as a fragment or `pushState`.
        if !state.url.is_empty() && state.url != tab.url && tab.commits > 0 {
            tab.url = state.url;
            self.ask_rewrite(id, false);
        }
    }
}
