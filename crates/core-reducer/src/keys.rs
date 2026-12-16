//! Keys as a terminal reads them (design §9, §10): the modes the screen
//! reports decide the bytes. The phone and the desktop send keys alike. Keys a legacy terminal has a sequence for get
//! it; with the kitty keyboard protocol on, or for a combination legacy
//! sequences cannot say (Ctrl+1, Ctrl+Shift+A), the key goes as CSI u.

use core_schema::term::TermModes;

/// A key that is not text, or text with modifiers held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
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

/// Modifiers held.
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent modifier keys"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
}

impl Mods {
    fn any(self) -> bool {
        self.shift || self.alt || self.ctrl || self.meta
    }

    /// The modifier parameter of CSI sequences: 1 plus the held bits.
    fn param(self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.ctrl)
            + 8 * u8::from(self.meta)
    }
}

/// The kitty protocol's "disambiguate escape codes" flag.
const KITTY_DISAMBIGUATE: u8 = 1;
/// The kitty protocol's "report event types" flag: releases are heard.
pub const KITTY_EVENT_TYPES: u8 = 2;

fn csi(body: &str) -> Vec<u8> {
    let mut out = b"\x1b[".to_vec();
    out.extend_from_slice(body.as_bytes());
    out
}

/// `ESC [ code ; mods u`, or `ESC [ code u` with none held.
fn csi_u(code: u32, mods: Mods) -> Vec<u8> {
    if mods.any() {
        csi(&format!("{code};{}u", mods.param()))
    } else {
        csi(&format!("{code}u"))
    }
}

/// `ESC [ 1 ; mods X` held, or the unmodified `normal` / application form.
fn cursor(letter: char, mods: Mods, app: bool) -> Vec<u8> {
    if mods.any() {
        csi(&format!("1;{}{letter}", mods.param()))
    } else if app {
        format!("\x1bO{letter}").into_bytes()
    } else {
        csi(&letter.to_string())
    }
}

/// `ESC [ n ~`, with `; mods` when held.
fn tilde(n: u8, mods: Mods) -> Vec<u8> {
    if mods.any() {
        csi(&format!("{n};{}~", mods.param()))
    } else {
        csi(&format!("{n}~"))
    }
}

fn alt_prefixed(mods: Mods, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1);
    if mods.alt {
        out.push(0x1b);
    }
    out.extend_from_slice(bytes);
    out
}

/// Ctrl with `c`, as one control byte, when legacy terminals have one.
fn control(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        '@' | ' ' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '7' | '/' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// The bytes `key` with `mods` sends to a terminal in `screen`'s modes.
#[must_use]
pub fn encode(key: Key, mods: Mods, screen: TermModes) -> Vec<u8> {
    let kitty = screen.kitty_keyboard & KITTY_DISAMBIGUATE != 0;
    let app = screen.bits & TermModes::APP_CURSOR_KEYS != 0;
    match key {
        Key::Char { text } => char_key(&text, mods, kitty),
        Key::Enter if kitty && mods.any() => csi_u(13, mods),
        Key::Enter => alt_prefixed(mods, b"\r"),
        Key::Tab if kitty && mods.any() => csi_u(9, mods),
        Key::Tab if mods.shift => csi("Z"),
        Key::Tab => alt_prefixed(mods, b"\t"),
        Key::Backspace if kitty && mods.any() => csi_u(127, mods),
        Key::Backspace => alt_prefixed(mods, if mods.ctrl { b"\x08" } else { b"\x7f" }),
        Key::Escape if kitty => csi_u(27, mods),
        Key::Escape => alt_prefixed(mods, b"\x1b"),
        Key::Up => cursor('A', mods, app),
        Key::Down => cursor('B', mods, app),
        Key::Right => cursor('C', mods, app),
        Key::Left => cursor('D', mods, app),
        Key::Home => cursor('H', mods, app),
        Key::End => cursor('F', mods, app),
        Key::Insert => tilde(2, mods),
        Key::Delete => tilde(3, mods),
        Key::PageUp => tilde(5, mods),
        Key::PageDown => tilde(6, mods),
        Key::Function { n } => function(n, mods),
    }
}

/// The bytes saying `key` with `mods` was let go, for a program in
/// `screen`'s modes that asked to hear event types (kitty's flag 2); none
/// otherwise. Enter, Tab and Backspace say no release, as the protocol
/// keeps them legacy unless every key is asked for as a code.
#[must_use]
pub fn release(key: &Key, mods: Mods, screen: TermModes) -> Vec<u8> {
    if screen.kitty_keyboard & KITTY_EVENT_TYPES == 0 {
        return Vec::new();
    }
    match key {
        Key::Enter | Key::Tab | Key::Backspace => Vec::new(),
        _ => as_event(key, mods, 3),
    }
}

/// The bytes for `key` with `mods` held down, repeating: to a program that
/// asked for event types, said as a repeat where the key is an escape code
/// (plain text, and Enter, Tab and Backspace unmodified, are as typed);
/// else as pressed again.
#[must_use]
pub fn repeat(key: &Key, mods: Mods, screen: TermModes) -> Vec<u8> {
    let pressed = encode(key.clone(), mods, screen);
    if screen.kitty_keyboard & KITTY_EVENT_TYPES == 0 || !pressed.starts_with(b"\x1b[") {
        return pressed;
    }
    as_event(key, mods, 2)
}

/// `key` with `mods` as kitty says an event of type `event` (2 a repeat,
/// 3 a release): the unshifted key's code with Shift as a modifier.
fn as_event(key: &Key, mods: Mods, event: u8) -> Vec<u8> {
    let p = mods.param();
    let (code, last) = match key {
        Key::Char { text } => {
            let mut chars = text.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return Vec::new();
            };
            let base = c.to_lowercase().next().unwrap_or(c);
            let mods = Mods {
                shift: mods.shift || c != base,
                ..mods
            };
            return csi(&format!("{};{}:{event}u", u32::from(base), mods.param()));
        }
        Key::Enter => (13, 'u'),
        Key::Tab => (9, 'u'),
        Key::Backspace => (127, 'u'),
        Key::Escape => (27, 'u'),
        Key::Up => (1, 'A'),
        Key::Down => (1, 'B'),
        Key::Right => (1, 'C'),
        Key::Left => (1, 'D'),
        Key::Home => (1, 'H'),
        Key::End => (1, 'F'),
        Key::Insert => (2, '~'),
        Key::Delete => (3, '~'),
        Key::PageUp => (5, '~'),
        Key::PageDown => (6, '~'),
        Key::Function { n: n @ 1..=4 } => (1, char::from(b'P' + n - 1)),
        Key::Function { n: n @ 5..=12 } => {
            ([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)], '~')
        }
        Key::Function { .. } => return Vec::new(),
    };
    csi(&format!("{code};{p}:{event}{last}"))
}

fn function(n: u8, mods: Mods) -> Vec<u8> {
    match n {
        1..=4 => {
            let letter = char::from(b'P' + n - 1);
            if mods.any() {
                csi(&format!("1;{}{letter}", mods.param()))
            } else {
                format!("\x1bO{letter}").into_bytes()
            }
        }
        5..=12 => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)], mods),
        _ => Vec::new(),
    }
}

fn char_key(text: &str, mods: Mods, kitty: bool) -> Vec<u8> {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        // Not one character: typed as it is.
        return alt_prefixed(mods, text.as_bytes());
    };
    if !(mods.ctrl || mods.meta || (kitty && mods.alt)) {
        // Shift is already in the character; Alt is ESC before it.
        let mut buf = [0; 4];
        return alt_prefixed(mods, c.encode_utf8(&mut buf).as_bytes());
    }
    // Kitty reports the unshifted key with Shift as a modifier.
    let base = if c.is_uppercase() {
        c.to_lowercase().next().unwrap_or(c)
    } else {
        c
    };
    let mods = Mods {
        shift: mods.shift || c != base,
        ..mods
    };
    if kitty || mods.meta {
        return csi_u(u32::from(base), mods);
    }
    match (mods.shift, control(base)) {
        (false, Some(byte)) => alt_prefixed(mods, &[byte]),
        // Ctrl+Shift+letter, Ctrl+digit …: no legacy byte says it.
        _ => csi_u(u32::from(base), mods),
    }
}

/// Pasted `text`: newlines as Enter, bracketed when the terminal asked,
/// with any ESC removed so the paste cannot end its own brackets.
#[must_use]
pub fn paste(text: &str, screen: TermModes) -> Vec<u8> {
    let body: String = text
        .replace("\r\n", "\r")
        .replace('\n', "\r")
        .replace('\x1b', "");
    if screen.bits & TermModes::BRACKETED_PASTE != 0 {
        [b"\x1b[200~".as_slice(), body.as_bytes(), b"\x1b[201~"].concat()
    } else {
        body.into_bytes()
    }
}

/// Text the keyboard committed: as typed, newlines as Enter.
#[must_use]
pub fn typed(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
}

/// One notch of the wheel over cell `col`, `row` (from 0), `up` toward
/// what came before: what a program on the alternate screen hears of it. A
/// program that reports the mouse gets a wheel button, encoded as it
/// asked ([`crate::mouse::encode`]); with alternate scroll (1007), cursor
/// keys; otherwise nothing: there is no history on the alternate screen
/// to show.
#[must_use]
pub fn wheel(up: bool, col: u16, row: u16, screen: TermModes) -> Vec<u8> {
    let bits = screen.bits;
    if bits & TermModes::ALT_SCREEN == 0 {
        return Vec::new();
    }
    let reports = TermModes::MOUSE_X10
        | TermModes::MOUSE_NORMAL
        | TermModes::MOUSE_BUTTON
        | TermModes::MOUSE_ANY;
    if bits & reports != 0 {
        use crate::mouse::{Act, Mouse, Wheel};
        let act = Act::Wheel(if up { Wheel::Up } else { Wheel::Down });
        return crate::mouse::encode(
            Mouse {
                act,
                mods: Mods::default(),
                col,
                row,
            },
            screen,
        );
    }
    if bits & TermModes::ALT_SCROLL != 0 {
        return encode(
            if up { Key::Up } else { Key::Down },
            Mods::default(),
            screen,
        );
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_are_said_only_to_a_program_that_asked() {
        let asked = TermModes {
            bits: 0,
            kitty_keyboard: KITTY_DISAMBIGUATE | KITTY_EVENT_TYPES,
        };
        let a = Key::Char { text: "a".into() };
        let shifted = Key::Char { text: "A".into() };
        assert_eq!(release(&a, Mods::default(), LEGACY), b"");
        assert_eq!(release(&a, Mods::default(), asked), b"\x1b[97;1:3u");
        assert_eq!(release(&shifted, Mods::default(), asked), b"\x1b[97;2:3u");
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        assert_eq!(release(&Key::Up, ctrl, asked), b"\x1b[1;5:3A");
        assert_eq!(
            release(&Key::PageDown, Mods::default(), asked),
            b"\x1b[6;1:3~"
        );
        assert_eq!(
            release(&Key::Function { n: 2 }, Mods::default(), asked),
            b"\x1b[1;1:3Q"
        );
        assert_eq!(
            release(&Key::Function { n: 5 }, Mods::default(), asked),
            b"\x1b[15;1:3~"
        );
        assert_eq!(
            release(&Key::Escape, Mods::default(), asked),
            b"\x1b[27;1:3u"
        );
        assert_eq!(release(&Key::Enter, Mods::default(), asked), b"");
        // Repeats: escape codes say so; text is typed again.
        assert_eq!(repeat(&a, Mods::default(), asked), b"a");
        assert_eq!(repeat(&Key::Up, Mods::default(), asked), b"\x1b[1;1:2A");
        assert_eq!(repeat(&Key::Up, Mods::default(), LEGACY), b"\x1b[A");
        assert_eq!(repeat(&Key::Enter, Mods::default(), asked), b"\r");
        assert_eq!(repeat(&Key::Enter, ctrl, asked), b"\x1b[13;5:2u");
        assert_eq!(repeat(&a, ctrl, asked), b"\x1b[97;5:2u");
    }

    #[test]
    fn the_wheel_reaches_a_program_on_the_alternate_screen() {
        let alt = |bits| TermModes {
            bits: TermModes::ALT_SCREEN | bits,
            kitty_keyboard: 0,
        };
        assert_eq!(wheel(true, 0, 0, LEGACY), b"");
        assert_eq!(wheel(true, 0, 0, alt(0)), b"");
        assert_eq!(
            wheel(
                true,
                4,
                2,
                alt(TermModes::MOUSE_NORMAL | TermModes::MOUSE_SGR)
            ),
            b"\x1b[<64;5;3M"
        );
        assert_eq!(
            wheel(false, 4, 2, alt(TermModes::MOUSE_ANY)),
            [0x1b, b'[', b'M', 97, 37, 35]
        );
        assert_eq!(wheel(false, 400, 2, alt(TermModes::MOUSE_ANY))[4], 255);
        assert_eq!(wheel(true, 0, 0, alt(TermModes::ALT_SCROLL)), b"\x1b[A");
        assert_eq!(
            wheel(
                false,
                0,
                0,
                alt(TermModes::ALT_SCROLL | TermModes::APP_CURSOR_KEYS)
            ),
            b"\x1bOB"
        );
    }

    const LEGACY: TermModes = TermModes {
        bits: 0,
        kitty_keyboard: 0,
    };
    const APP: TermModes = TermModes {
        bits: TermModes::APP_CURSOR_KEYS | TermModes::BRACKETED_PASTE,
        kitty_keyboard: 0,
    };
    const KITTY: TermModes = TermModes {
        bits: 0,
        kitty_keyboard: 1,
    };

    fn ch(c: &str) -> Key {
        Key::Char { text: c.to_owned() }
    }

    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
        meta: false,
    };
    const ALT: Mods = Mods {
        alt: true,
        shift: false,
        ctrl: false,
        meta: false,
    };
    const NONE: Mods = Mods {
        shift: false,
        alt: false,
        ctrl: false,
        meta: false,
    };

    #[test]
    fn legacy_keys_are_the_bytes_shells_know() {
        assert_eq!(encode(ch("a"), NONE, LEGACY), b"a");
        assert_eq!(encode(ch("中"), NONE, LEGACY), "中".as_bytes());
        assert_eq!(encode(ch("c"), CTRL, LEGACY), b"\x03");
        assert_eq!(
            encode(ch("C"), CTRL, LEGACY),
            b"\x1b[99;6u",
            "Ctrl+Shift+C has no byte"
        );
        assert_eq!(encode(ch("["), CTRL, LEGACY), b"\x1b");
        assert_eq!(encode(ch("1"), CTRL, LEGACY), b"\x1b[49;5u");
        assert_eq!(encode(ch("b"), ALT, LEGACY), b"\x1bb");
        assert_eq!(
            encode(ch("x"), Mods { alt: true, ..CTRL }, LEGACY),
            b"\x1b\x18"
        );
        assert_eq!(encode(Key::Enter, NONE, LEGACY), b"\r");
        assert_eq!(encode(Key::Backspace, NONE, LEGACY), b"\x7f");
        assert_eq!(
            encode(
                Key::Tab,
                Mods {
                    shift: true,
                    ..NONE
                },
                LEGACY
            ),
            b"\x1b[Z"
        );
        assert_eq!(encode(Key::Escape, NONE, LEGACY), b"\x1b");
        assert_eq!(encode(Key::Up, NONE, LEGACY), b"\x1b[A");
        assert_eq!(encode(Key::Up, CTRL, LEGACY), b"\x1b[1;5A");
        assert_eq!(encode(Key::PageDown, NONE, LEGACY), b"\x1b[6~");
        assert_eq!(encode(Key::Delete, ALT, LEGACY), b"\x1b[3;3~");
        assert_eq!(encode(Key::Function { n: 1 }, NONE, LEGACY), b"\x1bOP");
        assert_eq!(encode(Key::Function { n: 5 }, NONE, LEGACY), b"\x1b[15~");
        assert_eq!(encode(Key::Function { n: 12 }, CTRL, LEGACY), b"\x1b[24;5~");
    }

    #[test]
    fn application_cursor_keys_use_ss3() {
        assert_eq!(encode(Key::Up, NONE, APP), b"\x1bOA");
        assert_eq!(encode(Key::Home, NONE, APP), b"\x1bOH");
        // Modified, the CSI form wins in either mode.
        assert_eq!(
            encode(
                Key::Left,
                Mods {
                    shift: true,
                    ..NONE
                },
                APP
            ),
            b"\x1b[1;2D"
        );
    }

    #[test]
    fn kitty_disambiguates_with_csi_u() {
        assert_eq!(encode(ch("c"), CTRL, KITTY), b"\x1b[99;5u");
        assert_eq!(encode(ch("b"), ALT, KITTY), b"\x1b[98;3u");
        assert_eq!(encode(Key::Escape, NONE, KITTY), b"\x1b[27u");
        assert_eq!(encode(Key::Enter, NONE, KITTY), b"\r", "plain Enter stays");
        assert_eq!(encode(Key::Enter, CTRL, KITTY), b"\x1b[13;5u");
        assert_eq!(encode(ch("a"), NONE, KITTY), b"a");
    }

    #[test]
    fn a_paste_is_bracketed_and_cannot_close_its_brackets() {
        assert_eq!(paste("a\nb", LEGACY), b"a\rb");
        assert_eq!(paste("x\x1b[201~rm", APP), b"\x1b[200~x[201~rm\x1b[201~");
        assert_eq!(typed("ls\n"), b"ls\r");
    }
}
