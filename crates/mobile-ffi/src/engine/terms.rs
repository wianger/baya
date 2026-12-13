//! Terminals over Ch2 (design §5): a host's list while the phone follows
//! it, and the screen of each attached terminal, folded from the host's
//! frames by core-reducer. A frame the screen cannot take is answered by
//! attaching again, which starts from a snapshot.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use core_reducer::backlog::Backlog;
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
    Run {
        host: DeviceId,
        ticket: u64,
        spec: RunTerm,
    },
    Attach {
        host: DeviceId,
        term: TermId,
    },
    Detach {
        host: DeviceId,
        term: TermId,
    },
    Input {
        host: DeviceId,
        term: TermId,
        bytes: Vec<u8>,
    },
    Resize {
        host: DeviceId,
        term: TermId,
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
    screen: Terminal,
    dirty: bool,
    /// The history near the view.
    backlog: Backlog,
    backlog_dirty: bool,
}

#[derive(Default)]
pub(crate) struct Terms {
    /// Hosts whose list the phone follows.
    listing: BTreeSet<DeviceId>,
    attached: BTreeMap<(DeviceId, TermId), Watched>,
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
            TermMsg::List { host } => {
                if self.terms.listing.insert(host) {
                    self.send_term(host, TermUp::List);
                }
            }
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
            TermMsg::Attach { host, term } => {
                self.terms.attached.insert(
                    (host, term),
                    Watched {
                        screen: Terminal::default(),
                        dirty: false,
                        backlog: Backlog::default(),
                        backlog_dirty: false,
                    },
                );
                self.send_term(host, TermUp::Attach { term });
            }
            TermMsg::Detach { host, term } => {
                if self.terms.attached.remove(&(host, term)).is_some() {
                    self.send_term(host, TermUp::Detach { term });
                }
                self.unwant_images(host, term);
            }
            TermMsg::Input { host, term, bytes } => {
                if self.terms.attached.contains_key(&(host, term)) {
                    // A paste over a frame's limit goes in several.
                    for chunk in bytes.chunks(MAX_INPUT) {
                        let bytes = chunk.to_vec();
                        if !self.send_term(host, TermUp::Input { term, bytes }) {
                            break;
                        }
                    }
                }
            }
            TermMsg::Resize {
                host,
                term,
                cols,
                rows,
            } => {
                if self.terms.attached.contains_key(&(host, term)) {
                    self.send_term(host, TermUp::Resize { term, cols, rows });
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
                for ask in watched.backlog.look(from, to) {
                    if !self.ask_rows(host, term, ask) {
                        self.rows_answered(
                            host,
                            term,
                            ask.from,
                            Err(RowsRefused::Unavailable(format!("{host} is not linked"))),
                        );
                    }
                }
            }
        }
    }

    /// The answer to rows asked of `term` from `from`.
    pub(super) fn rows_answered(
        &mut self,
        host: DeviceId,
        term: TermId,
        from: RowId,
        answer: Result<TermRows, RowsRefused>,
    ) {
        let Some(watched) = self.terms.attached.get_mut(&(host, term)) else {
            return;
        };
        let before = watched.backlog.history();
        let more = watched.backlog.took(from, answer);
        if more || watched.backlog.history() != before {
            watched.backlog_dirty = true;
            self.schedule_flush();
        }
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
            TermDown::Frame(frame) => self.frame(host, frame),
            TermDown::Detached { term, why } => {
                if self.terms.attached.remove(&(host, term)).is_some() {
                    self.tell(Update::Detached { host, term, why });
                }
            }
        }
    }

    fn frame(&mut self, host: DeviceId, frame: TermFrame) {
        let term = match &frame {
            TermFrame::Snapshot(s) => s.term_id,
            TermFrame::Diff(d) => d.term_id,
        };
        let Some(watched) = self.terms.attached.get_mut(&(host, term)) else {
            return;
        };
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
                self.schedule_flush();
            }
            TermOutcome::NeedSnapshot => {
                self.send_term(host, TermUp::Attach { term });
            }
            TermOutcome::Rejected(why) => {
                log(&format!(
                    "{host} sent terminal {} a bad frame: {why}",
                    term.0
                ));
                self.send_term(host, TermUp::Attach { term });
            }
        }
    }

    pub(super) fn flush_screens(&mut self) {
        let mut told = Vec::new();
        for ((host, term), watched) in &mut self.terms.attached {
            // History first: the screen that moves it is drawn with it.
            if std::mem::take(&mut watched.backlog_dirty) {
                told.push(Update::Backlog {
                    host: *host,
                    term: *term,
                    backlog: Arc::new(watched.backlog.clone()),
                });
            }
            if std::mem::take(&mut watched.dirty)
                && let Some(screen) = watched.screen.screen()
            {
                told.push(Update::Screen {
                    host: *host,
                    term: *term,
                    screen: Arc::new(screen.clone()),
                });
            }
        }
        for update in told {
            self.tell(update);
        }
    }

    /// The link to `host` is back: its list is followed again, and every
    /// terminal attached again, from a snapshot.
    pub(super) fn terms_relinked(&mut self, host: DeviceId) {
        self.pump_images();
        if self.terms.listing.contains(&host) {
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
            self.send_term(host, TermUp::Attach { term });
        }
    }

    pub(super) fn terms_unlinked(&mut self, host: DeviceId) {
        // Rows asked over the link that went are never answered.
        for ((h, _), watched) in &mut self.terms.attached {
            if *h == host {
                watched.backlog.unasked();
            }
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
