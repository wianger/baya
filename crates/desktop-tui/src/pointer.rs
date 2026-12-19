//! The mouse on the desk (round M, M7c). Each event goes to the first that
//! takes it: an open sheet; a press already captured (until its release);
//! the sidebar; the tabs' bar; a divider, dragged; a pane not focused,
//! which a click only focuses; then the focused pane: a program that
//! asked to hear the mouse (Shift keeps it for the desk), else the
//! wheel's history, or cursor keys for a full-screen program that asked
//! (1007).

use core_reducer::mouse::{self, Act, Button, Mouse, Tracking, Wheel};
use core_schema::ids::TermId;
use core_schema::term::TermModes;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use crate::model::{Desk, Effect, Focus};
use crate::panes::Leaf;

/// Rows the wheel moves history or a list by, a notch.
pub const WHEEL_ROWS: u16 = 3;

/// What a press went to, until its release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// Nothing more: it only focused, or fell on nothing.
    Swallowed,
    /// A divider, dragged: the way down the tree to its split.
    Divider(Vec<bool>),
    /// A program hearing the mouse, in the cells of `inner`: `button`
    /// went down at (`col`, `row`).
    Program {
        term: TermId,
        attach: u64,
        inner: Rect,
        button: MouseButton,
        at: (u16, u16),
    },
    /// A terminal's text, selected from the cell pressed once dragged, in
    /// the cells of `inner`.
    Select {
        term: TermId,
        inner: Rect,
        from: (u16, u16),
        dragged: bool,
    },
}

/// What the outer terminal is asked to report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reporting {
    /// Nothing: its own selection works.
    Off,
    /// Presses, releases, the wheel and drags (1000, 1002).
    Drags,
    /// Every move too (1003), for a program that asked for them.
    Moves,
}

impl Reporting {
    /// What to write to the outer terminal to go from `self` to `to`.
    #[must_use]
    pub fn change(self, to: Self) -> &'static str {
        match (self, to) {
            (a, b) if a == b => "",
            (_, Self::Off) => "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l",
            (Self::Off, Self::Drags) => "\x1b[?1000h\x1b[?1002h\x1b[?1006h",
            (Self::Off, Self::Moves) => "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h",
            (Self::Moves, Self::Drags) => "\x1b[?1003l",
            (Self::Drags, Self::Moves) => "\x1b[?1003h",
            _ => "",
        }
    }
}

fn mods(of: KeyModifiers) -> core_reducer::keys::Mods {
    core_reducer::keys::Mods {
        shift: of.contains(KeyModifiers::SHIFT),
        alt: of.contains(KeyModifiers::ALT),
        ctrl: of.contains(KeyModifiers::CONTROL),
        meta: of.contains(KeyModifiers::META) || of.contains(KeyModifiers::SUPER),
    }
}

fn button(of: MouseButton) -> Button {
    match of {
        MouseButton::Left => Button::Left,
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
    }
}

/// What the mouse did, as a program hears it.
fn act(kind: MouseEventKind) -> Act {
    match kind {
        MouseEventKind::Down(b) => Act::Press(button(b)),
        MouseEventKind::Up(b) => Act::Release(button(b)),
        MouseEventKind::Drag(b) => Act::Moved(Some(button(b))),
        MouseEventKind::Moved => Act::Moved(None),
        MouseEventKind::ScrollUp => Act::Wheel(Wheel::Up),
        MouseEventKind::ScrollDown => Act::Wheel(Wheel::Down),
        MouseEventKind::ScrollLeft => Act::Wheel(Wheel::Left),
        MouseEventKind::ScrollRight => Act::Wheel(Wheel::Right),
    }
}

/// The cell of `inner` nearest `at`, counted from its corner: off it,
/// at its edge.
fn nearest(inner: Rect, at: Position) -> (u16, u16) {
    (
        at.x.clamp(inner.x, inner.right().saturating_sub(1)) - inner.x,
        at.y.clamp(inner.y, inner.bottom().saturating_sub(1)) - inner.y,
    )
}

/// A pane's cells inside its border.
fn inside(rect: Rect) -> Rect {
    Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    }
}

impl Desk {
    /// Whether `term` takes input now: its screen drawn, still running.
    fn takes(&self, term: TermId) -> bool {
        self.screens
            .get(&term)
            .is_some_and(|s| s.drawn && s.ended.is_none() && s.again.is_none())
            && self.term_painted(term)
    }

    /// What the outer terminal should report of the mouse now.
    #[must_use]
    pub fn reporting(&self) -> Reporting {
        if !self.mouse {
            return Reporting::Off;
        }
        let moves = self.focus == Focus::Shell
            && self
                .focused_term()
                .and_then(|t| self.screen_of(t))
                .and_then(|(_, s)| mouse::tracking(s.modes))
                == Some(Tracking::Moves);
        if moves || matches!(self.pressed, Some(Pressed::Program { .. })) {
            Reporting::Moves
        } else {
            Reporting::Drags
        }
    }

    /// Turns the desk's use of the mouse on or off; off, the outer
    /// terminal selects as it would without the desk.
    pub(crate) fn toggle_mouse(&mut self) -> Vec<Effect> {
        self.mouse = !self.mouse;
        // A program's drag ends: off, the desk would hear no release.
        let ended = match self.pressed.take() {
            Some(Pressed::Program {
                term,
                attach,
                button,
                at: (col, row),
                ..
            }) => {
                let release = MouseEvent {
                    kind: MouseEventKind::Up(button),
                    column: 0,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                };
                self.program_hears(term, attach, release, col, row)
            }
            _ => Vec::new(),
        };
        self.note = Some(if self.mouse {
            "Mouse on: clicks, the wheel and drags go to the desk.".to_owned()
        } else {
            "Mouse off: the terminal selects as it would on its own.".to_owned()
        });
        ended
    }

    /// Takes a mouse event.
    pub fn mouse(&mut self, event: MouseEvent) -> Vec<Effect> {
        let before = self.whereabouts();
        let effects = self.mouse_taken(event);
        self.moved_by_hand(&before);
        effects
    }

    fn mouse_taken(&mut self, event: MouseEvent) -> Vec<Effect> {
        if !self.mouse {
            return Vec::new();
        }
        if matches!(event.kind, MouseEventKind::Down(_)) {
            self.disarm_leaving();
        }
        let at = Position {
            x: event.column,
            y: event.row,
        };
        // A move with no button held: a release was lost (let go outside
        // the window), and the press is over.
        if event.kind == MouseEventKind::Moved {
            self.pressed = None;
        }
        // A press goes on to what it went to, until its release.
        if let Some(pressed) = self.pressed.clone()
            && matches!(event.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_))
        {
            if matches!(event.kind, MouseEventKind::Up(_)) {
                self.pressed = None;
            }
            return self.pressed_on(pressed, event, at);
        }
        let wheel = match event.kind {
            MouseEventKind::ScrollUp => Some(true),
            MouseEventKind::ScrollDown => Some(false),
            _ => None,
        };
        let press = matches!(event.kind, MouseEventKind::Down(_));
        if self.focus.is_sheet() {
            // Lists scroll; clicks are the keyboard's.
            return wheel.map_or_else(Vec::new, |up| self.wheel_keys(up));
        }
        let Some(area) = self.panes_area else {
            return Vec::new();
        };
        if !area.contains(at) {
            if press && at.x < area.x && at.y >= area.y && at.y < area.bottom() && self.sidebar {
                self.focus = Focus::Sidebar;
            }
            return Vec::new();
        }
        let arranged = crate::view::arrange(&self.panes, area);
        if let Some((bar, _)) = arranged.bar
            && bar.contains(at)
        {
            if press && let Some(tab) = crate::view::tab_at(self, bar, at.x) {
                self.panes.go_tab(tab);
                self.keys_to_pane();
            }
            return Vec::new();
        }
        let tree_area = arranged.bar.map_or(area, |(bar, _)| Rect {
            y: bar.bottom(),
            height: area.height.saturating_sub(bar.height),
            ..area
        });
        if press
            && !self.panes.tab().zoomed
            && arranged.rects.len() > 1
            && let Some(way) = self.panes.tab().tree.divider_at(tree_area, at.x, at.y)
        {
            self.pressed = Some(Pressed::Divider(way));
            return Vec::new();
        }
        let Some(&(pane, rect)) = arranged.rects.iter().find(|(_, r)| r.contains(at)) else {
            return Vec::new();
        };
        let focused = self.panes.focused();
        if pane != focused || self.focus == Focus::Sidebar {
            // A click that focuses goes nowhere else; the wheel scrolls
            // only what has the keys.
            if press {
                self.panes.focus(pane);
                self.keys_to_pane();
                self.pressed = Some(Pressed::Swallowed);
            }
            return Vec::new();
        }
        match self.panes.leaf() {
            Leaf::Terminal(term) => self.terminal_mouse(term, inside(rect), event, at),
            Leaf::Conversation(_) | Leaf::Changes(_) => {
                wheel.map_or_else(Vec::new, |up| self.wheel_keys(up))
            }
            Leaf::Empty => Vec::new(),
        }
    }

    /// The wheel as the keys that scroll what has them.
    fn wheel_keys(&mut self, up: bool) -> Vec<Effect> {
        let code = if up { KeyCode::Up } else { KeyCode::Down };
        let mut effects = Vec::new();
        for _ in 0..WHEEL_ROWS {
            effects.extend(self.key(KeyEvent::new(code, KeyModifiers::NONE)));
        }
        effects
    }

    /// A drag or release of a press that went to `pressed`.
    fn pressed_on(&mut self, pressed: Pressed, event: MouseEvent, at: Position) -> Vec<Effect> {
        match pressed {
            Pressed::Swallowed => Vec::new(),
            Pressed::Divider(way) => {
                if let Some(area) = self.panes_area {
                    let arranged = crate::view::arrange(&self.panes, area);
                    let tree_area = arranged.bar.map_or(area, |(bar, _)| Rect {
                        y: bar.bottom(),
                        height: area.height.saturating_sub(bar.height),
                        ..area
                    });
                    let tab = self.panes.active;
                    self.panes.tabs[tab].tree.drag(&way, tree_area, at.x, at.y);
                }
                Vec::new()
            }
            Pressed::Program {
                term,
                attach,
                inner,
                ..
            } => {
                let (col, row) = nearest(inner, at);
                self.program_hears(term, attach, event, col, row)
            }
            Pressed::Select {
                term,
                inner,
                from,
                dragged,
            } => self.select_drag(term, inner, (from, dragged), event, at),
        }
    }

    /// Bytes of a mouse event for `term`'s program, through `attach`.
    fn program_hears(
        &mut self,
        term: TermId,
        attach: u64,
        event: MouseEvent,
        col: u16,
        row: u16,
    ) -> Vec<Effect> {
        let Some((now, screen)) = self.screen_of(term) else {
            return Vec::new();
        };
        if now != attach {
            return Vec::new();
        }
        let bytes = mouse::encode(
            Mouse {
                act: act(event.kind),
                mods: mods(event.modifiers),
                col,
                row,
            },
            screen.modes,
        );
        if bytes.is_empty() || !self.takes(term) {
            return Vec::new();
        }
        vec![Effect::ShellInput { term, bytes }]
    }

    /// The mouse in the focused terminal's cells.
    fn terminal_mouse(
        &mut self,
        term: TermId,
        inner: Rect,
        event: MouseEvent,
        at: Position,
    ) -> Vec<Effect> {
        if !inner.contains(at) {
            return Vec::new();
        }
        let (col, row) = (at.x - inner.x, at.y - inner.y);
        let wheel = match event.kind {
            MouseEventKind::ScrollUp => Some(true),
            MouseEventKind::ScrollDown => Some(false),
            _ => None,
        };
        let copying = self.copying.as_ref().is_some_and(|c| c.term == term);
        let Some((attach, screen)) = self.screen_of(term) else {
            return Vec::new();
        };
        let modes = screen.modes;
        let shift = event.modifiers.contains(KeyModifiers::SHIFT);
        let program = mouse::tracking(modes).is_some() && !shift && !copying;
        // A left press the program does not hear selects, once dragged.
        if !program && event.kind == MouseEventKind::Down(MouseButton::Left) {
            self.pressed = Some(Pressed::Select {
                term,
                inner,
                from: (col, row),
                dragged: false,
            });
            return Vec::new();
        }
        if copying {
            return wheel.map_or_else(Vec::new, |up| self.wheel_copy(up));
        }
        if program {
            if let MouseEventKind::Down(button) = event.kind {
                self.pressed = Some(Pressed::Program {
                    term,
                    attach,
                    inner,
                    button,
                    at: (col, row),
                });
            }
            return self.program_hears(term, attach, event, col, row);
        }
        let Some(up) = wheel else {
            return Vec::new();
        };
        if modes.bits & TermModes::ALT_SCREEN != 0 {
            // A full-screen program has no history here: cursor keys, if
            // it asked for them.
            let bytes = core_reducer::keys::wheel(up, col, row, modes);
            if bytes.is_empty() || !self.takes(term) {
                return Vec::new();
            }
            return vec![Effect::ShellInput { term, bytes }];
        }
        if !up {
            return Vec::new();
        }
        // Up through the history: copy mode, left as the wheel comes back
        // down to the end.
        let mut effects = self.enter_copy(false);
        if let Some(copying) = self.copying.as_mut() {
            copying.by_wheel = true;
        }
        effects.extend(self.wheel_copy(true));
        effects
    }

    /// The wheel in copy mode: the view moves; back at the end, copy mode
    /// the wheel opened closes.
    fn wheel_copy(&mut self, up: bool) -> Vec<Effect> {
        let Some(copying) = self.copying.as_mut() else {
            return Vec::new();
        };
        let left = copying.scroll_by(if up {
            -i64::from(WHEEL_ROWS)
        } else {
            i64::from(WHEEL_ROWS)
        });
        if left {
            self.copying = None;
            self.keys_to_pane();
            return Vec::new();
        }
        self.copy_rows()
    }

    /// A drag or the release of a press that selects in `term`: dragged,
    /// copy mode selects from the cell pressed to the pointer, scrolling
    /// past the pane's edge; released, the selection stays (copied too,
    /// when the desk copies on select). A click alone, in copy mode,
    /// moves its cursor there and ends its selection.
    fn select_drag(
        &mut self,
        term: TermId,
        inner: Rect,
        (from, dragged): ((u16, u16), bool),
        event: MouseEvent,
        at: Position,
    ) -> Vec<Effect> {
        let (col, row) = nearest(inner, at);
        let mut effects = Vec::new();
        let in_copy = self.copying.as_ref().is_some_and(|c| c.term == term);
        match event.kind {
            MouseEventKind::Drag(_) => {
                if !dragged {
                    if !in_copy {
                        effects.extend(self.enter_copy(false));
                    }
                    let Some(copying) = self.copying.as_mut().filter(|c| c.term == term) else {
                        return effects;
                    };
                    let start = copying.under(from.0, from.1);
                    copying.select_from(start);
                    self.pressed = Some(Pressed::Select {
                        term,
                        inner,
                        from,
                        dragged: true,
                    });
                }
                let Some(copying) = self.copying.as_mut().filter(|c| c.term == term) else {
                    return effects;
                };
                // Past the edge, the view moves a row a step.
                if at.y < inner.y {
                    copying.scroll_by(-1);
                } else if at.y >= inner.bottom() {
                    copying.scroll_by(1);
                }
                let to = copying.under(col, row);
                copying.point(to);
                effects.extend(self.copy_rows());
            }
            MouseEventKind::Up(_) if dragged => {
                if self.copy_on_select
                    && let Some(text) = self
                        .copying
                        .as_ref()
                        .filter(|c| c.term == term)
                        .and_then(|c| c.selection().ok())
                {
                    effects.extend(self.copied(text));
                }
            }
            MouseEventKind::Up(_) if in_copy => {
                if let Some(copying) = self.copying.as_mut() {
                    copying.selecting = None;
                    let to = copying.under(col, row);
                    copying.point(to);
                }
            }
            _ => {}
        }
        effects
    }
}
