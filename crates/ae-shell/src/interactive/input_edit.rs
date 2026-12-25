//! Caret movement a host asks a focused text control for. The page's realm owns
//! the control's caret, selection and composition; the dispatcher moves them.

/// Direction for keyboard caret movement inside a focused text control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretMove {
    /// Move one scalar left.
    Left,
    /// Move one scalar right.
    Right,
    /// Move to start of control text (`Home` / `Cmd+Left`).
    Home,
    /// Move to end of control text (`End` / `Cmd+Right`).
    End,
}
