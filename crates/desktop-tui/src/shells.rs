//! The host's terminals for the desk's panes (design §10): herdr's list,
//! followed, and each terminal a pane shows attached. The desktop runs the
//! terminal's VT engine in its own process, so collied plays no part.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use core_ports::{
    AttachEnd, AttachEvent, PortError, RunSpec, TermAttachment as _, TermEvent, TermEvents as _,
    TermExit, TermInfo, TerminalRuntime,
};
use core_schema::ids::TermId;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// The terminals as collied has them: `[terminal]` in
/// `<root>/collie.toml` (its herdr core, `hc` on `PATH` unless named, and
/// the history each keeps).
///
/// # Errors
/// The file is unreadable or invalid.
pub fn terminal(root: &Path) -> Result<collie_config::Terminal, String> {
    collie_config::Config::load(root)
        .map(|config| config.terminal)
        .map_err(|e| e.to_string())
}

/// The most bytes of the attached terminal's output on their way to the
/// screen: past it, the terminal is read no further until the screen took
/// some in, and hc holds the rest back.
const OUTPUT_BUDGET: usize = 4 << 20;

/// History rows (as the terminal shows them, wrapped) each attachment
/// asks for: as collied's own terminals do.
pub const SEED_LINES: u32 = 10_000;
/// Attachments seeding their history at once; the rest wait their turn,
/// in the order asked (the focused terminal first).
const SEEDS_AT_ONCE: usize = 2;

/// The most bytes typed into one terminal and not yet taken by it: past
/// it, more is refused, said, never queued without end.
pub const INPUT_BUDGET: usize = 4 << 20;

/// Room kept past [`INPUT_BUDGET`] for keys let go: a program never
/// misses a release because typing filled the queue.
pub const RELEASE_RESERVE: usize = 64 << 10;

/// The longest an attachment let go of is given, once its turn has come,
/// to take what was typed into it, off the desk's loop: past it, the rest
/// is dropped and said.
pub const DRAIN_MOST: Duration = Duration::from_millis(500);

/// The first and the longest wait before the runtime is tried again.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);

/// What the terminals have to say.
#[derive(Debug)]
pub enum News {
    /// Every terminal, replacing what was known.
    Listed(Vec<TermInfo>),
    Changed(TermInfo),
    Removed(TermId),
    /// The runtime cannot be reached; it is tried again.
    Unavailable(String),
    /// An attachment ended, every output it had given.
    Ended {
        term: TermId,
        attach: u64,
        end: Ended,
    },
    /// A terminal the desktop started.
    Started(TermInfo),
    Failed(String),
    /// What was typed into an attachment let go of did not all go. Kept
    /// until the desk says it heard it ([`Shells::heard`]): what it never
    /// heard, closing returns.
    Dropped {
        said: u64,
        why: String,
    },
}

/// Why an attachment ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The terminal's process ended.
    Exited(TermExit),
    /// The way to it went; it may run on, and another attachment may
    /// find it.
    Lost(String),
    /// It cannot be watched: not tried again.
    Failed(String),
}

impl Ended {
    /// Of a port error: lost when the way to the runtime failed.
    fn of(e: &PortError) -> Self {
        match e {
            PortError::Closed | PortError::Timeout | PortError::Io(_) => Self::Lost(e.to_string()),
            _ => Self::Failed(e.to_string()),
        }
    }
}

/// What an attachment shows of its terminal, for its engine: in order,
/// on a way of its own (the engines' thread), never behind the desk.
#[derive(Debug)]
pub enum Seen {
    Output {
        term: TermId,
        attach: u64,
        output: Output,
    },
    /// Output that draws its whole screen again.
    Repaint {
        term: TermId,
        attach: u64,
        output: Output,
    },
    /// The terminal has this size now.
    Resized {
        term: TermId,
        attach: u64,
        cols: u16,
        rows: u16,
    },
}

impl Seen {
    /// Whose it is: the terminal and its attachment.
    #[must_use]
    pub const fn of(&self) -> (TermId, u64) {
        match self {
            Self::Output { term, attach, .. }
            | Self::Repaint { term, attach, .. }
            | Self::Resized { term, attach, .. } => (*term, *attach),
        }
    }
}

/// Where what attachments show goes.
pub type SeenBy = Arc<dyn Fn(Seen) + Send + Sync>;

/// Output on its way to the screen, holding its share of
/// [`OUTPUT_BUDGET`] until dropped: once taken in.
#[derive(Debug)]
pub struct Output {
    pub bytes: Vec<u8>,
    _held: tokio::sync::OwnedSemaphorePermit,
}

struct Attached {
    attach: u64,
    /// What is typed, in order; `typed` counts its bytes not yet handed
    /// to the attachment (the budget's measure).
    input: mpsc::UnboundedSender<Vec<u8>>,
    typed: Arc<std::sync::atomic::AtomicUsize>,
    /// The size last asked for: only the latest goes.
    size: tokio::sync::watch::Sender<Option<(u16, u16)>>,
    /// Let go of: it takes what waits, flushes, and ends within
    /// [`DRAIN_MOST`] of its turn; what goes wrong is said apart, the
    /// desk watching another attachment by then.
    let_go: tokio::sync::watch::Sender<bool>,
}

/// Drains that failed, said to the desk and kept until it heard them.
#[derive(Clone, Default)]
struct Unsaid {
    next: Arc<std::sync::atomic::AtomicU64>,
    said: Arc<std::sync::Mutex<BTreeMap<u64, String>>>,
}

impl Unsaid {
    fn say(&self, news: &mpsc::UnboundedSender<News>, why: String) {
        let said = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.kept().insert(said, why.clone());
        let _ = news.send(News::Dropped { said, why });
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, String>> {
        self.said
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The terminals; dropping it stops following them and detaches.
pub struct Shells<R> {
    runtime: Arc<R>,
    news: mpsc::UnboundedSender<News>,
    seen: SeenBy,
    seeds: Arc<tokio::sync::Semaphore>,
    follow: AbortHandle,
    attached: BTreeMap<TermId, Attached>,
    /// Each terminal's last attachment, ended once its pump has: the next
    /// waits for it before it attaches, so it types nothing before what
    /// was typed into the one before has gone. Taken when asked, before
    /// anything runs: the order is the order asked, however many come
    /// between, and one let go of waits its turn too.
    last: BTreeMap<TermId, tokio::sync::oneshot::Receiver<()>>,
    /// Every pump, attached or draining; a finished one is reaped.
    pumps: tokio::task::JoinSet<()>,
    unsaid: Unsaid,
}

impl<R> std::fmt::Debug for Shells<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shells")
            .field("attached", &self.attached.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl<R> Drop for Shells<R> {
    /// Best effort only: [`Shells::close`] is how the desk lets go.
    fn drop(&mut self) {
        self.follow.abort();
        self.pumps.abort_all();
    }
}

impl<R> Shells<R>
where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    /// Starts following `runtime`'s terminals; news goes to `news`, and
    /// what attached terminals show to `seen`.
    #[must_use]
    pub fn start(runtime: R, news: mpsc::UnboundedSender<News>, seen: SeenBy) -> Self {
        let runtime = Arc::new(runtime);
        let follow = tokio::spawn(follow(runtime.clone(), news.clone())).abort_handle();
        Self {
            runtime,
            news,
            seen,
            seeds: Arc::new(tokio::sync::Semaphore::new(SEEDS_AT_ONCE)),
            follow,
            attached: BTreeMap::new(),
            last: BTreeMap::new(),
            pumps: tokio::task::JoinSet::new(),
            unsaid: Unsaid::default(),
        }
    }

    /// The desk heard the drain failure `said`.
    pub fn heard(&self, said: u64) {
        self.unsaid.kept().remove(&said);
    }

    /// Lets go of every terminal: what was typed into each, releases
    /// among it, goes and leaves this process, all within `within`; past
    /// it, the rest is dropped.
    ///
    /// # Errors
    /// Every way what was typed did not all go, the desk never having
    /// heard it: a drain that failed or ran out of time, a pump that
    /// failed, or `within` passing first.
    pub async fn close(&mut self, within: Duration) -> Result<(), String> {
        let until = tokio::time::Instant::now() + within;
        for attached in std::mem::take(&mut self.attached).into_values() {
            attached.let_go.send_replace(true);
            drop(attached.input);
        }
        let mut failed = Vec::new();
        let pumps = &mut self.pumps;
        let ended = async {
            let mut broke = Vec::new();
            while let Some(ended) = pumps.join_next().await {
                if let Err(e) = ended {
                    broke.push(e);
                }
            }
            broke
        };
        match tokio::time::timeout_at(until, ended).await {
            Ok(broke) => failed.extend(broke.into_iter().map(|e| pump_broke(&e))),
            Err(_) => failed.push(format!(
                "what was typed into the terminals did not all go within {} ms",
                within.as_millis()
            )),
        }
        self.follow.abort();
        self.pumps.abort_all();
        failed.extend(std::mem::take(&mut *self.unsaid.kept()).into_values());
        if failed.is_empty() {
            Ok(())
        } else {
            Err(failed.join("; "))
        }
    }

    /// The terminals attached, each with its attachment.
    #[must_use]
    pub fn attached(&self) -> BTreeMap<TermId, u64> {
        self.attached.iter().map(|(t, a)| (*t, a.attach)).collect()
    }

    /// Watches `term`, the one made at `created_ms`, through attachment
    /// `attach`, letting go of the attachment it had. Another terminal
    /// under its number is never watched.
    pub fn attach(&mut self, term: TermId, attach: u64, created_ms: u64) {
        self.detach(term);
        self.reap();
        let (input, inputs) = mpsc::unbounded_channel();
        let typed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (size, sizes) = tokio::sync::watch::channel(None);
        let (let_go, mut gone) = tokio::sync::watch::channel(false);
        let controls = Controls {
            input: inputs,
            typed: Arc::clone(&typed),
            size: sizes,
        };
        let runtime = self.runtime.clone();
        let (news, seen) = (self.news.clone(), self.seen.clone());
        let seeds = Arc::clone(&self.seeds);
        let unsaid = self.unsaid.clone();
        // Its place, taken now: after the one before, before any after.
        let (done, ended) = tokio::sync::oneshot::channel::<()>();
        let before = self.last.insert(term, ended);
        self.pumps.spawn(async move {
            // Held until this one ends, aborted or not: the next waits.
            let _done = done;
            if let Some(before) = before {
                let _ = before.await;
            }
            // Let go of before its turn, with nothing typed: nothing to do.
            if *gone.borrow() && controls.input.is_empty() {
                return;
            }
            let work = async {
                // Never closed: a turn always comes.
                let Ok(turn) = seeds.acquire_owned().await else {
                    return None;
                };
                match runtime.attach(term, SEED_LINES).await {
                    Ok(attachment) if attachment.created_ms() != created_ms => Some(Ended::Failed(
                        format!("terminal {} is another terminal now", term.0),
                    )),
                    Ok(attachment) => {
                        pump(term, attach, attachment, (controls, turn), &*seen).await
                    }
                    Err(e) => Some(Ended::of(&e)),
                }
            };
            // Let go of, it has `DRAIN_MOST` from then (or from its turn).
            let deadline = async {
                let _ = gone.wait_for(|gone| *gone).await;
                tokio::time::sleep(DRAIN_MOST).await;
            };
            let end = tokio::select! {
                biased;
                end = work => end,
                () = deadline => Some(Ended::Lost(format!(
                    "it was not done within {} ms",
                    DRAIN_MOST.as_millis()
                ))),
            };
            let let_go = *gone.borrow();
            match end {
                // Let go of, and all it had typed gone.
                None => {}
                // What it had typed did not all go: said, whichever
                // attachment the desk watches now, and kept until heard.
                Some(Ended::Lost(why) | Ended::Failed(why)) if let_go => unsaid.say(
                    &news,
                    format!(
                        "terminal {} did not take all that was typed before it was let go \
                         (attachment {attach}): {why}",
                        term.0
                    ),
                ),
                Some(end) => {
                    let _ = news.send(News::Ended { term, attach, end });
                }
            }
        });
        self.attached.insert(
            term,
            Attached {
                attach,
                input,
                typed,
                size,
                let_go,
            },
        );
    }

    /// Pumps that ended are let go of; one that failed (panicked) is said
    /// as a drain that failed.
    fn reap(&mut self) {
        while let Some(ended) = self.pumps.try_join_next() {
            if let Err(e) = ended {
                self.unsaid.say(&self.news, pump_broke(&e));
            }
        }
    }

    /// Lets go of `term`'s attachment. What was typed into it and not
    /// yet taken (releases among it) still goes, in order, through it, and
    /// is flushed: waited for off the desk's loop for at most
    /// [`DRAIN_MOST`] from its turn; past it, it is dropped and said.
    pub fn detach(&mut self, term: TermId) {
        let Some(attached) = self.attached.remove(&term) else {
            return;
        };
        attached.let_go.send_replace(true);
        // Closed: the attachment ends once it has taken what waits.
        drop(attached.input);
    }

    /// Types `bytes` into `term`.
    ///
    /// # Errors
    /// It is not attached, or more than [`INPUT_BUDGET`] would wait to be
    /// taken: nothing of `bytes` is sent.
    pub fn input(&self, term: TermId, bytes: Vec<u8>) -> Result<(), String> {
        self.send(term, None, bytes, INPUT_BUDGET)
    }

    /// Lets go of a key in `term`, only through `attach`, which heard it
    /// pressed: with [`RELEASE_RESERVE`] of room past what typing has.
    ///
    /// # Errors
    /// It is not attached through `attach`, or even the reserve is full.
    pub fn release(&self, term: TermId, attach: u64, bytes: Vec<u8>) -> Result<(), String> {
        self.send(term, Some(attach), bytes, INPUT_BUDGET + RELEASE_RESERVE)
    }

    fn send(
        &self,
        term: TermId,
        attach: Option<u64>,
        bytes: Vec<u8>,
        budget: usize,
    ) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        let Some(attached) = self
            .attached
            .get(&term)
            .filter(|a| attach.is_none_or(|attach| a.attach == attach))
        else {
            return Err(format!(
                "terminal {} is not being watched: nothing was typed",
                term.0
            ));
        };
        let waiting = attached.typed.load(Ordering::Acquire);
        if waiting + bytes.len() > budget {
            return Err(format!(
                "terminal {} is not taking input this fast ({} KiB wait, {} KiB more \
                 asked): none of it was sent",
                term.0,
                waiting / 1024,
                bytes.len().div_ceil(1024)
            ));
        }
        attached.typed.fetch_add(bytes.len(), Ordering::AcqRel);
        attached
            .input
            .send(bytes)
            .map_err(|_| format!("terminal {} can no longer be typed into", term.0))
    }

    /// Gives `term` this size, if attached; one asked for before it was
    /// given is replaced.
    pub fn resize(&self, term: TermId, cols: u16, rows: u16) {
        if let Some(attached) = self.attached.get(&term) {
            attached.size.send_replace(Some((cols, rows)));
        }
    }

    /// Reads back `term`, which ended before it was watched: its screen
    /// and history, as hc keeps them in text, go to its engine for
    /// `attach` as output, at `cols` by `rows`. Failing, it is
    /// [`News::Ended`].
    pub fn read_back(&self, term: TermId, attach: u64, cols: u16, rows: u16) {
        let (runtime, seen, news) = (self.runtime.clone(), self.seen.clone(), self.news.clone());
        tokio::spawn(async move {
            match runtime.read(term, SEED_LINES).await {
                Ok(text) => {
                    let bytes = text
                        .trim_end_matches('\n')
                        .replace('\n', "\r\n")
                        .into_bytes();
                    let budget = Arc::new(tokio::sync::Semaphore::new(
                        bytes.len().clamp(1, tokio::sync::Semaphore::MAX_PERMITS),
                    ));
                    let share =
                        u32::try_from(bytes.len().clamp(1, tokio::sync::Semaphore::MAX_PERMITS))
                            .unwrap_or(u32::MAX);
                    let Ok(held) = budget.acquire_many_owned(share).await else {
                        return;
                    };
                    seen(Seen::Resized {
                        term,
                        attach,
                        cols,
                        rows,
                    });
                    seen(Seen::Output {
                        term,
                        attach,
                        output: Output { bytes, _held: held },
                    });
                }
                Err(e) => {
                    let _ = news.send(News::Ended {
                        term,
                        attach,
                        end: Ended::Failed(format!("cannot read it back: {e}")),
                    });
                }
            }
        });
    }

    /// Starts a terminal; it is reported as [`News::Started`].
    pub fn run(&self, spec: RunSpec) {
        let runtime = self.runtime.clone();
        let news = self.news.clone();
        tokio::spawn(async move {
            let _ = news.send(match runtime.run(spec).await {
                Ok(info) => News::Started(info),
                Err(e) => News::Failed(format!("cannot start a shell: {e}")),
            });
        });
    }
}

/// What is said of a pump that failed rather than ended.
fn pump_broke(e: &tokio::task::JoinError) -> String {
    if e.is_panic() {
        "a terminal's attachment failed (it panicked): what was typed into it may not all \
         have gone"
            .to_owned()
    } else {
        "a terminal's attachment was stopped before it was done: what was typed into it may \
         not all have gone"
            .to_owned()
    }
}

/// What the desk asks of one attachment.
struct Controls {
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    typed: Arc<std::sync::atomic::AtomicUsize>,
    size: tokio::sync::watch::Receiver<Option<(u16, u16)>>,
}

/// Carries one attachment until it ends; why it ended.
async fn pump<A: core_ports::TermAttachment>(
    term: TermId,
    attach: u64,
    mut attachment: A,
    (mut controls, turn): (Controls, tokio::sync::OwnedSemaphorePermit),
    seen: &(dyn Fn(Seen) + Send + Sync),
) -> Option<Ended> {
    // Held while the history comes: until its output pauses, or for at
    // most the longest a screen waits to show.
    let mut turn = Some(turn);
    let seeding = tokio::time::Instant::now();
    let budget = Arc::new(tokio::sync::Semaphore::new(OUTPUT_BUDGET));
    // Output read and waiting for room; the terminal is read no further
    // meanwhile, while typing goes on.
    let mut waiting: Option<(bool, Vec<u8>)> = None;
    loop {
        let share = waiting
            .as_ref()
            .map_or(0, |(_, bytes)| bytes.len().min(OUTPUT_BUDGET));
        let room = Arc::clone(&budget)
            .acquire_many_owned(u32::try_from(share).expect("within the budget"));
        if seeding.elapsed() >= crate::vt::SETTLE_MAX {
            turn = None;
        }
        tokio::select! {
            () = tokio::time::sleep(crate::vt::QUIET), if turn.is_some() && waiting.is_none() => {
                turn = None;
            }
            held = room, if waiting.is_some() => {
                let (repaint, bytes) = waiting.take().expect("waiting");
                let output = Output { bytes, _held: held.expect("never closed") };
                seen(if repaint {
                    Seen::Repaint { term, attach, output }
                } else {
                    Seen::Output { term, attach, output }
                });
            }
            event = attachment.next(), if waiting.is_none() => match event {
                Ok(Some(AttachEvent::Output(bytes))) => waiting = Some((false, bytes)),
                Ok(Some(AttachEvent::Repaint(bytes))) => waiting = Some((true, bytes)),
                Ok(Some(AttachEvent::Resized { cols, rows })) => {
                    seen(Seen::Resized { term, attach, cols, rows });
                }
                Ok(Some(AttachEvent::Ended(AttachEnd::Exited(exit)))) => {
                    return Some(Ended::Exited(exit));
                }
                Ok(Some(AttachEvent::Ended(AttachEnd::Lost(why)))) => return Some(Ended::Lost(why)),
                Ok(None) => return Some(Ended::Lost("the terminal's stream ended".to_owned())),
                Err(e) => return Some(Ended::of(&e)),
            },
            typed = controls.input.recv() => {
                // Let go of, once all typed is taken: it leaves this
                // process before the attachment is dropped.
                let Some(bytes) = typed else {
                    return attachment.flush(DRAIN_MOST).await.err().map(|e| Ended::of(&e));
                };
                let len = bytes.len();
                let done = attachment.input(bytes).await;
                controls.typed.fetch_sub(len, std::sync::atomic::Ordering::AcqRel);
                if let Err(e) = done {
                    return Some(Ended::of(&e));
                }
            }
            Ok(()) = controls.size.changed() => {
                let asked = *controls.size.borrow_and_update();
                if let Some((cols, rows)) = asked
                    && let Err(e) = attachment.resize(cols, rows).await
                {
                    return Some(Ended::of(&e));
                }
            }
        }
    }
}

/// Follows the runtime's list for as long as the desktop runs.
async fn follow<R: TerminalRuntime>(runtime: Arc<R>, news: mpsc::UnboundedSender<News>) {
    let mut wait = RETRY_FIRST;
    loop {
        let why = match runtime.events().await {
            Ok(mut events) => loop {
                match events.next().await {
                    Ok(Some(TermEvent::Reset(all))) => {
                        wait = RETRY_FIRST;
                        if news.send(News::Listed(all)).is_err() {
                            return;
                        }
                    }
                    Ok(Some(TermEvent::Upsert(info))) => {
                        let _ = news.send(News::Changed(*info));
                    }
                    Ok(Some(TermEvent::Removed(id))) => {
                        let _ = news.send(News::Removed(id));
                    }
                    Ok(None) => break "the terminal runtime went away".to_owned(),
                    Err(e) => break e.to_string(),
                }
            },
            Err(e) => e.to_string(),
        };
        if news.send(News::Unavailable(why)).is_err() {
            return;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
    }
}
