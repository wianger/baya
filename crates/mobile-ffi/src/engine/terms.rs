//! Terminals over Ch2 (design §5): a host's list while the phone follows
//! it, and the screen of each attached terminal, folded from the host's
//! frames by core-reducer. A frame the screen cannot take is answered by
//! attaching again, which starts from a snapshot.
//!
//! - A terminal is attached for one view at a time, the latest opened;
//!   commands of a view that was replaced do nothing.
//! - Each attaching is a watch with a number of its own: only frames and
//!   ends of the latest count, so nothing on its way for one that was
//!   replaced (attached again, or from before the link came back) moves
//!   the screen or ends the view.
//! - Input and sizes go only to a watch that has its first snapshot: until
//!   then the screen may be old, and keys would be encoded for modes the
//!   program no longer has. What is not sent is said so, never sent later.
//! - A terminal that ends shows its last frame before the end.

use std::collections::BTreeMap;
use std::sync::Arc;

use core_reducer::backlog::{Ask, Backlog};
use core_reducer::{TermOutcome, Terminal};
use core_schema::ids::{DeviceId, TermId};
use core_schema::term::{MAX_INPUT, RowId, RowsRefused, TermDown, TermFrame, TermRows, TermUp};

use super::{Dialer, State, Update, log};

/// A terminal to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunTerm {
    pub cwd: String,
    pub argv: Vec<String>,
    pub cols: u16,
    pub rows: u16,
}

pub(crate) enum TermMsg {
    List {
        host: DeviceId,
    },
    /// One that followed the list no longer does.
    Unlist {
        host: DeviceId,
    },
    Run {
        host: DeviceId,
        ticket: u64,
        spec: RunTerm,
    },
    /// View `view` shows the terminal, in place of any other.
    Attach {
        host: DeviceId,
        term: TermId,
        view: u64,
    },
    Detach {
        host: DeviceId,
        term: TermId,
        view: u64,
    },
    Input {
        host: DeviceId,
        term: TermId,
        view: u64,
        bytes: Vec<u8>,
    },
    Resize {
        host: DeviceId,
        term: TermId,
        view: u64,
        cols: u16,
        rows: u16,
    },
    Kill {
        host: DeviceId,
        ticket: u64,
        term: TermId,
    },
    /// The view shows rows `from..to` of history.
    Look {
        host: DeviceId,
        term: TermId,
        from: RowId,
        to: RowId,
    },
}

struct Watched {
    /// The view it is attached for.
    view: u64,
    /// The watch frames count for: the latest asked.
    watch: u64,
    /// The watch has had its snapshot: input goes to the terminal.
    live: bool,
    screen: Terminal,
    dirty: bool,
    /// The history near the view.
    backlog: Backlog,
    backlog_dirty: bool,
}

#[derive(Default)]
pub(crate) struct Terms {
    /// Hosts whose list the phone follows, and how many follow each.
    listing: BTreeMap<DeviceId, u32>,
    attached: BTreeMap<(DeviceId, TermId), Watched>,
    /// The last watch number given.
    watches: u64,
    next: u32,
    runs: BTreeMap<(DeviceId, u32), u64>,
    kills: BTreeMap<(DeviceId, u32), u64>,
}

impl<D: Dialer> State<D> {
    fn send_term(&self, host: DeviceId, up: TermUp) -> bool {
        self.link(host).is_some_and(|l| l.term.send(up).is_ok())
    }

    pub(super) fn term(&mut self, msg: TermMsg) {
        match msg {
            TermMsg::List { host } => self.follow(host, true),
            TermMsg::Unlist { host } => self.follow(host, false),
            TermMsg::Run { host, ticket, spec } => {
                self.terms.next = self.terms.next.wrapping_add(1);
                let id = self.terms.next;
                let run = TermUp::Run {
                    id,
                    cwd: spec.cwd,
                    argv: spec.argv,
                    cols: spec.cols,
                    rows: spec.rows,
                };
                if self.send_term(host, run) {
                    self.terms.runs.insert((host, id), ticket);
                } else {
                    self.tell(Update::Ran {
                        ticket,
                        result: Err(format!("{host} is not linked")),
                    });
                }
            }
            TermMsg::Attach { host, term, view } => {
                self.terms.attached.insert(
                    (host, term),
                    Watched {
                        view,
                        watch: 0,
                        live: false,
                        screen: Terminal::default(),
                        dirty: false,
                        backlog: Backlog::default(),
                        backlog_dirty: false,
                    },
                );
                self.watch_term(host, term);
            }
            TermMsg::Detach { host, term, view } => {
                let key = (host, term);
                let Some(watch) = self.watched(key, view).map(|w| w.watch) else {
                    return;
                };
                self.terms.attached.remove(&key);
                self.send_term(host, TermUp::Detach { term, watch });
                self.unwant_images(host, term);
            }
            TermMsg::Input {
                host,
                term,
                view,
                bytes,
            } => self.type_into((host, term), view, &bytes),
            TermMsg::Resize {
                host,
                term,
                view,
                cols,
                rows,
            } => {
                if let Some(watch) = self.typing_watch((host, term), view) {
                    let up = TermUp::Resize {
                        term,
                        watch,
                        cols,
                        rows,
                    };
                    self.send_term(host, up);
                }
            }
            TermMsg::Kill { host, ticket, term } => {
                self.terms.next = self.terms.next.wrapping_add(1);
                let id = self.terms.next;
                if self.send_term(host, TermUp::Kill { id, term }) {
                    self.terms.kills.insert((host, id), ticket);
                } else {
                    self.tell(Update::Killed {
                        ticket,
                        result: Err(format!("{host} is not linked")),
                    });
                }
            }
            TermMsg::Look {
                host,
                term,
                from,
                to,
            } => {
                let Some(watched) = self.terms.attached.get_mut(&(host, term)) else {
                    return;
                };
                let asks = watched.backlog.look(from, to);
                self.ask_all_rows(host, term, asks);
            }
        }
    }

    /// Sends what view `view` typed, if it goes to the terminal now; else
    /// says it was not sent. A paste over a frame's limit goes in several;
    /// the rest of one cut short is not sent, and said so.
    fn type_into(&mut self, (host, term): (DeviceId, TermId), view: u64, bytes: &[u8]) {
        let Some(watch) = self.typing_watch((host, term), view) else {
            return self.tell(Update::Unsent { host, term });
        };
        for chunk in bytes.chunks(MAX_INPUT) {
            let bytes = chunk.to_vec();
            if !self.send_term(host, TermUp::Input { term, watch, bytes }) {
                return self.tell(Update::Unsent { host, term });
            }
        }
    }

    /// The watched terminal `key`, if `view` is the one it is attached
    /// for.
    fn watched(&self, key: (DeviceId, TermId), view: u64) -> Option<&Watched> {
        self.terms.attached.get(&key).filter(|w| w.view == view)
    }

    /// The watch input of `view` goes with, if it has its snapshot.
    fn typing_watch(&self, key: (DeviceId, TermId), view: u64) -> Option<u64> {
        self.watched(key, view).filter(|w| w.live).map(|w| w.watch)
    }

    /// Attaches `term` afresh as a new watch, from a snapshot; until it
    /// comes, nothing is typed into it.
    fn watch_term(&mut self, host: DeviceId, term: TermId) {
        self.terms.watches += 1;
        let watch = self.terms.watches;
        let Some(watched) = self.terms.attached.get_mut(&(host, term)) else {
            return;
        };
        watched.watch = watch;
        let was = std::mem::replace(&mut watched.live, false);
        if was {
            self.tell(Update::TermLive {
                host,
                term,
                live: false,
            });
        }
        self.send_term(host, TermUp::Attach { term, watch });
    }

    fn ask_all_rows(&mut self, host: DeviceId, term: TermId, asks: Vec<Ask>) {
        for ask in asks {
            if !self.ask_rows(host, term, ask) {
                let why = format!("{host} is not linked");
                self.rows_answered(host, term, ask, Err(RowsRefused::Unavailable(why)));
            }
        }
    }

    /// The answer to rows asked of `term`. The rest of a page cut short is
    /// asked for while it is in view.
    pub(super) fn rows_answered(
        &mut self,
        host: DeviceId,
        term: TermId,
        ask: Ask,
        answer: Result<TermRows, RowsRefused>,
    ) {
        let Some(watched) = self.terms.attached.get_mut(&(host, term)) else {
            return;
        };
        let before = watched.backlog.history();
        let more = watched.backlog.took(ask, answer);
        let moved = more || watched.backlog.history() != before;
        let asks = if more {
            watched.backlog.again()
        } else {
            Vec::new()
        };
        if moved {
            watched.backlog_dirty = true;
            self.schedule_flush();
        }
        self.ask_all_rows(host, term, asks);
    }

    pub(super) fn term_down(&mut self, host: DeviceId, down: TermDown) {
        match down {
            TermDown::Terms(terms) => self.tell(Update::Terms {
                host,
                terms: Ok(terms),
            }),
            TermDown::Unavailable { why } => self.tell(Update::Terms {
                host,
                terms: Err(why),
            }),
            TermDown::Ran { id, result } => {
                if let Some(ticket) = self.terms.runs.remove(&(host, id)) {
                    self.tell(Update::Ran { ticket, result });
                }
            }
            TermDown::Killed { id, result } => {
                if let Some(ticket) = self.terms.kills.remove(&(host, id)) {
                    self.tell(Update::Killed { ticket, result });
                }
            }
            TermDown::Frame { watch, frame } => self.frame(host, watch, frame),
            TermDown::Unsent { term, watch } => {
                if self
                    .terms
                    .attached
                    .get(&(host, term))
                    .is_some_and(|w| w.watch == watch)
                {
                    self.tell(Update::Unsent { host, term });
                }
            }
            TermDown::Detached { term, watch, why } => {
                if self
                    .terms
                    .attached
                    .get(&(host, term))
                    .is_none_or(|w| w.watch != watch)
                {
                    return;
                }
                // Its last frame is drawn before it is said to have ended.
                self.flush_screen(host, term);
                self.terms.attached.remove(&(host, term));
                self.tell(Update::Detached { host, term, why });
            }
        }
    }

    fn frame(&mut self, host: DeviceId, watch: u64, frame: TermFrame) {
        let term = match &frame {
            TermFrame::Snapshot(s) => s.term_id,
            TermFrame::Diff(d) => d.term_id,
            TermFrame::Lines(l) => l.term_id,
        };
        let Some(watched) = self
            .terms
            .attached
            .get_mut(&(host, term))
            .filter(|w| w.watch == watch)
        else {
            return;
        };
        let snapshot = matches!(frame, TermFrame::Snapshot(_));
        let (screen, outcome) = std::mem::take(&mut watched.screen).apply(frame);
        watched.screen = screen;
        match outcome {
            TermOutcome::Applied => {
                watched.dirty = true;
                if let Some(screen) = watched.screen.screen()
                    && watched.backlog.history() != Some(screen.history)
                {
                    watched.backlog.follow(screen.history, screen.cols);
                    watched.backlog_dirty = true;
                }
                if snapshot && !watched.live {
                    watched.live = true;
                    self.tell(Update::TermLive {
                        host,
                        term,
                        live: true,
                    });
                }
                self.schedule_flush();
            }
            TermOutcome::Held => {}
            TermOutcome::NeedSnapshot => self.watch_term(host, term),
            TermOutcome::Rejected(why) => {
                log(&format!(
                    "{host} sent terminal {} a bad frame: {why}",
                    term.0
                ));
                self.watch_term(host, term);
            }
        }
    }

    pub(super) fn flush_screens(&mut self) {
        let keys: Vec<(DeviceId, TermId)> = self.terms.attached.keys().copied().collect();
        for (host, term) in keys {
            self.flush_screen(host, term);
        }
    }

    /// Tells what changed of `term` since last told.
    fn flush_screen(&mut self, host: DeviceId, term: TermId) {
        let Some(watched) = self.terms.attached.get_mut(&(host, term)) else {
            return;
        };
        let mut told = Vec::new();
        // History first: the screen that moves it is drawn with it.
        if std::mem::take(&mut watched.backlog_dirty) {
            told.push(Update::Backlog {
                host,
                term,
                backlog: Arc::new(watched.backlog.clone()),
            });
        }
        if std::mem::take(&mut watched.dirty)
            && let Some(screen) = watched.screen.screen()
        {
            told.push(Update::Screen {
                host,
                term,
                screen: Arc::new(screen.clone()),
            });
        }
        for update in told {
            self.tell(update);
        }
    }

    /// One more follows `host`'s list, or one fewer: the host is asked for
    /// it by the first, and told it is no longer wanted by the last.
    fn follow(&mut self, host: DeviceId, more: bool) {
        let following = self.terms.listing.entry(host).or_default();
        match (more, *following) {
            (true, n) => {
                *following = n + 1;
                if n == 0 {
                    self.send_term(host, TermUp::List);
                }
            }
            // More unfollowed than followed: nothing to undo.
            (false, 0) => {
                self.terms.listing.remove(&host);
            }
            (false, 1) => {
                self.terms.listing.remove(&host);
                self.send_term(host, TermUp::Unlist);
            }
            (false, n) => *following = n - 1,
        }
    }

    /// The link to `host` is back: its list is followed again, and every
    /// terminal attached again, from a snapshot.
    pub(super) fn terms_relinked(&mut self, host: DeviceId) {
        self.pump_images();
        if self.terms.listing.contains_key(&host) {
            self.send_term(host, TermUp::List);
        }
        let attached: Vec<TermId> = self
            .terms
            .attached
            .keys()
            .filter(|(h, _)| *h == host)
            .map(|(_, t)| *t)
            .collect();
        for term in attached {
            self.watch_term(host, term);
        }
    }

    pub(super) fn terms_unlinked(&mut self, host: DeviceId) {
        // Rows asked over the link that went are never answered; what is
        // typed waits for the screen as it is when the link is back.
        let mut stale = Vec::new();
        for ((h, term), watched) in &mut self.terms.attached {
            if *h == host {
                watched.backlog.unasked();
                if std::mem::replace(&mut watched.live, false) {
                    stale.push(*term);
                }
            }
        }
        for term in stale {
            self.tell(Update::TermLive {
                host,
                term,
                live: false,
            });
        }
        let runs: Vec<(DeviceId, u32)> = self
            .terms
            .runs
            .keys()
            .filter(|(h, _)| *h == host)
            .copied()
            .collect();
        for key in runs {
            if let Some(ticket) = self.terms.runs.remove(&key) {
                self.tell(Update::Ran {
                    ticket,
                    result: Err("the link to the host ended".to_owned()),
                });
            }
        }
        let kills: Vec<(DeviceId, u32)> = self
            .terms
            .kills
            .keys()
            .filter(|(h, _)| *h == host)
            .copied()
            .collect();
        for key in kills {
            if let Some(ticket) = self.terms.kills.remove(&key) {
                self.tell(Update::Killed {
                    ticket,
                    result: Err("the link to the host ended".to_owned()),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests;
