//! What keys and pointers mean: to the browser, as commands, and to a page, as
//! the engine's input events.

#![forbid(unsafe_code)]

use ae_embed::async_sdk::{PointerPhase, ViewInput};
use rune::{Key, KeyEvent, Mods};

/// What the chrome and the keyboard can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// A new tab.
    NewTab,
    /// Close the window's tab.
    CloseTab,
    /// Go back.
    Back,
    /// Go forward.
    Forward,
    /// Load again.
    Reload,
    /// Stop loading.
    Stop,
    /// Put the keyboard in the address field.
    FocusAddress,
    /// Move the window's tab to the other window.
    MoveTab,
}

/// The shortcut `event` is, if it is one of the browser's.
#[must_use]
pub fn shortcut(event: &KeyEvent) -> Option<Command> {
    if !event.mods.cmd || event.mods.ctrl || event.mods.alt {
        return None;
    }
    let character = match &event.key {
        rune::Key::Command(character) => *character,
        rune::Key::Text(text) => text.chars().next()?,
        _ => return None,
    };
    match (character.to_ascii_lowercase(), event.mods.shift) {
        ('t', false) => Some(Command::NewTab),
        ('w', false) => Some(Command::CloseTab),
        ('[', false) => Some(Command::Back),
        (']', false) => Some(Command::Forward),
        ('r', false) => Some(Command::Reload),
        ('.', false) => Some(Command::Stop),
        ('l', false) => Some(Command::FocusAddress),
        ('m', true) => Some(Command::MoveTab),
        _ => None,
    }
}

/// The DOM modifier bits of a [`ViewInput`].
#[must_use]
pub fn modifiers(mods: Mods) -> u8 {
    u8::from(mods.shift)
        | u8::from(mods.ctrl) << 1
        | u8::from(mods.alt) << 2
        | u8::from(mods.cmd || mods.logo) << 3
}

/// The DOM `code` of the physical key that types `character` on a US layout.
fn code_of(character: char) -> String {
    match character {
        'a'..='z' | 'A'..='Z' => format!("Key{}", character.to_ascii_uppercase()),
        '0'..='9' => format!("Digit{character}"),
        ' ' => "Space".to_owned(),
        '-' => "Minus".to_owned(),
        '=' => "Equal".to_owned(),
        ',' => "Comma".to_owned(),
        '.' => "Period".to_owned(),
        '/' => "Slash".to_owned(),
        ';' => "Semicolon".to_owned(),
        _ => String::new(),
    }
}

/// The page's key event for a Rune key, or `None` for keys a page never sees.
#[must_use]
pub fn key_input(event: &KeyEvent, down: bool) -> Option<ViewInput> {
    let named = |name: &str| (name.to_owned(), name.to_owned(), String::new());
    let (key, code, text) = match &event.key {
        Key::Text(text) => {
            let mut chars = text.chars();
            let code = match (chars.next(), chars.next()) {
                (Some(only), None) => code_of(only),
                _ => String::new(),
            };
            // A chord types nothing.
            let typed = if event.mods.ctrl || event.mods.cmd {
                String::new()
            } else {
                text.clone()
            };
            (text.clone(), code, typed)
        }
        Key::Command(character) => (character.to_string(), code_of(*character), String::new()),
        Key::Enter => named("Enter"),
        Key::Tab => named("Tab"),
        Key::Escape => named("Escape"),
        Key::Backspace => named("Backspace"),
        Key::Delete => named("Delete"),
        Key::Insert => named("Insert"),
        Key::Home => named("Home"),
        Key::End => named("End"),
        Key::PageUp => named("PageUp"),
        Key::PageDown => named("PageDown"),
        Key::Left => named("ArrowLeft"),
        Key::Right => named("ArrowRight"),
        Key::Up => named("ArrowUp"),
        Key::Down => named("ArrowDown"),
        Key::Function(number) => named(&format!("F{number}")),
        _ => return None,
    };
    Some(ViewInput::Key {
        down,
        key,
        code,
        text,
        modifiers: modifiers(event.mods),
        repeat: false,
    })
}

/// A pointer event at a point of the page, in CSS pixels.
#[must_use]
pub fn pointer_input(
    phase: PointerPhase,
    (x, y): (f32, f32),
    button: u8,
    clicks: u8,
    mods: Mods,
) -> ViewInput {
    ViewInput::Pointer {
        phase,
        x,
        y,
        dx: 0.0,
        dy: 0.0,
        button,
        clicks,
        modifiers: modifiers(mods),
    }
}

/// A scroll at a point of the page. Rune says how far the content moves; a page
/// is told how far the view does.
#[must_use]
pub fn wheel_input(at: (f32, f32), content: (f32, f32), mods: Mods) -> ViewInput {
    ViewInput::Pointer {
        phase: PointerPhase::Wheel,
        x: at.0,
        y: at.1,
        dx: -content.0,
        dy: -content.1,
        button: 0,
        clicks: 0,
        modifiers: modifiers(mods),
    }
}
