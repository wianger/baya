//! The mouse as a terminal program reads it (round M, M7c): what it asked
//! to hear (X10 presses, 1000 presses and releases, 1002 drags too, 1003
//! all motion) in the encoding it asked for (SGR 1006, urxvt 1015, UTF-8
//! 1005, else the legacy bytes, which cannot say a cell past 223: a
//! click there is not sent, a notch of the wheel is, at the last cell
//! they can say, as where it scrolls hardly matters).

use core_schema::term::TermModes;

use crate::keys::Mods;

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

/// What the mouse did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Press(Button),
    Release(Button),
    /// Moved with `Some` button held, or none.
    Moved(Option<Button>),
    /// One notch of the wheel: up toward what came before, or down; or
    /// sideways, left or right.
    Wheel(Wheel),
}

/// A notch of the wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wheel {
    Up,
    Down,
    Left,
    Right,
}

/// A mouse event at cell `col`, `row` of the screen, from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mouse {
    pub act: Act,
    pub mods: Mods,
    pub col: u16,
    pub row: u16,
}

/// What a program asked to hear of the mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tracking {
    /// X10 (9): presses, without modifiers.
    Presses,
    /// 1000: presses, releases and the wheel.
    Clicks,
    /// 1002: and moves with a button held.
    Drags,
    /// 1003: and every move.
    Moves,
}

/// What `screen`'s program asked to hear of the mouse, if anything.
#[must_use]
pub fn tracking(screen: TermModes) -> Option<Tracking> {
    let bits = screen.bits;
    [
        (TermModes::MOUSE_ANY, Tracking::Moves),
        (TermModes::MOUSE_BUTTON, Tracking::Drags),
        (TermModes::MOUSE_NORMAL, Tracking::Clicks),
        (TermModes::MOUSE_X10, Tracking::Presses),
    ]
    .into_iter()
    .find(|(bit, _)| bits & bit != 0)
    .map(|(_, tracking)| tracking)
}

/// The bytes `screen`'s program hears of `mouse`: none if it did not ask
/// for that, or the legacy bytes cannot say where.
#[must_use]
pub fn encode(mouse: Mouse, screen: TermModes) -> Vec<u8> {
    let Some(tracking) = tracking(screen) else {
        return Vec::new();
    };
    let heard = match mouse.act {
        Act::Press(_) => true,
        Act::Wheel(_) | Act::Release(_) => tracking >= Tracking::Clicks,
        Act::Moved(Some(_)) => tracking >= Tracking::Drags,
        Act::Moved(None) => tracking >= Tracking::Moves,
    };
    // X10 has neither the wheel nor releases.
    if !heard || (tracking == Tracking::Presses && matches!(mouse.act, Act::Wheel(_))) {
        return Vec::new();
    }
    let number = |button: Button| match button {
        Button::Left => 0u16,
        Button::Middle => 1,
        Button::Right => 2,
    };
    let bits = screen.bits;
    let sgr = bits & TermModes::MOUSE_SGR != 0;
    let mut code = match mouse.act {
        Act::Press(button) => number(button),
        // Only SGR says which button went up.
        Act::Release(button) if sgr => number(button),
        Act::Release(_) => 3,
        Act::Moved(button) => 32 + button.map_or(3, number),
        Act::Wheel(Wheel::Up) => 64,
        Act::Wheel(Wheel::Down) => 65,
        Act::Wheel(Wheel::Left) => 66,
        Act::Wheel(Wheel::Right) => 67,
    };
    if tracking != Tracking::Presses {
        let m = mouse.mods;
        code += 4 * u16::from(m.shift) + 8 * u16::from(m.alt || m.meta) + 16 * u16::from(m.ctrl);
    }
    let (x, y) = (u32::from(mouse.col) + 1, u32::from(mouse.row) + 1);
    if sgr {
        let end = if matches!(mouse.act, Act::Release(_)) {
            'm'
        } else {
            'M'
        };
        return format!("\x1b[<{code};{x};{y}{end}").into_bytes();
    }
    let code = u32::from(code) + 32;
    if bits & TermModes::MOUSE_URXVT != 0 {
        return format!("\x1b[{code};{x};{y}M").into_bytes();
    }
    let mut out = b"\x1b[M".to_vec();
    if bits & TermModes::MOUSE_UTF8 != 0 {
        // Each a character, up to 2015 (and 2047 with the 32 added).
        for n in [code, x + 32, y + 32] {
            let Some(c) = char::from_u32(n).filter(|_| n < 2048) else {
                return Vec::new();
            };
            let mut buf = [0; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
        return out;
    }
    let wheel = matches!(mouse.act, Act::Wheel(_));
    for n in [code, x + 32, y + 32] {
        match u8::try_from(n) {
            Ok(byte) => out.push(byte),
            Err(_) if wheel => out.push(u8::MAX),
            Err(_) => return Vec::new(),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(bits: u32) -> TermModes {
        TermModes {
            bits,
            kitty_keyboard: 0,
        }
    }

    fn at(act: Act, col: u16, row: u16) -> Mouse {
        Mouse {
            act,
            mods: Mods::default(),
            col,
            row,
        }
    }

    #[test]
    fn nothing_is_heard_unasked() {
        let left = at(Act::Press(Button::Left), 0, 0);
        assert_eq!(encode(left, screen(0)), b"");
        assert_eq!(encode(left, screen(TermModes::MOUSE_SGR)), b"");
    }

    #[test]
    fn each_tracking_hears_its_own() {
        let normal = screen(TermModes::MOUSE_NORMAL | TermModes::MOUSE_SGR);
        let drags = screen(TermModes::MOUSE_BUTTON | TermModes::MOUSE_SGR);
        let moves = screen(TermModes::MOUSE_ANY | TermModes::MOUSE_SGR);
        let drag = at(Act::Moved(Some(Button::Left)), 4, 2);
        let hover = at(Act::Moved(None), 4, 2);
        assert_eq!(encode(drag, normal), b"");
        assert_eq!(encode(drag, drags), b"\x1b[<32;5;3M");
        assert_eq!(encode(hover, drags), b"");
        assert_eq!(encode(hover, moves), b"\x1b[<35;5;3M");
        // X10: presses only, never modifiers, never the wheel.
        let x10 = screen(TermModes::MOUSE_X10);
        let mut right = at(Act::Press(Button::Right), 0, 0);
        right.mods.ctrl = true;
        assert_eq!(encode(right, x10), b"\x1b[M\x22\x21\x21");
        assert_eq!(encode(at(Act::Release(Button::Right), 0, 0), x10), b"");
        assert_eq!(encode(at(Act::Wheel(Wheel::Up), 0, 0), x10), b"");
    }

    #[test]
    fn each_encoding_says_it_its_way() {
        let press = at(Act::Press(Button::Middle), 9, 19);
        let release = at(Act::Release(Button::Middle), 9, 19);
        let sgr = screen(TermModes::MOUSE_NORMAL | TermModes::MOUSE_SGR);
        assert_eq!(encode(press, sgr), b"\x1b[<1;10;20M");
        assert_eq!(encode(release, sgr), b"\x1b[<1;10;20m");
        let urxvt = screen(TermModes::MOUSE_NORMAL | TermModes::MOUSE_URXVT);
        assert_eq!(encode(press, urxvt), b"\x1b[33;10;20M");
        assert_eq!(encode(release, urxvt), b"\x1b[35;10;20M");
        let legacy = screen(TermModes::MOUSE_NORMAL);
        assert_eq!(encode(press, legacy), b"\x1b[M\x21\x2a\x34");
        // Past 223 the legacy bytes cannot say where; UTF-8 can.
        let far = at(Act::Press(Button::Left), 300, 0);
        assert_eq!(encode(far, legacy), b"");
        let notch = at(Act::Wheel(Wheel::Down), 300, 0);
        assert_eq!(encode(notch, legacy), b"\x1b[M\x61\xff\x21");
        let utf8 = screen(TermModes::MOUSE_NORMAL | TermModes::MOUSE_UTF8);
        assert_eq!(encode(far, utf8), "\x1b[M\u{20}\u{14d}\u{21}".as_bytes());
        // SGR wins over the others.
        let both = screen(TermModes::MOUSE_NORMAL | TermModes::MOUSE_SGR | TermModes::MOUSE_URXVT);
        assert_eq!(encode(press, both), b"\x1b[<1;10;20M");
    }

    #[test]
    fn modifiers_and_the_wheel_are_said() {
        let sgr = screen(TermModes::MOUSE_NORMAL | TermModes::MOUSE_SGR);
        let mut press = at(Act::Press(Button::Left), 0, 0);
        press.mods = Mods {
            shift: true,
            alt: true,
            ctrl: true,
            meta: false,
        };
        assert_eq!(encode(press, sgr), b"\x1b[<28;1;1M");
        assert_eq!(
            encode(at(Act::Wheel(Wheel::Up), 0, 0), sgr),
            b"\x1b[<64;1;1M"
        );
        assert_eq!(
            encode(at(Act::Wheel(Wheel::Right), 0, 0), sgr),
            b"\x1b[<67;1;1M"
        );
    }
}
