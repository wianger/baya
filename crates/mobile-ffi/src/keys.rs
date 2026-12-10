//! The phone's keys, as the FFI hands them over; encoded by
//! [`core_reducer::keys`], which the desktop shares.

use core_reducer::keys::{Key, Mods};

/// A key that is not text, or text with modifiers held.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum KeyView {
    /// A character, as the keyboard typed it (already shifted).
    Char {
        text: String,
    },
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1 to F12.
    Function {
        n: u8,
    },
}

/// Modifiers held, from the keyboard or the sticky bar.
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent modifier keys"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct ModsView {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
}

impl From<KeyView> for Key {
    fn from(key: KeyView) -> Self {
        match key {
            KeyView::Char { text } => Self::Char { text },
            KeyView::Enter => Self::Enter,
            KeyView::Tab => Self::Tab,
            KeyView::Backspace => Self::Backspace,
            KeyView::Escape => Self::Escape,
            KeyView::Up => Self::Up,
            KeyView::Down => Self::Down,
            KeyView::Left => Self::Left,
            KeyView::Right => Self::Right,
            KeyView::Home => Self::Home,
            KeyView::End => Self::End,
            KeyView::PageUp => Self::PageUp,
            KeyView::PageDown => Self::PageDown,
            KeyView::Insert => Self::Insert,
            KeyView::Delete => Self::Delete,
            KeyView::Function { n } => Self::Function { n },
        }
    }
}

impl From<ModsView> for Mods {
    fn from(mods: ModsView) -> Self {
        Self {
            shift: mods.shift,
            alt: mods.alt,
            ctrl: mods.ctrl,
            meta: mods.meta,
        }
    }
}
