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
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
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
    /// `term`, attached through `attach` and sized, has printed nothing:
    /// its screen is not drawn until it does, or is used anyway.
    Silent { term: TermId, attach: u64 },
    /// `term`'s screen through attachment `attach`, drawn.
    Screen {
        term: TermId,
        attach: u64,
        screen: Box<TermSnapshot>,
    },
    /// Where a terminal's text was saved, and whether older lines went
    /// while it was read; or why it could not be.
    Exported {
        job: u64,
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
    /// A screen that printed nothing is drawn as it is.
    Anyway {
        term: TermId,
        attach: u64,
    },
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
        job: u64,
        term: TermId,
        attach: u64,
        export: Export,
        dir: PathBuf,
    },
    /// The writer has room again for what waits.
    Room,
    /// The writer ended an export: published, or failed.
    Written {
        job: u64,
        term: TermId,
        attach: u64,
        text: Result<(String, bool), String>,
    },
    /// Closing, or every handle gone: exports under way go on until
    /// done or this time, then what was cut short is said.
    Stop(Instant),
}

/// A terminal's text being saved: read here a slice at a time, written
/// by the writer, into a file of its own that takes a name nothing has
/// once whole.
struct Exporting {
    /// The desk's name for it.
    job: u64,
    term: TermId,
    attach: u64,
    export: Export,
    /// The next history row to read.
    from: u64,
    /// The line being made, across rows wrapped into one another.
    line: String,
    /// Older rows went while it was read.
    dropped: bool,
    /// What the writer has not taken yet: it goes before anything more
    /// is read.
    pending: Option<Write>,
    /// The writer had no room for `pending`: it waits for [`In::Room`],
    /// not due meanwhile.
    parked: bool,
    /// Its last word (finished or abandoned) is `pending` or handed over.
    ended: bool,
}

/// What the writer is asked, an export at a time.
enum Write {
    /// Its file is made in `dir`, by the writer: a slow or failing disk
    /// never holds the engines up.
    Begin {
        job: u64,
        term: TermId,
        attach: u64,
        dir: PathBuf,
    },
    Chunk {
        job: u64,
        text: String,
    },
    /// The rest, then the file takes its name; its outcome comes back as
    /// [`In::Written`].
    Finish {
        job: u64,
        term: TermId,
        attach: u64,
        text: String,
        dropped: bool,
    },
    /// Read no further: its file goes.
    Abandon {
        job: u64,
    },
}

/// How long the writer is given, past the exports' time, to remove the
/// files it had open.
const LET_GO_MOST: Duration = Duration::from_millis(250);

/// What one slice of an export reads at most.
const EXPORT_ROWS: u16 = 1_000;
/// Writes waiting for the writer at most: more park their export.
const WRITES: usize = 4;

/// The way to the writer, and whether an export waits for room.
struct Writes {
    tx: SyncSender<Write>,
    parked: Arc<AtomicBool>,
}

/// How a write went to the writer.
enum Handed {
    Taken,
    /// No room: it waits, and the writer says when there is.
    Parked(Write),
    /// The writer is gone.
    Gone,
}

impl Writes {
    /// Hands `write` over without waiting. Said to wait before it is
    /// tried again, so room made in between is never missed.
    fn hand(&self, write: Write) -> Handed {
        let write = match self.tx.try_send(write) {
            Ok(()) => return Handed::Taken,
            Err(TrySendError::Disconnected(_)) => return Handed::Gone,
            Err(TrySendError::Full(write)) => write,
        };
        self.parked.store(true, Ordering::SeqCst);
        match self.tx.try_send(write) {
            Ok(()) => Handed::Taken,
            Err(TrySendError::Disconnected(_)) => Handed::Gone,
            Err(TrySendError::Full(write)) => Handed::Parked(write),
        }
    }
}

/// The engines' thread; it ends once every handle is dropped.
#[derive(Clone, Debug)]
pub struct Vt(Arc<Handle>);

/// The way into the engines' thread: the last one dropped stops it. Its
/// writer's end is heard on the receiver, once it let go of every file;
/// what the closing exports came to, on the report.
#[derive(Debug)]
struct Handle {
    tx: Sender<In>,
    end: std::sync::Mutex<Option<Receiver<()>>>,
    report: Report,
}

/// What exports came to as the thread stopped: each failed or cut short.
type Report = Arc<std::sync::Mutex<Vec<String>>>;

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.tx.send(In::Stop(Instant::now()));
    }
}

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
        let (writes, written) = mpsc::sync_channel(WRITES);
        let parked = Arc::new(AtomicBool::new(false));
        let writes = Writes {
            tx: writes,
            parked: parked.clone(),
        };
        let back = tx.clone();
        let (ended, end) = mpsc::channel();
        std::thread::Builder::new()
            .name("collie-export".to_owned())
            .spawn(move || {
                writer(&written, &back, &parked);
                drop(ended);
            })?;
        let report = Report::default();
        let told = Arc::clone(&report);
        std::thread::Builder::new()
            .name("collie-vt".to_owned())
            .spawn(move || run(&rx, config, &shown, writes, &told))?;
        Ok(Self(Arc::new(Handle {
            tx,
            end: std::sync::Mutex::new(Some(end)),
            report,
        })))
    }

    /// Stops the engines. Exports under way go on for `within`, then
    /// what is not done is abandoned, its file removed; the writer is
    /// waited for until it let go of every file.
    ///
    /// # Errors
    /// Each export that failed or was cut short meanwhile, or the writer
    /// not done in time.
    pub fn close(&self, within: Duration) -> Result<(), String> {
        let _ = self.0.tx.send(In::Stop(Instant::now() + within));
        let end = self
            .0
            .end
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut failed = Vec::new();
        // Past `within`, the writer only removes what it had open.
        match end.map(|end| end.recv_timeout(within + LET_GO_MOST)) {
            // Its sender dropped: the writer ended.
            None | Some(Ok(()) | Err(RecvTimeoutError::Disconnected)) => {}
            Some(Err(RecvTimeoutError::Timeout)) => failed.push(format!(
                "the files being saved were not let go of within {} ms",
                (within + LET_GO_MOST).as_millis()
            )),
        }
        failed.splice(
            0..0,
            std::mem::take(
                &mut *self
                    .0
                    .report
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        );
        if failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        }
    }

    /// Output, or a size, of an attached terminal.
    pub fn seen(&self, seen: Seen) {
        let _ = self.0.tx.send(In::Seen(seen));
    }

    /// Keeps the engines of `which`, each for its attachment, its screen
    /// told only while it is shown; an engine of another attachment, or
    /// of a terminal not named, goes. Told before attaching, so that no
    /// output comes for an engine unknown.
    pub fn keep(&self, which: BTreeMap<TermId, (u64, bool)>) {
        let _ = self.0.tx.send(In::Keep(which));
    }

    /// Asks for `count` history rows of `term`'s engine from `from`,
    /// numbered in `generation`.
    pub fn rows(&self, term: TermId, attach: u64, generation: u64, from: RowId, count: u16) {
        let _ = self.0.tx.send(In::Rows {
            term,
            attach,
            generation,
            from,
            count,
        });
    }

    /// Saves everything `term` keeps as text to a new file in `dir`, a
    /// slice at a time between the engines' other work; where it went
    /// comes as [`Shown::Exported`]. Nothing is left of one that fails.
    pub fn export(&self, job: u64, term: TermId, attach: u64, export: Export, dir: PathBuf) {
        let _ = self.0.tx.send(In::Export {
            job,
            term,
            attach,
            export,
            dir,
        });
    }

    /// Searches a slice of `term`'s history.
    pub fn find(&self, term: TermId, attach: u64, find: Find) {
        let _ = self.0.tx.send(In::Find { term, attach, find });
    }

    /// Draws `term`'s screen as it is, though it printed nothing.
    pub fn anyway(&self, term: TermId, attach: u64) {
        let _ = self.0.tx.send(In::Anyway { term, attach });
    }

    /// Asks for the pixels of `part` of `term`'s screen.
    pub fn pixels(&self, term: TermId, attach: u64, part: Part) {
        let _ = self.0.tx.send(In::Pixels { term, attach, part });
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
    stage: Stage,
    /// Its pane is shown: else its output is taken in and its screen
    /// never told, until it is.
    shown: bool,
    /// Changed since its screen was last told.
    dirty: bool,
    told: Option<Instant>,
}

/// How far a slot's screen is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Not drawn yet.
    Waiting,
    /// Not drawn, and that it printed nothing was told.
    Silent,
    Drawn,
}

impl Slot {
    const fn new(attach: u64, shown: bool) -> Self {
        Self {
            attach,
            engine: None,
            sized: None,
            first: None,
            latest: None,
            stage: Stage::Waiting,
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
        if self.stage != Stage::Drawn {
            return match (self.first, self.latest) {
                (Some(first), Some(latest)) => Some((latest + QUIET).min(first + SETTLE_MAX)),
                // Nothing printed: only to say so.
                _ => self
                    .sized
                    .filter(|_| self.stage == Stage::Waiting)
                    .map(|sized| sized + SETTLE_MAX),
            };
        }
        self.dirty
            .then(|| self.told.map_or_else(Instant::now, |told| told + FRAME))
    }

    /// Whether the screen counts as drawn at `now`: counted from its first
    /// output, never from its size alone.
    fn settled(&self, now: Instant) -> bool {
        match (self.first, self.latest) {
            (Some(first), Some(latest)) => now >= latest + QUIET || now >= first + SETTLE_MAX,
            _ => false,
        }
    }

    /// Sized a while ago, shown, and nothing printed yet.
    fn silent_at(&self, now: Instant) -> bool {
        self.stage == Stage::Waiting
            && self.shown
            && self.first.is_none()
            && self.sized.is_some_and(|sized| now >= sized + SETTLE_MAX)
    }
}

struct Engines<'a> {
    config: Config,
    slots: BTreeMap<TermId, Slot>,
    shown: &'a dyn Fn(Shown),
    /// Exports under way, each in turn.
    exports: std::collections::VecDeque<Exporting>,
    /// Exports whose last word the writer has, not yet said back.
    finishing: std::collections::BTreeSet<u64>,
    writes: Writes,
    /// Stopping: until when exports may still finish.
    stopped: Option<Instant>,
    /// What the exports came to once stopping: nobody shows it any more.
    report: Vec<String>,
}

fn run(rx: &Receiver<In>, config: Config, shown: &dyn Fn(Shown), writes: Writes, told: &Report) {
    let mut engines = Engines {
        config,
        slots: BTreeMap::new(),
        shown,
        exports: std::collections::VecDeque::new(),
        finishing: std::collections::BTreeSet::new(),
        writes,
        stopped: None,
        report: Vec::new(),
    };
    loop {
        // An export under way goes on as soon as nothing else waits,
        // unless it waits for the writer.
        let due = engines
            .slots
            .values()
            .filter_map(Slot::due)
            .chain(engines.exports.iter().any(|e| !e.parked).then(Instant::now))
            .chain(engines.stopped)
            .min();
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
        if let Some(until) = engines.stopped {
            let done = engines.exports.is_empty() && engines.finishing.is_empty();
            if done || Instant::now() >= until {
                engines.cut_short();
                *told
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    std::mem::take(&mut engines.report);
                return;
            }
            // No screens any more: only the exports go on.
            engines.export_slice();
            continue;
        }
        engines.tell(Instant::now());
        engines.export_slice();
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
            In::Anyway { term, attach } => {
                if let Some(slot) = self
                    .slots
                    .get_mut(&term)
                    .filter(|s| s.attach == attach && s.engine.is_some())
                {
                    slot.stage = Stage::Drawn;
                    slot.dirty = true;
                }
            }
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
                job,
                term,
                attach,
                export,
                dir,
            } => self.start_export(job, term, attach, export, &dir),
            // Every export waiting goes on.
            In::Room => self.exports.iter_mut().for_each(|e| e.parked = false),
            In::Written {
                job,
                term,
                attach,
                text,
            } => self.written(job, term, attach, text),
            In::Stop(until) => {
                self.stopped = Some(self.stopped.map_or(until, |was| was.min(until)));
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

    /// The writer ended export `job`: it is said, and read no further.
    fn written(
        &mut self,
        job: u64,
        term: TermId,
        attach: u64,
        text: Result<(String, bool), String>,
    ) {
        self.finishing.remove(&job);
        match self.exports.iter_mut().find(|e| e.job == job) {
            // Failed while under way: read no further, and the writer is
            // told it is done with it, so it forgets it; queued like any
            // write, waiting for room if it must.
            Some(doomed) if text.is_err() => {
                doomed.pending = Some(Write::Abandon { job });
                doomed.ended = true;
            }
            _ => self.exports.retain(|e| e.job != job),
        }
        self.said(job, term, attach, text);
    }

    /// Says how export `job` ended: to the desk, and, once stopping, in
    /// the report if it failed.
    fn said(&mut self, job: u64, term: TermId, attach: u64, text: Result<(String, bool), String>) {
        if self.stopped.is_some()
            && let Err(why) = &text
        {
            self.report
                .push(format!("the export of terminal {} failed: {why}", term.0));
        }
        (self.shown)(Shown::Exported {
            job,
            term,
            attach,
            text,
        });
    }

    /// Stopping, out of time: what is under way is abandoned, its file
    /// removed by the writer, and said.
    fn cut_short(&mut self) {
        for job in self.exports.drain(..) {
            self.report.push(format!(
                "the export of terminal {} was not done as the desk closed: its file was removed",
                job.term.0
            ));
            let _ = self.writes.tx.try_send(Write::Abandon { job: job.job });
        }
        for job in std::mem::take(&mut self.finishing) {
            self.report.push(format!(
                "export {job} was still being published as the desk closed"
            ));
        }
    }

    /// Starts saving `term`'s text into `dir`: the writer makes its file,
    /// under a name nothing else has.
    fn start_export(&mut self, job: u64, term: TermId, attach: u64, export: Export, dir: &Path) {
        self.exports.push_back(Exporting {
            job,
            term,
            attach,
            from: export.history.start,
            export,
            line: String::new(),
            dropped: false,
            pending: Some(Write::Begin {
                job,
                term,
                attach,
                dir: dir.to_owned(),
            }),
            parked: false,
            ended: false,
        });
    }

    /// Goes on with the next export not waiting for the writer, for one
    /// slice: what the writer has not taken goes first, else the next
    /// rows are read. One whose terminal was let go, or changed under it,
    /// is said and abandoned.
    fn export_slice(&mut self) {
        let Some(at) = self.exports.iter().position(|e| !e.parked) else {
            return;
        };
        let Some(mut job) = self.exports.remove(at) else {
            return;
        };
        if job.pending.is_none() {
            let engine = self
                .slots
                .get_mut(&job.term)
                .filter(|s| s.attach == job.attach)
                .and_then(|s| s.engine.as_mut());
            let step = match engine {
                Some(engine) => job.step(engine),
                None => Err("its terminal was let go before it was read".to_owned()),
            };
            job.pending = Some(match step {
                Ok((text, false)) => Write::Chunk { job: job.job, text },
                Ok((mut text, true)) => {
                    text.push_str(&job.rest());
                    job.ended = true;
                    Write::Finish {
                        job: job.job,
                        term: job.term,
                        attach: job.attach,
                        text,
                        dropped: job.dropped,
                    }
                }
                Err(why) => {
                    self.said(job.job, job.term, job.attach, Err(why));
                    job.ended = true;
                    Write::Abandon { job: job.job }
                }
            });
        }
        let write = job.pending.take().expect("set above");
        let finishing = matches!(write, Write::Finish { .. });
        match self.writes.hand(write) {
            // Ended: the writer has its last word, and says how it went.
            Handed::Taken if job.ended => {
                if finishing {
                    self.finishing.insert(job.job);
                }
            }
            Handed::Taken => self.exports.push_back(job),
            Handed::Parked(write) => {
                job.pending = Some(write);
                job.parked = true;
                self.exports.push_back(job);
            }
            Handed::Gone => {
                if !job.ended || finishing {
                    self.said(
                        job.job,
                        job.term,
                        job.attach,
                        Err("its writer stopped".to_owned()),
                    );
                }
            }
        }
    }

    /// Tells every screen drawn and changed whose frame is due.
    fn tell(&mut self, now: Instant) {
        for (term, slot) in &mut self.slots {
            if slot.engine.is_none() {
                continue;
            }
            if slot.stage != Stage::Drawn && slot.settled(now) {
                slot.stage = Stage::Drawn;
                slot.dirty = true;
            }
            if slot.silent_at(now) {
                slot.stage = Stage::Silent;
                (self.shown)(Shown::Silent {
                    term: *term,
                    attach: slot.attach,
                });
            }
            if !slot.shown
                || slot.stage != Stage::Drawn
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

impl Exporting {
    /// Reads the next slice of history, [`EXPORT_ROWS`] rows at most, as
    /// text: and whether all of it is read.
    fn step(&mut self, engine: &mut GhosttyEngine) -> Result<(String, bool), String> {
        let mut text = String::new();
        let mut read = 0;
        while self.from < self.export.history.end {
            if read >= EXPORT_ROWS {
                return Ok((text, false));
            }
            let want = u16::try_from(self.export.history.end - self.from)
                .unwrap_or(u16::MAX)
                .min(EXPORT_ROWS - read);
            match engine.rows(self.export.generation, RowId(self.from), want) {
                Ok(page) if page.rows.is_empty() => break,
                Ok(page) => {
                    let count = u16::try_from(page.rows.len()).unwrap_or(u16::MAX);
                    read = read.saturating_add(count);
                    self.from += u64::from(count);
                    self.lines(&page.rows, &mut text);
                }
                Err(RowsRefused::Outside(history))
                    if history.generation == self.export.generation
                        && history.first.0 > self.from =>
                {
                    self.from = history.first.0;
                    self.dropped = true;
                }
                Err(RowsRefused::Outside(_) | RowsRefused::Stale(_)) => {
                    return Err("the terminal was resized or reset meanwhile".to_owned());
                }
                Err(RowsRefused::Unavailable(why)) => return Err(why),
            }
        }
        Ok((text, true))
    }

    /// `rows` as lines into `text`, a line once it is no longer wrapped on.
    fn lines(&mut self, rows: &[Row], text: &mut String) {
        for row in rows {
            self.line.push_str(&core_reducer::selection::row_text(row));
            if !row.wrapped {
                let line = std::mem::take(&mut self.line);
                text.push_str(line.trim_end());
                text.push('\n');
            }
        }
    }

    /// The screen after the history, and the line it ends on.
    fn rest(&mut self) -> String {
        let mut text = String::new();
        let screen = std::mem::take(&mut self.export.screen);
        self.lines(&screen, &mut text);
        text.push_str(std::mem::take(&mut self.line).trim_end());
        text
    }
}

/// An export the writer has open.
struct Open {
    term: TermId,
    attach: u64,
    part: PathBuf,
    file: std::io::BufWriter<std::fs::File>,
    dir: PathBuf,
}

impl Open {
    fn write(&mut self, text: &str) -> Result<(), String> {
        use std::io::Write as _;
        self.file
            .write_all(text.as_bytes())
            .map_err(|e| format!("{}: {e}", self.part.display()))
    }

    /// The rest written, the file whole on disk, then named.
    fn finish(mut self, text: &str) -> Result<PathBuf, String> {
        self.write(text)?;
        let failed = |e: std::io::Error| format!("{}: {e}", self.part.display());
        let file = self.file.into_inner().map_err(|e| failed(e.into_error()))?;
        file.sync_all().map_err(failed)?;
        drop(file);
        crate::staged::publish(&self.part, &self.dir, "txt")
    }
}

/// The writer: exports' files made and written off the engines' thread,
/// as they come. Room made for an export waiting is said. A file that
/// cannot be made or written is said once, and what more comes for it
/// dropped; one abandoned, or never finished (the engines gone), goes.
fn writer(written: &Receiver<Write>, back: &Sender<In>, parked: &AtomicBool) {
    let mut open: BTreeMap<u64, Open> = BTreeMap::new();
    // Said to have failed: what more comes for them goes nowhere.
    let mut retired: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();
    let say = |job, term, attach, text| {
        let _ = back.send(In::Written {
            job,
            term,
            attach,
            text,
        });
    };
    while let Ok(write) = written.recv() {
        if parked.swap(false, Ordering::SeqCst) {
            let _ = back.send(In::Room);
        }
        match write {
            Write::Begin {
                job,
                term,
                attach,
                dir,
            } => match crate::staged::part(&dir) {
                Ok((part, file)) => {
                    let file = std::io::BufWriter::new(file);
                    open.insert(
                        job,
                        Open {
                            term,
                            attach,
                            part,
                            file,
                            dir,
                        },
                    );
                }
                Err(why) => {
                    retired.insert(job);
                    say(job, term, attach, Err(why));
                }
            },
            Write::Chunk { job, text } => {
                if let Some(Err(why)) = open.get_mut(&job).map(|o| o.write(&text))
                    && let Some(o) = open.remove(&job)
                {
                    // A write failed: said, its file gone, the rest unread.
                    drop(o.file);
                    let _ = std::fs::remove_file(&o.part);
                    retired.insert(job);
                    say(job, o.term, o.attach, Err(why));
                }
            }
            Write::Finish {
                job,
                term,
                attach,
                text,
                dropped,
            } => match open.remove(&job) {
                Some(o) => {
                    let part = o.part.clone();
                    let done = o.finish(&text);
                    if done.is_err() {
                        let _ = std::fs::remove_file(&part);
                    }
                    say(
                        job,
                        term,
                        attach,
                        done.map(|p| (p.display().to_string(), dropped)),
                    );
                }
                // Said already.
                None if retired.remove(&job) => {}
                // Never begun: said, never dropped unheard.
                None => say(job, term, attach, Err("its file was never made".to_owned())),
            },
            Write::Abandon { job } => {
                retired.remove(&job);
                if let Some(o) = open.remove(&job) {
                    drop(o.file);
                    let _ = std::fs::remove_file(&o.part);
                }
            }
        }
    }
    for o in open.into_values() {
        drop(o.file);
        let _ = std::fs::remove_file(&o.part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(n: u64) -> Write {
        Write::Chunk {
            job: n,
            text: String::new(),
        }
    }

    /// A writer with no room parks what waits; once it takes something,
    /// it says there is room, and what waited goes.
    #[test]
    fn a_full_writer_parks_and_says_when_there_is_room() {
        let (tx, written) = mpsc::sync_channel(1);
        let parked = Arc::new(AtomicBool::new(false));
        let writes = Writes {
            tx,
            parked: parked.clone(),
        };
        assert!(matches!(writes.hand(chunk(1)), Handed::Taken));
        let Handed::Parked(waiting) = writes.hand(chunk(2)) else {
            panic!("no room, and not parked");
        };
        assert!(parked.load(Ordering::SeqCst));
        // The writer takes one: room is said.
        let (back, heard) = mpsc::channel();
        let thread = std::thread::spawn(move || writer(&written, &back, &parked));
        let deadline = Instant::now() + Duration::from_secs(5);
        let room = loop {
            if let Ok(In::Room) = heard.try_recv() {
                break true;
            }
            if Instant::now() > deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(room, "room was said");
        assert!(matches!(writes.hand(waiting), Handed::Taken));
        drop(writes);
        thread.join().unwrap();
    }

    /// The writer's files go when it is never finished: abandoned, or the
    /// engines gone.
    #[test]
    fn a_file_never_finished_goes() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, written) = mpsc::sync_channel(4);
        let (back, _heard) = mpsc::channel();
        let parked = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn(move || writer(&written, &back, &parked));
        for job in [1, 2] {
            tx.send(Write::Begin {
                job,
                term: TermId(1),
                attach: 1,
                dir: dir.path().to_owned(),
            })
            .unwrap();
        }
        tx.send(Write::Abandon { job: 1 }).unwrap();
        drop(tx);
        thread.join().unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// A name taken is never written over.
    #[test]
    fn publishing_takes_a_name_nothing_has() {
        use crate::staged::{part, publish};
        let dir = tempfile::tempdir().unwrap();
        let (one, _) = part(dir.path()).unwrap();
        std::fs::write(&one, "one").unwrap();
        let first = publish(&one, dir.path(), "txt").unwrap();
        let (two, _) = part(dir.path()).unwrap();
        std::fs::write(&two, "two").unwrap();
        let second = publish(&two, dir.path(), "txt").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(first).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(second).unwrap(), "two");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    /// What the writer says of a job: its file's path and whether older
    /// rows went, or why it failed.
    type Said = (u64, Result<(String, bool), String>);

    /// What the writer said of each job, once it ended.
    fn said(writes: Vec<Write>) -> Vec<Said> {
        let (tx, written) = mpsc::sync_channel(writes.len().max(1));
        let (back, heard) = mpsc::channel();
        let parked = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn(move || writer(&written, &back, &parked));
        for write in writes {
            tx.send(write).unwrap();
        }
        drop(tx);
        thread.join().unwrap();
        heard
            .try_iter()
            .filter_map(|heard| match heard {
                In::Written { job, text, .. } => Some((job, text)),
                _ => None,
            })
            .collect()
    }

    /// A file that cannot be made is said once, by the writer, and what
    /// more comes for it goes nowhere; a finish for an export never begun
    /// is said, never dropped unheard.
    #[test]
    fn a_file_that_cannot_be_made_is_said_once() {
        let dir = tempfile::tempdir().unwrap();
        // A file where its folder would be.
        let blocked = dir.path().join("saved");
        std::fs::write(&blocked, "").unwrap();
        let finish = |job| Write::Finish {
            job,
            term: TermId(1),
            attach: 1,
            text: "rest".to_owned(),
            dropped: false,
        };
        let said = said(vec![
            Write::Begin {
                job: 1,
                term: TermId(1),
                attach: 1,
                dir: blocked.join("deeper"),
            },
            chunk(1),
            finish(1),
            finish(2),
        ]);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(matches!(&said[0], (1, Err(_))), "{said:?}");
        assert_eq!(said[1], (2, Err("its file was never made".to_owned())));
    }

    /// An export the writer said failed is read no further: what goes
    /// next for it, and last, is the word that the writer may forget it,
    /// waiting for room if it must. It is said once.
    #[test]
    fn an_export_that_failed_is_abandoned_through_the_queue() {
        let (tx, written) = mpsc::sync_channel(1);
        let writes = Writes {
            tx,
            parked: Arc::new(AtomicBool::new(false)),
        };
        let shown = std::cell::RefCell::new(Vec::new());
        let show = |s: Shown| shown.borrow_mut().push(s);
        let mut engines = Engines {
            config: Config::new(term_herdr::PROFILE),
            slots: BTreeMap::new(),
            shown: &show,
            exports: std::collections::VecDeque::new(),
            finishing: std::collections::BTreeSet::new(),
            writes,
            stopped: None,
            report: Vec::new(),
        };
        let export = Export {
            generation: 0,
            history: 0..0,
            screen: Vec::new(),
        };
        engines.start_export(1, TermId(1), 1, export, Path::new("/nowhere"));
        engines.export_slice();
        assert!(matches!(
            written.try_recv(),
            Ok(Write::Begin { job: 1, .. })
        ));
        // The writer is full when the failure comes back.
        engines.writes.tx.try_send(chunk(9)).unwrap();
        engines.written(1, TermId(1), 1, Err("cannot make it".to_owned()));
        engines.export_slice();
        assert_eq!(engines.exports.len(), 1, "waits for room");
        assert!(matches!(
            written.try_recv(),
            Ok(Write::Chunk { job: 9, .. })
        ));
        // The writer took it, and says there is room.
        engines.take(In::Room);
        engines.export_slice();
        assert!(matches!(written.try_recv(), Ok(Write::Abandon { job: 1 })));
        assert!(engines.exports.is_empty(), "done with it");
        engines.export_slice();
        assert!(written.try_recv().is_err(), "nothing more for it");
        let said = shown
            .borrow()
            .iter()
            .filter(|s| matches!(s, Shown::Exported { job: 1, .. }))
            .count();
        assert_eq!(said, 1);
    }
}
