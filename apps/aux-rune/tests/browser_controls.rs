//! Headless tests of the browser model and of what keys mean: pending versus
//! committed addresses, state that comes only from the engine, tabs and their
//! views, history controls and recovery. The engine is a recording stand-in, so
//! what is under test is every rule the model adds to it.

#![cfg(target_os = "macos")]
#![deny(unsafe_code)]
// A test that cannot set up its fixture has failed; `expect` is the right report.
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../src/input.rs"]
#[allow(dead_code)]
mod input;
#[path = "../src/shell.rs"]
#[allow(dead_code)]
mod shell;

use ae_embed::async_sdk::{
    FocusedElement, HistoryState, LoadEvent, PageState, PointerPhase, ViewInput,
};
use rune::{Key, KeyEvent, Mods};
use shell::{Extent, Notice, Phase, Shell, TabId, ViewKey, Views, url_of};

const ALPHA: &str = "https://alpha.example/";
const BETA: &str = "https://beta.example/";

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Open(u64),
    Close(u64),
    Navigate(u64, String),
    Reload(u64),
    Back(u64),
    Forward(u64),
    Stop(u64),
    Visible(u64, bool),
    Resize(u64, u32, u32),
    Tree(u64),
}

#[derive(Default)]
struct Recorder(Vec<Call>);

impl Recorder {
    fn take(&mut self) -> Vec<Call> {
        std::mem::take(&mut self.0)
    }
}

impl Views for Recorder {
    fn open(&mut self, key: ViewKey, _: Extent) -> Result<(), String> {
        self.0.push(Call::Open(key.0));
        Ok(())
    }
    fn close(&mut self, key: ViewKey) {
        self.0.push(Call::Close(key.0));
    }
    fn navigate(&mut self, key: ViewKey, url: &str) {
        self.0.push(Call::Navigate(key.0, url.to_owned()));
    }
    fn reload(&mut self, key: ViewKey) {
        self.0.push(Call::Reload(key.0));
    }
    fn back(&mut self, key: ViewKey) {
        self.0.push(Call::Back(key.0));
    }
    fn forward(&mut self, key: ViewKey) {
        self.0.push(Call::Forward(key.0));
    }
    fn stop(&mut self, key: ViewKey) {
        self.0.push(Call::Stop(key.0));
    }
    fn set_visible(&mut self, key: ViewKey, visible: bool) {
        self.0.push(Call::Visible(key.0, visible));
    }
    fn resize(&mut self, key: ViewKey, extent: Extent) {
        self.0
            .push(Call::Resize(key.0, extent.width, extent.height));
    }
    fn read_tree(&mut self, key: ViewKey) {
        self.0.push(Call::Tree(key.0));
    }
}

struct Browser {
    shell: Shell,
    views: Recorder,
}

impl Browser {
    fn new() -> Self {
        Self {
            shell: Shell::default(),
            views: Recorder::default(),
        }
    }

    fn open(&mut self, url: &str) -> TabId {
        self.shell
            .open(&mut self.views, 0, Some(url))
            .expect("a tab")
    }

    fn view(&self, tab: TabId) -> ViewKey {
        self.shell.tab(tab).expect("tab").view
    }

    fn told(&mut self, notice: Notice) {
        self.shell.handle(&mut self.views, notice);
    }

    fn load(&mut self, tab: TabId, event: LoadEvent) {
        self.told(Notice::Load(self.view(tab), event));
    }

    /// What the engine says of a load that succeeds.
    fn loaded(&mut self, tab: TabId, url: &str, back: bool) {
        self.load(tab, LoadEvent::Started { url: url.into() });
        self.load(
            tab,
            LoadEvent::Committed {
                url: url.into(),
                history: HistoryState {
                    can_go_back: back,
                    can_go_forward: false,
                },
            },
        );
        self.load(tab, LoadEvent::Finished);
    }

    fn phase(&self, tab: TabId) -> Phase {
        self.shell.tab(tab).expect("tab").phase.clone()
    }

    fn url(&self, tab: TabId) -> String {
        self.shell.tab(tab).expect("tab").url.clone()
    }
}

#[test]
fn the_address_is_what_the_engine_committed_not_what_was_asked_for() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    assert_eq!(browser.url(tab), "", "asking commits nothing");
    assert_eq!(browser.shell.take_rewrite(0), Some(true), "a new selection");
    browser.load(tab, LoadEvent::Started { url: ALPHA.into() });
    assert_eq!(browser.phase(tab), Phase::Loading);
    assert_eq!(browser.url(tab), "");
    browser.loaded(tab, "https://alpha.example/moved", false);
    assert_eq!(browser.url(tab), "https://alpha.example/moved");
    assert_eq!(browser.phase(tab), Phase::Ready);
    assert_eq!(
        browser.shell.take_rewrite(0),
        Some(false),
        "a field being typed in keeps its text"
    );
}

#[test]
fn a_failed_navigation_puts_the_committed_address_back() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    browser.loaded(tab, ALPHA, false);
    browser.shell.take_rewrite(0);
    browser
        .shell
        .submit(&mut browser.views, 0, "nowhere.invalid");
    browser.load(
        tab,
        LoadEvent::Failed {
            url: "https://nowhere.invalid".into(),
            reason: "no such host".into(),
        },
    );
    assert_eq!(browser.url(tab), ALPHA);
    assert_eq!(browser.phase(tab), Phase::Failed("no such host".into()));
    assert_eq!(
        browser.shell.take_rewrite(0),
        Some(true),
        "even while typing"
    );
    browser.views.take();
    browser.shell.reload(&mut browser.views, 0);
    assert_eq!(
        browser.views.take(),
        [Call::Navigate(1, "https://nowhere.invalid".into())],
        "retry asks for what failed"
    );
}

#[test]
fn a_stopped_load_keeps_the_old_document() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    browser.loaded(tab, ALPHA, false);
    browser.shell.submit(&mut browser.views, 0, BETA);
    browser.load(tab, LoadEvent::Started { url: BETA.into() });
    browser.views.take();
    browser.shell.stop(&mut browser.views, 0);
    assert_eq!(browser.views.take(), [Call::Stop(1)]);
    browser.load(tab, LoadEvent::Stopped);
    assert_eq!(browser.phase(tab), Phase::Ready);
    assert_eq!(browser.url(tab), ALPHA);
}

#[test]
fn two_tabs_hold_independent_views() {
    let mut browser = Browser::new();
    let first = browser.open(ALPHA);
    let second = browser.open(BETA);
    assert_ne!(browser.view(first), browser.view(second));
    browser.loaded(first, ALPHA, false);
    browser.loaded(second, BETA, false);
    assert_eq!(browser.url(first), ALPHA);
    assert_eq!(browser.url(second), BETA);
}

#[test]
fn selecting_a_tab_hides_the_other_page_and_shows_this_one_at_the_window_size() {
    let mut browser = Browser::new();
    let first = browser.open(ALPHA);
    let _second = browser.open(BETA);
    let extent = Extent {
        width: 800,
        height: 600,
        scale: 2.0,
    };
    browser.shell.resize(&mut browser.views, 0, extent);
    browser.views.take();
    browser.shell.select(&mut browser.views, first);
    assert_eq!(
        browser.views.take(),
        [
            Call::Visible(2, false),
            Call::Visible(1, true),
            Call::Resize(1, 800, 600),
        ]
    );
    browser.shell.resize(&mut browser.views, 0, extent);
    assert!(
        browser.views.take().is_empty(),
        "the same size says nothing"
    );
    assert_eq!(extent.pixels(), (1600, 1200));
}

#[test]
fn a_tab_moves_to_the_other_window_with_its_view() {
    let mut browser = Browser::new();
    let first = browser.open(ALPHA);
    let second = browser.open(BETA);
    browser.views.take();
    browser.shell.move_to(&mut browser.views, second, 1);
    assert_eq!(browser.shell.active(1).map(|tab| tab.id), Some(second));
    assert_eq!(browser.shell.active(0).map(|tab| tab.id), Some(first));
    let calls = browser.views.take();
    assert!(!calls.contains(&Call::Close(2)), "the document survives");
    assert!(calls.contains(&Call::Visible(1, true)), "{calls:?}");
}

#[test]
fn closing_a_tab_destroys_its_view_and_selects_a_neighbour() {
    let mut browser = Browser::new();
    let first = browser.open(ALPHA);
    let second = browser.open(BETA);
    browser.views.take();
    browser.shell.close(&mut browser.views, second);
    let calls = browser.views.take();
    assert_eq!(calls[0], Call::Close(2));
    assert_eq!(browser.shell.active(0).map(|tab| tab.id), Some(first));
    assert!(browser.shell.tab(second).is_none());
}

#[test]
fn what_the_engine_says_of_a_closed_view_is_dropped() {
    let mut browser = Browser::new();
    let first = browser.open(ALPHA);
    let view = browser.view(first);
    browser.shell.close(&mut browser.views, first);
    let second = browser.open(BETA);
    assert_ne!(browser.view(second), view, "view identities are not reused");
    browser.told(Notice::Load(view, LoadEvent::Finished));
    browser.told(Notice::Crash(view, "gone".into()));
    assert_eq!(browser.shell.stale(), 2);
    assert_eq!(browser.phase(second), Phase::Blank);
}

#[test]
fn a_crashed_page_waits_for_a_reload() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    browser.loaded(tab, ALPHA, false);
    let other = browser.open(BETA);
    browser.loaded(other, BETA, false);
    browser.shell.select(&mut browser.views, tab);
    browser.views.take();
    browser.told(Notice::Crash(browser.view(tab), "signal 9".into()));
    assert_eq!(browser.phase(tab), Phase::Crashed("signal 9".into()));
    assert_eq!(browser.phase(other), Phase::Ready, "other tabs carry on");
    assert!(
        browser.views.take().is_empty(),
        "nothing restarts on its own"
    );
    browser.shell.reload(&mut browser.views, 0);
    assert_eq!(browser.views.take(), [Call::Reload(1)]);
    browser.loaded(tab, ALPHA, false);
    assert_eq!(browser.phase(tab), Phase::Ready);
}

#[test]
fn history_controls_do_nothing_past_either_end() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    browser.loaded(tab, ALPHA, false);
    browser.views.take();
    browser.shell.back(&mut browser.views, 0);
    browser.shell.forward(&mut browser.views, 0);
    assert!(browser.views.take().is_empty());
    assert!(browser.shell.error().is_none());
    browser.loaded(tab, BETA, true);
    browser.views.take();
    browser.shell.back(&mut browser.views, 0);
    assert_eq!(browser.views.take(), [Call::Back(1)]);
}

#[test]
fn a_loaded_document_is_read_for_accessibility_once() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    browser.views.take();
    browser.loaded(tab, ALPHA, false);
    assert_eq!(browser.views.take(), [Call::Tree(1)]);
}

#[test]
fn page_state_renames_the_tab_and_follows_changes_within_the_document() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    browser.loaded(tab, ALPHA, false);
    browser.shell.take_rewrite(0);
    browser.told(Notice::Page(
        browser.view(tab),
        PageState {
            url: format!("{ALPHA}#part"),
            title: "Alpha".into(),
            focused: Some(FocusedElement {
                accepts_text: true,
                ..FocusedElement::default()
            }),
            scroll: (0, 40),
        },
    ));
    let shown = browser.shell.tab(tab).expect("tab");
    assert_eq!(shown.label(), "Alpha");
    assert!(shown.accepts_text);
    assert_eq!(shown.scroll, (0, 40));
    assert_eq!(shown.url, format!("{ALPHA}#part"));
    assert_eq!(browser.shell.take_rewrite(0), Some(false));
}

#[test]
fn a_page_that_asks_for_a_window_gets_a_tab_beside_it() {
    let mut browser = Browser::new();
    let tab = browser.open(ALPHA);
    browser.views.take();
    browser.told(Notice::NewWindow(browser.view(tab), BETA.into()));
    assert!(
        browser
            .views
            .take()
            .contains(&Call::Navigate(2, BETA.into()))
    );
    assert_eq!(browser.shell.tabs_in(0).count(), 2);
}

#[test]
fn an_address_field_takes_hosts_and_urls() {
    assert_eq!(url_of("  "), None);
    assert_eq!(
        url_of("example.com/a"),
        Some("https://example.com/a".into())
    );
    assert_eq!(
        url_of("localhost:8000"),
        Some("http://localhost:8000".into())
    );
    assert_eq!(url_of("127.0.0.1/x"), Some("http://127.0.0.1/x".into()));
    for url in ["http://a.test/", "about:blank", "data:text/html,x"] {
        assert_eq!(url_of(url), Some(url.into()));
    }
}

fn key(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

#[test]
fn keys_reach_a_page_as_dom_keys_and_chords_type_nothing() {
    let typed = input::key_input(&key(Key::Text("a".into()), Mods::NONE), true);
    assert_eq!(
        typed,
        Some(ViewInput::Key {
            down: true,
            key: "a".into(),
            code: "KeyA".into(),
            text: "a".into(),
            modifiers: 0,
            repeat: false,
        })
    );
    let control = Mods {
        ctrl: true,
        ..Mods::NONE
    };
    assert_eq!(
        input::key_input(&key(Key::Text("a".into()), control), true),
        Some(named(true, "a", "KeyA", 2))
    );
    assert_eq!(
        input::key_input(&key(Key::Left, Mods::NONE), false),
        Some(named(false, "ArrowLeft", "ArrowLeft", 0))
    );
}

/// A key event that types nothing.
fn named(down: bool, key: &str, code: &str, modifiers: u8) -> ViewInput {
    ViewInput::Key {
        down,
        key: key.into(),
        code: code.into(),
        text: String::new(),
        modifiers,
        repeat: false,
    }
}

#[test]
fn the_browser_keeps_its_shortcuts_and_the_page_scrolls_the_way_it_is_told() {
    let command = Mods {
        cmd: true,
        ..Mods::NONE
    };
    assert_eq!(
        input::shortcut(&key(Key::Command('t'), command)),
        Some(input::Command::NewTab)
    );
    assert_eq!(
        input::shortcut(&key(Key::Text("t".into()), Mods::NONE)),
        None
    );
    // Rune says the content moves up; the page is told its view moves down.
    assert_eq!(
        input::wheel_input((3.0, 4.0), (0.0, -120.0), Mods::NONE),
        ViewInput::Pointer {
            phase: PointerPhase::Wheel,
            x: 3.0,
            y: 4.0,
            dx: 0.0,
            dy: 120.0,
            button: 0,
            clicks: 0,
            modifiers: 0,
        }
    );
}
