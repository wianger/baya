//! A session's companion shells on the desk (round M, M6): the one collied
//! opens in a new session's folder shows beside its conversation, if
//! nothing was touched meanwhile; prefix t on a session's pane shows its
//! shell, offers a choice among several, or asks collied for one.
//!
//! collied decides what a shell is and finds it again; the desk only
//! arranges what it is told, and sizes the shell for the pane it will
//! show in.

use std::collections::BTreeMap;

use core_ports::{TermState, labels};
use core_schema::control::{Reply, ShellOutcome};
use core_schema::ids::{SessionId, TermId, UnixMillis};
use core_schema::term::{TermRole, TermSize};

use crate::layout::PaneId;
use crate::model::Desk;
use crate::panes::Leaf;

/// The conversation's share when its shell shows beside it, in
/// thousandths.
pub const SHARE: u16 = 600;

/// How long a new session's shell is waited for to show beside it: an
/// agent takes seconds to start, and the shell comes once it has.
pub const WAIT_MS: u64 = 15_000;

/// A shell to come for a new session, shown beside its conversation if
/// the user has not moved by hand since its conversation showed (the
/// desk taking the keys for it itself is no move; going away and back
/// is).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Splitting {
    pane: PaneId,
    /// The moves by hand made when it was asked for, the event that asked
    /// for it included: none yet while that event is handled.
    moves: Option<u64>,
    until: UnixMillis,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Companions {
    splitting: BTreeMap<SessionId, Splitting>,
}

impl Companions {
    /// An event by hand ended, `moves` made so far: what it asked for
    /// waits from here.
    pub(crate) fn moved(&mut self, moves: u64) {
        for s in self.splitting.values_mut() {
            s.moves.get_or_insert(moves);
        }
    }
}

impl Desk {
    /// `session`'s live companion shells, by number, each with its tag.
    #[must_use]
    pub fn companions_of(&self, session: SessionId) -> Vec<(TermId, String)> {
        let root = self.root.to_string_lossy();
        self.terms
            .iter()
            .filter(|t| t.state == TermState::Live)
            .filter_map(|t| match labels::scope(&root, &t.labels) {
                labels::Scope::Ours(Some(a))
                    if a.session == session && a.role == TermRole::Companion =>
                {
                    Some((t.id, a.shell?))
                }
                _ => None,
            })
            .collect()
    }

    /// The size a shell shown beside `pane` would have: its pane's inside,
    /// as the panes were last drawn.
    #[must_use]
    pub fn beside_size(&self, pane: PaneId) -> Option<TermSize> {
        let area = self.panes_area?;
        let mut panes = self.panes.clone();
        let new = panes.beside(pane, Leaf::Empty, SHARE)?;
        let arranged = crate::view::arrange(&panes, area);
        let (_, rect) = arranged.rects.into_iter().find(|(p, _)| *p == new)?;
        // Inside its border.
        let size = TermSize {
            cols: rect.width.saturating_sub(2),
            rows: rect.height.saturating_sub(2),
        };
        (size.usable() == size).then_some(size)
    }

    /// A new session shows in the focused pane, shown already: its shell,
    /// sized for beside it, is waited for there. The size to ask for, if
    /// one is known.
    pub(crate) fn expect_companion(&mut self, session: SessionId) -> Option<TermSize> {
        let pane = self.panes.focused();
        // Zoomed: it waits in the sidebar, the layout as it is.
        if self.panes.tab().zoomed {
            return None;
        }
        let size = self.beside_size(pane);
        let now = self.now;
        self.companions.splitting.retain(|_, s| s.until > now);
        self.companions.splitting.insert(
            session,
            Splitting {
                pane,
                moves: None,
                until: UnixMillis(now.0 + WAIT_MS),
            },
        );
        size
    }

    /// What collied said of the shell it opened for a session this desk
    /// created.
    pub(crate) fn companion_heard(&mut self, session: SessionId, outcome: ShellOutcome) {
        let splitting = self.companions.splitting.remove(&session);
        let name = self.lifecycle_name(session);
        match outcome {
            ShellOutcome::Opened { term, .. } => {
                // Untouched since: beside its conversation, the keys where
                // they are. Else it waits under its session.
                if let Some(s) = splitting.filter(|s| {
                    self.now <= s.until
                        && s.moves.is_none_or(|m| m == self.moves)
                        && self.panes.leaves.get(&s.pane) == Some(&Leaf::Conversation(session))
                }) {
                    self.panes.beside(s.pane, Leaf::Terminal(term), SHARE);
                }
            }
            ShellOutcome::Choose(_) => {}
            ShellOutcome::Unknown => {
                self.note = Some(format!(
                    "{name}'s shell may still be starting: it shows under it once it does."
                ));
            }
            ShellOutcome::Failed(why) => self.trouble(format!("no shell for {name}: {why}")),
        }
    }

    /// Prefix t on a session's pane: its shell shows, a choice among
    /// several opens, or collied is asked for one.
    pub(crate) fn session_shell(&mut self, session: SessionId) -> Vec<crate::model::Effect> {
        let live: Vec<TermId> = self
            .companions_of(session)
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        match live[..] {
            [term] => {
                self.reveal(term);
                Vec::new()
            }
            [] => {
                let size = self.beside_size(self.panes.focused());
                self.note = Some(format!(
                    "Opening a shell for {}…",
                    self.lifecycle_name(session)
                ));
                self.open_shell(session, size)
            }
            _ => {
                self.choose_shell(session, live);
                Vec::new()
            }
        }
    }

    /// Shows `term` and gives it the keys: where it shows already, else
    /// beside the focused pane.
    pub(crate) fn reveal(&mut self, term: TermId) {
        let leaf = Leaf::Terminal(term);
        if self.panes.find(leaf).is_none() {
            let at = self.panes.focused();
            if self.panes.beside(at, leaf, SHARE).is_none() {
                self.panes.show(leaf);
            }
        }
        self.panes.show(leaf);
        self.chosen = true;
        self.keys_to_pane();
    }

    /// collied's answer to asking for `session`'s shell.
    pub(crate) fn shell_answered(&mut self, session: SessionId, reply: Reply) {
        let name = self.lifecycle_name(session);
        self.note = None;
        match reply {
            Reply::Shell(ShellOutcome::Opened { term, .. }) => self.reveal(term),
            Reply::Shell(ShellOutcome::Choose(terms)) => self.choose_shell(session, terms),
            Reply::Shell(ShellOutcome::Unknown) => {
                let t = self.prefix_label();
                self.note = Some(format!(
                    "{name}'s shell may still be starting: {t} t finds it once it has."
                ));
            }
            Reply::Shell(ShellOutcome::Failed(why)) => {
                self.trouble(format!("no shell for {name}: {why}"));
            }
            Reply::Refused(r) => self.trouble(format!("no shell for {name}: {}", r.detail)),
            other => self.trouble(format!("asking for a shell: collied answered {other:?}")),
        }
    }
}
