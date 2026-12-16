//! The attached terminals' VT engines, on a thread of their own (M7a):
//! their output is taken in off the desk's loop, which is told each
//! screen as it changes, at most once a frame, and none before the screen
//! is drawn.
//!
//! Drawn: hc marks no end to the screen and history it sends on
//! attaching, so a screen counts as drawn once output has come and none
//! followed for [`QUIET`], or [`SETTLE_MAX`] after the first under output
//! that never pauses. Until then the desk has no screen for it, so
//! nothing is typed, pasted or resized into it.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use core_ports::{TermPixels, TermProfile, VtEngine as _};
use core_schema::ids::TermId;
use core_schema::term::{Row, RowId, RowsRefused, TermRows, TermSnapshot};

use crate::copying::{Export, Find};
use crate::finding::{self, Hit};
use term_vt::{Config, GhosttyEngine};

use crate::outer::Part;
use crate::shells::Seen;

/// No output for this long after some came: the screen is drawn.
pub const QUIET: Duration = Duration::from_millis(20);
/// The longest a screen waits to count as drawn, from its first output
/// (or from its size, when no output comes at all).
pub const SETTLE_MAX: Duration = Duration::from_millis(150);
/// The most often one terminal's screen is told: 60 times a second.
pub const FRAME: Duration = Duration::from_micros(16_667);
/// The longest the thread takes output in before it looks at what is
/// due: a terminal that never pauses still gets its frames.
const TAKE_IN_MAX: Duration = Duration::from_millis(8);

/// What the engines have to tell the desk.
#[derive(Debug)]
pub enum Shown {
    /// `term`'s screen through attachment `attach`, drawn.
    Screen {
        term: TermId,
        attach: u64,
        screen: Box<TermSnapshot>,
    },
    /// Everything a terminal keeps as text, and whether older lines went
    /// while it was read; or why it could not be read.
    Exported {
        term: TermId,
        attach: u64,
        text: Result<(String, bool), String>,
    },
    /// What a search of a slice of history found, or why it could not
    /// search it.
    Found {
        term: TermId,
        attach: u64,
        ticket: u64,
        found: Result<Option<Hit>, RowsRefused>,
    },
    /// History rows asked for, or why they were not read.
    Rows {
        term: TermId,
        attach: u64,
        read: Result<TermRows, RowsRefused>,
    },
    /// The pixels of an image part asked for, `None` once gone.
    Pixels {
        term: TermId,
        attach: u64,
        part: Part,
        pixels: Option<TermPixels>,
    },
}

enum In {
    Seen(Seen),
    /// The engines to keep, each for its attachment and whether it is
    /// shown; others go.
    Keep(BTreeMap<TermId, (u64, bool)>),
    Pixels {
        term: TermId,
        attach: u64,
        part: Part,
    },
    Rows {
        term: TermId,
        attach: u64,
        generation: u64,
        from: RowId,
        count: u16,
    },
    Find {
        term: TermId,
        attach: u64,
        find: Find,
    },
    Export {
        term: TermId,
        attach: u64,
        export: Export,
    },
}

/// The engines' thread; it ends once every handle is dropped.
#[derive(Clone, Debug)]
pub struct Vt(Sender<In>);

impl Vt {
    /// Starts the thread; what it shows goes to `shown`.
    ///
    /// # Errors
    /// The thread cannot be started.
    /// Each engine keeps `scrollback` bytes of history.
    pub fn start(
        profile: TermProfile,
        scrollback: usize,
        shown: impl Fn(Shown) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let config = Config {
            scrollback,
            ..Config::new(profile)
        };
        std::thread::Builder::new()
            .name("collie-vt".to_owned())
            .spawn(move || run(&rx, config, &shown))?;
        Ok(Self(tx))
    }

    /// Output, or a size, of an attached terminal.
    pub fn seen(&self, seen: Seen) {
        let _ = self.0.send(In::Seen(seen));
    }

    /// Keeps the engines of `which`, each for its attachment, its screen
    /// told only while it is shown; an engine of another attachment, or
    /// of a terminal not named, goes. Told before attaching, so that no
    /// output comes for an engine unknown.
    pub fn keep(&self, which: BTreeMap<TermId, (u64, bool)>) {
        let _ = self.0.send(In::Keep(which));
    }

    /// Asks for `count` history rows of `term`'s engine from `from`,
    /// numbered in `generation`.
    pub fn rows(&self, term: TermId, attach: u64, generation: u64, from: RowId, count: u16) {
        let _ = self.0.send(In::Rows {
            term,
            attach,
            generation,
            from,
            count,
        });
    }

    /// Reads everything `term` keeps as text.
    pub fn export(&self, term: TermId, attach: u64, export: Export) {
        let _ = self.0.send(In::Export {
            term,
            attach,
            export,
        });
    }

    /// Searches a slice of `term`'s history.
    pub fn find(&self, term: TermId, attach: u64, find: Find) {
        let _ = self.0.send(In::Find { term, attach, find });
    }

    /// Asks for the pixels of `part` of `term`'s screen.
    pub fn pixels(&self, term: TermId, attach: u64, part: Part) {
        let _ = self.0.send(In::Pixels { term, attach, part });
    }
}

/// One terminal's engine and how far its screen is.
struct Slot {
    attach: u64,
    /// Once the terminal said its size.
    engine: Option<GhosttyEngine>,
    /// When it said its size.
    sized: Option<Instant>,
    /// When its first and its latest output came.
    first: Option<Instant>,
    latest: Option<Instant>,
    drawn: bool,
    /// Its pane is shown: else its output is taken in and its screen
    /// never told, until it is.
    shown: bool,
    /// Changed since its screen was last told.
    dirty: bool,
    told: Option<Instant>,
}

impl Slot {
    const fn new(attach: u64, shown: bool) -> Self {
        Self {
            attach,
            engine: None,
            sized: None,
            first: None,
            latest: None,
            drawn: false,
            shown,
            dirty: false,
            told: None,
        }
    }

    /// When the slot has something to do next, if anything.
    fn due(&self) -> Option<Instant> {
        self.engine.as_ref()?;
        if !self.shown {
            return None;
        }
        if !self.drawn {
            return match (self.first, self.latest) {
                (Some(first), Some(latest)) => Some((latest + QUIET).min(first + SETTLE_MAX)),
                _ => self.sized.map(|sized| sized + SETTLE_MAX),
            };
        }
        self.dirty
            .then(|| self.told.map_or_else(Instant::now, |told| told + FRAME))
    }

    /// Whether the screen counts as drawn at `now`.
    fn settled(&self, now: Instant) -> bool {
        match (self.first, self.latest) {
            (Some(first), Some(latest)) => now >= latest + QUIET || now >= first + SETTLE_MAX,
            _ => self.sized.is_some_and(|sized| now >= sized + SETTLE_MAX),
        }
    }
}

struct Engines<'a> {
    config: Config,
    slots: BTreeMap<TermId, Slot>,
    shown: &'a dyn Fn(Shown),
}

fn run(rx: &Receiver<In>, config: Config, shown: &dyn Fn(Shown)) {
    let mut engines = Engines {
        config,
        slots: BTreeMap::new(),
        shown,
    };
    loop {
        let due = engines.slots.values().filter_map(Slot::due).min();
        let first = match due {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(due) => rx.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        match first {
            Ok(msg) => engines.take(msg),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let started = Instant::now();
        while started.elapsed() < TAKE_IN_MAX {
            match rx.try_recv() {
                Ok(msg) => engines.take(msg),
                Err(_) => break,
            }
        }
        engines.tell(Instant::now());
    }
}

impl Engines<'_> {
    fn take(&mut self, msg: In) {
        match msg {
            In::Keep(which) => {
                self.slots
                    .retain(|term, slot| which.get(term).map(|w| w.0) == Some(slot.attach));
                for (term, (attach, shown)) in which {
                    let slot = self
                        .slots
                        .entry(term)
                        .or_insert_with(|| Slot::new(attach, shown));
                    // Shown again: its screen as it is now, at once.
                    if shown && !slot.shown {
                        slot.dirty = true;
                        slot.told = None;
                    }
                    slot.shown = shown;
                }
            }
            In::Seen(seen) => self.seen(seen),
            In::Rows {
                term,
                attach,
                generation,
                from,
                count,
            } => {
                let read = match self
                    .slots
                    .get_mut(&term)
                    .filter(|s| s.attach == attach)
                    .and_then(|s| s.engine.as_mut())
                {
                    Some(engine) => engine.rows(generation, from, count),
                    None => Err(RowsRefused::Unavailable(
                        "its screen is no longer kept".to_owned(),
                    )),
                };
                (self.shown)(Shown::Rows { term, attach, read });
            }
            In::Export {
                term,
                attach,
                export,
            } => {
                let text = match self
                    .slots
                    .get_mut(&term)
                    .filter(|s| s.attach == attach)
                    .and_then(|s| s.engine.as_mut())
                {
                    Some(engine) => read_all(engine, export),
                    None => Err("its screen is no longer kept".to_owned()),
                };
                (self.shown)(Shown::Exported { term, attach, text });
            }
            In::Find { term, attach, find } => {
                let found = match self
                    .slots
                    .get_mut(&term)
                    .filter(|s| s.attach == attach)
                    .and_then(|s| s.engine.as_mut())
                {
                    Some(engine) => search(engine, &find),
                    None => Err(RowsRefused::Unavailable(
                        "its screen is no longer kept".to_owned(),
                    )),
                };
                (self.shown)(Shown::Found {
                    term,
                    attach,
                    ticket: find.ticket,
                    found,
                });
            }
            In::Pixels { term, attach, part } => {
                if let Some(engine) = self
                    .slots
                    .get_mut(&term)
                    .filter(|s| s.attach == attach)
                    .and_then(|s| s.engine.as_mut())
                {
                    let pixels = engine.image(part.0);
                    (self.shown)(Shown::Pixels {
                        term,
                        attach,
                        part,
                        pixels,
                    });
                }
            }
        }
    }

    fn seen(&mut self, seen: Seen) {
        let (term, attach) = seen.of();
        let Some(slot) = self.slots.get_mut(&term).filter(|s| s.attach == attach) else {
            return;
        };
        let now = Instant::now();
        match seen {
            Seen::Resized { cols, rows, .. } => {
                if let Some(engine) = slot.engine.as_mut() {
                    engine.resize(cols, rows);
                } else {
                    let config = Config {
                        // Rows of an earlier attachment are never taken
                        // for this one's.
                        generation: attach << 32,
                        ..self.config
                    };
                    slot.engine = Some(GhosttyEngine::new(term, cols, rows, config));
                    slot.sized = Some(now);
                }
            }
            Seen::Output { output, .. } | Seen::Repaint { output, .. } if slot.engine.is_none() => {
                // Output before a size is not hc's way; it has nothing
                // to be drawn at.
                drop(output);
                return;
            }
            Seen::Output { output, .. } => {
                slot.engine.as_mut().expect("sized").feed(&output.bytes);
                slot.first.get_or_insert(now);
                slot.latest = Some(now);
            }
            Seen::Repaint { output, .. } => {
                slot.engine.as_mut().expect("sized").repaint(&output.bytes);
                slot.first.get_or_insert(now);
                slot.latest = Some(now);
            }
        }
        slot.dirty = true;
    }

    /// Tells every screen drawn and changed whose frame is due.
    fn tell(&mut self, now: Instant) {
        for (term, slot) in &mut self.slots {
            if slot.engine.is_none() {
                continue;
            }
            if !slot.drawn && slot.settled(now) {
                slot.drawn = true;
                slot.dirty = true;
            }
            if !slot.shown
                || !slot.drawn
                || !slot.dirty
                || slot.told.is_some_and(|told| now < told + FRAME)
            {
                continue;
            }
            let engine = slot.engine.as_mut().expect("sized");
            (self.shown)(Shown::Screen {
                term: *term,
                attach: slot.attach,
                screen: Box::new(engine.snapshot()),
            });
            slot.dirty = false;
            slot.told = Some(now);
        }
    }
}

/// Searches the slice `find` asks for in `engine`'s history: its rows
/// read a page at a time, in the generation copy mode froze.
fn search(engine: &mut GhosttyEngine, find: &Find) -> Result<Option<Hit>, RowsRefused> {
    let mut rows: Vec<Row> = Vec::new();
    let mut from = find.read.start;
    while from < find.read.end {
        let want = u16::try_from(find.read.end - from).unwrap_or(u16::MAX);
        let page = engine.rows(find.generation, RowId(from), want)?;
        if page.rows.is_empty() {
            break;
        }
        from += page.rows.len() as u64;
        rows.extend(page.rows);
    }
    let first = find.read.start;
    Ok(finding::find(
        |id| {
            id.checked_sub(first)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| rows.get(i))
        },
        find.rows.clone(),
        &find.query,
        find.backward,
        find.bound,
    ))
}

/// Everything `export` asks for as text: the history read a page at a
/// time (rows dropped meanwhile skipped, and said), then the screen.
fn read_all(engine: &mut GhosttyEngine, export: Export) -> Result<(String, bool), String> {
    let mut rows: Vec<Row> = Vec::new();
    let mut from = export.history.start;
    let mut dropped = false;
    while from < export.history.end {
        let want = u16::try_from(export.history.end - from).unwrap_or(u16::MAX);
        match engine.rows(export.generation, RowId(from), want) {
            Ok(page) if page.rows.is_empty() => break,
            Ok(page) => {
                from += page.rows.len() as u64;
                rows.extend(page.rows);
            }
            Err(RowsRefused::Outside(history))
                if history.generation == export.generation && history.first.0 > from =>
            {
                from = history.first.0;
                dropped = true;
            }
            Err(RowsRefused::Outside(_) | RowsRefused::Stale(_)) => {
                return Err("the terminal was resized or reset meanwhile".to_owned());
            }
            Err(RowsRefused::Unavailable(why)) => return Err(why),
        }
    }
    rows.extend(export.screen);
    let rows: Vec<&Row> = rows.iter().collect();
    Ok((crate::copying::all_text(&rows), dropped))
}
