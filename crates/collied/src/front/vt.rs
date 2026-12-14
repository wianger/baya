//! The VT pool (design §5): the engine of every live terminal, on a fixed
//! set of threads.
//!
//! - Engines are not `Send`: each is made on the thread it was given,
//!   round-robin, and stays there.
//! - What a terminal says (output, repaints, sizes) comes through a bounded
//!   queue, and the terminal is read again only once the queue has room: a
//!   busy thread slows the terminal's stream down instead of storing it.
//! - A thread works in turns. In each, every engine first answers what it
//!   was asked (frames, history, whether anyone watches), then takes in at
//!   most [`TURN_BYTES`] of its input: a terminal flooding its output
//!   leaves the others on its thread their share.
//! - After its turn, an engine hands the images it keyed to the host's
//!   [image store](super::images).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use core_ports::{TermPixels, VtEngine};
use core_schema::ids::{ImageKey, TermId};
use core_schema::term::{RowId, RowsRefused, TermFrame, TermRows};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{mpsc, oneshot, watch};

use super::images::Images;

/// Makes the engine of a terminal at its first size.
pub type Engines = Arc<dyn Fn(TermId, u16, u16) -> Box<dyn VtEngine> + Send + Sync>;

/// The most threads a pool has, whatever the machine offers.
const MAX_THREADS: usize = 4;
/// Inputs a terminal's queue holds before its reader waits.
const INPUT_DEPTH: usize = 8;
/// The input an engine takes in per turn, past which the next engine on its
/// thread goes first. One input is taken in whole.
const TURN_BYTES: usize = 64 << 10;

/// What a terminal says, in order.
#[derive(Debug)]
pub(super) enum Input {
    Resize(u16, u16),
    Feed(Vec<u8>),
    Repaint(Vec<u8>),
    /// Answered once all that came before it is taken in.
    Finish(oneshot::Sender<()>),
}

impl Input {
    fn len(&self) -> usize {
        match self {
            Self::Resize(..) | Self::Finish(_) => 0,
            Self::Feed(bytes) | Self::Repaint(bytes) => bytes.len(),
        }
    }
}

/// What an engine is asked.
enum Ask {
    Frame {
        sent: u64,
        reply: oneshot::Sender<Option<TermFrame>>,
    },
    Rows {
        generation: u64,
        from: RowId,
        count: u16,
        reply: oneshot::Sender<Result<TermRows, RowsRefused>>,
    },
    Image {
        key: ImageKey,
        reply: oneshot::Sender<Option<TermPixels>>,
    },
    Watch(bool),
}

/// Wakes a thread with nothing to do.
#[derive(Default)]
struct Bell {
    rung: Mutex<bool>,
    ear: Condvar,
}

impl Bell {
    fn ring(&self) {
        *self.rung.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.ear.notify_one();
    }

    /// Waits for a ring since the last wait.
    fn wait(&self) {
        let mut rung = self.rung.lock().unwrap_or_else(PoisonError::into_inner);
        while !*rung {
            rung = self.ear.wait(rung).unwrap_or_else(PoisonError::into_inner);
        }
        *rung = false;
    }
}

/// Rings a bell once it goes: declared after a sender, so the sender is
/// gone first and the thread woken finds it so.
struct Ringer(Arc<Bell>);

impl Drop for Ringer {
    fn drop(&mut self) {
        self.0.ring();
    }
}

struct Thread {
    slots: std::sync::mpsc::Sender<Lane>,
    bell: Arc<Bell>,
}

/// The threads every engine runs on.
pub(super) struct Pool {
    threads: Vec<Thread>,
    next: AtomicUsize,
}

impl Pool {
    /// A pool as large as the machine allows, up to [`MAX_THREADS`].
    pub(super) fn new(engines: Engines, images: Arc<Images>) -> Self {
        let size = std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS));
        Self::with_threads(size, engines, images)
    }

    fn with_threads(size: usize, engines: Engines, images: Arc<Images>) -> Self {
        let threads = (0..size)
            .map(move |i| {
                let (slots, inbox) = std::sync::mpsc::channel();
                let bell = Arc::new(Bell::default());
                let (rung, engines, images) = (bell.clone(), engines.clone(), images.clone());
                std::thread::Builder::new()
                    .name(format!("vt-{i}"))
                    .spawn(move || work(&inbox, &rung, &engines, &images))
                    .expect("the OS starts a thread");
                Thread { slots, bell }
            })
            .collect();
        Self {
            threads,
            next: AtomicUsize::new(0),
        }
    }

    /// An engine for `term`, made at the terminal's first size: what feeds
    /// it, and what asks it.
    pub(super) fn open(&self, term: TermId) -> (Feed, Engine) {
        let thread = &self.threads[self.next.fetch_add(1, Ordering::Relaxed) % self.threads.len()];
        let (input, inputs) = mpsc::channel(INPUT_DEPTH);
        let (asks, questions) = std::sync::mpsc::channel();
        let (numbered, frames) = watch::channel(0);
        let lane = Lane {
            term,
            inputs,
            questions,
            numbered,
        };
        // A thread ends only once the pool does.
        let _ = thread.slots.send(lane);
        thread.bell.ring();
        let feed = Feed {
            input,
            bell: Ringer(thread.bell.clone()),
        };
        let engine = Engine {
            asks,
            bell: Ringer(thread.bell.clone()),
            frames,
        };
        (feed, engine)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // A thread ends once nothing can give it engines and its last
        // engine went.
        for thread in std::mem::take(&mut self.threads) {
            drop(thread.slots);
            thread.bell.ring();
        }
    }
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("threads", &self.threads.len())
            .finish_non_exhaustive()
    }
}

/// What feeds an engine.
pub(super) struct Feed {
    input: mpsc::Sender<Input>,
    bell: Ringer,
}

impl Feed {
    /// Waits for room, then queues `input`: false once the engine went.
    pub(super) async fn put(&self, input: Input) -> bool {
        let queued = self.input.send(input).await.is_ok();
        self.bell.0.ring();
        queued
    }

    /// Returns once the engine took in all that was put before, or went.
    pub(super) async fn finish(&self) {
        let (tx, rx) = oneshot::channel();
        if self.put(Input::Finish(tx)).await {
            let _ = rx.await;
        }
    }
}

/// What asks an engine.
pub(super) struct Engine {
    asks: std::sync::mpsc::Sender<Ask>,
    bell: Ringer,
    /// The engine's frame number.
    pub(super) frames: watch::Receiver<u64>,
}

impl Engine {
    fn ask(&self, ask: Ask) {
        // Answered with a dropped reply once the engine went.
        let _ = self.asks.send(ask);
        self.bell.0.ring();
    }

    /// What brings a viewer from frame `sent` to the screen now.
    pub(super) async fn frame_since(&self, sent: u64) -> Option<TermFrame> {
        let (reply, frame) = oneshot::channel();
        self.ask(Ask::Frame { sent, reply });
        frame.await.ok().flatten()
    }

    /// A page of history.
    pub(super) async fn rows(
        &self,
        generation: u64,
        from: RowId,
        count: u16,
    ) -> Result<TermRows, RowsRefused> {
        let (reply, rows) = oneshot::channel();
        self.ask(Ask::Rows {
            generation,
            from,
            count,
            reply,
        });
        rows.await
            .unwrap_or_else(|_| Err(RowsRefused::Unavailable("the terminal ended".to_owned())))
    }

    /// The pixels of image `key`, while the terminal has it.
    pub(super) async fn image(&self, key: ImageKey) -> Option<TermPixels> {
        let (reply, pixels) = oneshot::channel();
        self.ask(Ask::Image { key, reply });
        pixels.await.ok().flatten()
    }

    /// Whether anyone watches: an engine nobody watches only keeps track.
    pub(super) fn watch(&self, watched: bool) {
        self.ask(Ask::Watch(watched));
    }
}

/// The way to an engine, handed to its thread.
struct Lane {
    term: TermId,
    inputs: mpsc::Receiver<Input>,
    questions: std::sync::mpsc::Receiver<Ask>,
    numbered: watch::Sender<u64>,
}

/// An engine, on its thread.
struct Slot {
    term: TermId,
    inputs: mpsc::Receiver<Input>,
    questions: std::sync::mpsc::Receiver<Ask>,
    numbered: watch::Sender<u64>,
    /// Made at the first size.
    engine: Option<Box<dyn VtEngine>>,
    watched: bool,
    fed_out: bool,
    asked_out: bool,
}

impl Slot {
    fn new(lane: Lane) -> Self {
        let Lane {
            term,
            inputs,
            questions,
            numbered,
        } = lane;
        Self {
            term,
            inputs,
            questions,
            numbered,
            engine: None,
            watched: false,
            fed_out: false,
            asked_out: false,
        }
    }

    /// One turn: what was asked, then some input. True if there was
    /// anything to do.
    fn turn(&mut self, engines: &Engines, images: &Images) -> bool {
        let mut busy = false;
        loop {
            match self.questions.try_recv() {
                Ok(ask) => {
                    busy = true;
                    self.answer(ask);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.asked_out = true;
                    break;
                }
            }
        }
        let mut budget = TURN_BYTES;
        while budget > 0 {
            match self.inputs.try_recv() {
                Ok(input) => {
                    busy = true;
                    budget = budget.saturating_sub(input.len().max(1));
                    self.take(input, engines);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.fed_out = true;
                    break;
                }
            }
        }
        if let Some(engine) = &mut self.engine {
            for (key, pixels) in engine.captured() {
                images.captured(self.term, key, pixels);
            }
            let now = engine.frame_no();
            self.numbered.send_if_modified(|was| {
                let moved = *was != now;
                *was = now;
                moved
            });
        }
        busy
    }

    fn answer(&mut self, ask: Ask) {
        match ask {
            Ask::Frame { sent, reply } => {
                let _ = reply.send(self.engine.as_mut().and_then(|e| e.frame_since(sent)));
            }
            Ask::Rows {
                generation,
                from,
                count,
                reply,
            } => {
                let rows = match self.engine.as_mut() {
                    Some(engine) => engine.rows(generation, from, count),
                    None => Err(RowsRefused::Unavailable(
                        "the terminal has not drawn anything yet".to_owned(),
                    )),
                };
                let _ = reply.send(rows);
            }
            Ask::Image { key, reply } => {
                let _ = reply.send(self.engine.as_mut().and_then(|e| e.image(key)));
            }
            Ask::Watch(watched) => {
                self.watched = watched;
                if let Some(engine) = self.engine.as_mut() {
                    engine.watch(watched);
                }
            }
        }
    }

    /// Output before the first size has no screen to go to and is dropped.
    fn take(&mut self, input: Input, engines: &Engines) {
        match (input, self.engine.as_mut()) {
            (Input::Resize(cols, rows), Some(engine)) => engine.resize(cols, rows),
            (Input::Resize(cols, rows), None) => {
                let mut engine = engines(self.term, cols, rows);
                engine.watch(self.watched);
                self.engine = Some(engine);
            }
            (Input::Feed(bytes), Some(engine)) => engine.feed(&bytes),
            (Input::Repaint(bytes), Some(engine)) => engine.repaint(&bytes),
            (Input::Feed(_) | Input::Repaint(_), None) => {}
            // Everything before it is in the engine: a frame asked for
            // from now on shows it.
            (Input::Finish(done), _) => {
                let _ = done.send(());
            }
        }
    }
}

/// A thread of the pool: turns over its engines until the pool and every
/// engine on it went.
fn work(inbox: &std::sync::mpsc::Receiver<Lane>, bell: &Bell, engines: &Engines, images: &Images) {
    let mut slots: Vec<Slot> = Vec::new();
    let mut open = true;
    loop {
        while open {
            match inbox.try_recv() {
                Ok(lane) => slots.push(Slot::new(lane)),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => open = false,
            }
        }
        let mut busy = false;
        for slot in &mut slots {
            busy |= slot.turn(engines, images);
        }
        slots.retain(|slot| !(slot.fed_out && slot.asked_out));
        if !open && slots.is_empty() {
            return;
        }
        if !busy {
            bell.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use testkit::FakeVtEngine;

    use super::*;

    fn pool(threads: usize) -> Pool {
        let engines: Engines =
            Arc::new(|term, cols, rows| Box::new(FakeVtEngine::new(term, cols, rows)));
        Pool::with_threads(threads, engines, Arc::default())
    }

    #[tokio::test]
    async fn an_engine_takes_in_its_input_and_answers() {
        let pool = pool(2);
        let (feed, engine) = pool.open(TermId(1));
        assert!(feed.put(Input::Resize(10, 2)).await);
        assert!(feed.put(Input::Feed(b"hello".to_vec())).await);
        engine.watch(true);
        let mut frames = engine.frames.clone();
        tokio::time::timeout(Duration::from_secs(5), frames.wait_for(|n| *n > 0))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            engine.frame_since(u64::MAX).await,
            Some(TermFrame::Snapshot(_))
        ));
    }

    /// One terminal flooding the thread it shares with another does not
    /// keep the other from being answered.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_flood_leaves_the_others_their_turn() {
        let pool = pool(1);
        let (flood, _flooded) = pool.open(TermId(1));
        let (feed, engine) = pool.open(TermId(2));
        assert!(flood.put(Input::Resize(80, 24)).await);
        let flooding = tokio::spawn(async move {
            let line = vec![b'x'; 4096];
            while flood.put(Input::Feed(line.clone())).await {}
        });
        assert!(feed.put(Input::Resize(10, 2)).await);
        assert!(feed.put(Input::Feed(b"hello".to_vec())).await);
        engine.watch(true);
        let mut frames = engine.frames.clone();
        tokio::time::timeout(Duration::from_secs(5), frames.wait_for(|n| *n > 0))
            .await
            .expect("taken in while the other floods")
            .unwrap();
        let answered = tokio::time::timeout(Duration::from_secs(5), engine.frame_since(u64::MAX))
            .await
            .expect("answered while the other floods");
        assert!(answered.is_some());
        assert!(!flooding.is_finished(), "the flood stopped");
        flooding.abort();
    }

    /// An engine let go is let go on its thread too, however its going
    /// and the thread's turns fall.
    #[tokio::test(flavor = "multi_thread")]
    async fn every_engine_let_go_is_gone() {
        let pool = pool(1);
        for i in 0..500 {
            let (feed, engine) = pool.open(TermId(i));
            let mut frames = engine.frames.clone();
            if i % 2 == 0 {
                assert!(feed.put(Input::Resize(4, 1)).await);
            }
            drop((feed, engine));
            tokio::time::timeout(Duration::from_secs(5), async {
                while frames.changed().await.is_ok() {}
            })
            .await
            .unwrap_or_else(|_| panic!("engine {i} was never let go"));
        }
    }

    /// A thread ends once the pool and its engines went.
    #[tokio::test]
    async fn threads_end_with_the_pool() {
        let pool = pool(1);
        let (feed, engine) = pool.open(TermId(1));
        let mut frames = engine.frames.clone();
        drop((pool, feed, engine));
        // The slot's sender of frame numbers goes with its thread.
        tokio::time::timeout(Duration::from_secs(5), frames.changed())
            .await
            .unwrap()
            .unwrap_err();
    }
}
