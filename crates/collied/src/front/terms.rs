//! Ch2 (design §5): the host's terminals, as the one VT state machine of
//! each sees them.
//!
//! - A terminal anyone watches has one [`Screen`]: the runtime's attachment
//!   and an engine on a thread of its own (engines are not `Send`). Every
//!   viewer shares it; it goes when the last viewer does.
//! - Each viewer sends frames as fast as its client takes them and at most
//!   [`FRAME_EVERY`]: it asks the engine for what brings the client from the
//!   frame it last sent to the screen now. A client that falls behind skips
//!   frames and gets the changes in one diff, or a snapshot; it never
//!   receives a frame it cannot apply.
//! - The terminal list follows the runtime's events, from the first time a
//!   client asks for it: a host nobody asks never reaches its runtime. A
//!   client that asked hears every change.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use core_ports::{
    AttachEvent, RunSpec, TermAttachment, TermEvent, TermEvents as _, TermInfo, TermState,
    TerminalRuntime, VtEngine,
};
use core_schema::codec;
use core_schema::ids::TermId;
use core_schema::term::{MAX_DIM, MAX_INPUT, TermDown, TermEntry, TermFrame, TermUp};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;

use super::{Pipe, send};
use crate::daemon::log;

/// The fastest a viewer sends frames: 60 a second.
pub const FRAME_EVERY: Duration = Duration::from_micros(16_667);
/// The first and the longest wait before the runtime is tried again.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// The lines of hc's history a new engine starts from.
const SEED_LINES: u32 = 10_000;
/// What a viewer that has sent nothing yet asks for: a snapshot.
const NOTHING_SENT: u64 = u64::MAX;

/// Makes the engine of a terminal at its first size.
pub type Engines = Arc<dyn Fn(TermId, u16, u16) -> Box<dyn VtEngine> + Send + Sync>;

/// What the host knows of its terminals.
#[derive(Clone, Debug)]
enum Listing {
    Starting,
    Known(Vec<TermEntry>),
    Unavailable(String),
}

/// The host's terminals, served to every client.
pub struct Terms<R: TerminalRuntime> {
    inner: Arc<Inner<R>>,
}

impl<R: TerminalRuntime> std::fmt::Debug for Terms<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terms").finish_non_exhaustive()
    }
}

impl<R: TerminalRuntime> Clone for Terms<R> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

struct Inner<R: TerminalRuntime> {
    runtime: R,
    engines: Engines,
    screens: tokio::sync::Mutex<BTreeMap<TermId, Weak<Screen>>>,
    listed: watch::Sender<Listing>,
    /// The list is followed.
    following: std::sync::atomic::AtomicBool,
}

impl<R> Terms<R>
where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    /// Serves `runtime`'s terminals, each rendered by an engine `engines`
    /// makes.
    pub fn start(runtime: R, engines: Engines) -> Self {
        let inner = Arc::new(Inner {
            runtime,
            engines,
            screens: tokio::sync::Mutex::new(BTreeMap::new()),
            listed: watch::Sender::new(Listing::Starting),
            following: std::sync::atomic::AtomicBool::new(false),
        });
        Self { inner }
    }

    /// Serves a client's Ch2 until it ends.
    ///
    /// # Errors
    /// The client broke the protocol.
    pub(super) async fn serve(&self, mut pipe: Pipe) -> Result<(), String> {
        let tx = pipe.tx.clone();
        let mut viewers: BTreeMap<TermId, Viewer> = BTreeMap::new();
        let mut listing: Option<AbortHandle> = None;
        let ended = loop {
            let up = match pipe.recv::<TermUp>().await {
                Ok(Some(up)) => up,
                Ok(None) => break Ok(()),
                Err(why) => break Err(why),
            };
            viewers.retain(|_, v| !v.task.is_finished());
            let served = match up {
                TermUp::List => {
                    if listing.is_none() {
                        listing = Some(self.list(tx.clone()));
                    }
                    Ok(true)
                }
                TermUp::Run {
                    id,
                    cwd,
                    argv,
                    cols,
                    rows,
                } => match size(cols, rows) {
                    Ok(()) => {
                        let spec = RunSpec {
                            argv,
                            cwd,
                            env: BTreeMap::new(),
                            labels: BTreeMap::new(),
                            cols,
                            rows,
                        };
                        Ok(self.run(id, spec, &tx).await)
                    }
                    Err(why) => Err(why),
                },
                TermUp::Attach { term } => match self.inner.screen(term).await {
                    Ok(screen) => {
                        let viewer = Viewer {
                            screen: Arc::downgrade(&screen),
                            task: tokio::spawn(view(screen, tx.clone())).abort_handle(),
                        };
                        if let Some(old) = viewers.insert(term, viewer) {
                            old.task.abort();
                        }
                        Ok(true)
                    }
                    Err(why) => Ok(send(&tx, &TermDown::Detached { term, why }).await),
                },
                TermUp::Detach { term } => {
                    if let Some(viewer) = viewers.remove(&term) {
                        viewer.task.abort();
                    }
                    Ok(true)
                }
                TermUp::Input { term, bytes } => {
                    if bytes.len() > MAX_INPUT {
                        Err(format!("{} bytes of input in one frame", bytes.len()))
                    } else {
                        Ok(match viewers.get(&term).and_then(|v| v.screen.upgrade()) {
                            Some(screen) => screen.control(Control::Input(bytes)),
                            None => not_attached(&tx, term).await,
                        })
                    }
                }
                TermUp::Resize { term, cols, rows } => match size(cols, rows) {
                    Ok(()) => Ok(match viewers.get(&term).and_then(|v| v.screen.upgrade()) {
                        Some(screen) => screen.control(Control::Resize(cols, rows)),
                        None => not_attached(&tx, term).await,
                    }),
                    Err(why) => Err(why),
                },
                TermUp::Kill { term } => {
                    if let Err(e) = self.inner.runtime.kill(term).await {
                        log(&format!("killing terminal {}: {e}", term.0));
                    }
                    Ok(true)
                }
            };
            match served {
                Ok(true) => {}
                Ok(false) => break Ok(()),
                Err(why) => break Err(why),
            }
        };
        for viewer in viewers.into_values() {
            viewer.task.abort();
        }
        if let Some(listing) = listing {
            listing.abort();
        }
        ended
    }

    /// Tells a client the terminal list from now on, following the
    /// runtime's list from the first time anyone asks.
    fn list(&self, tx: mpsc::Sender<Vec<u8>>) -> AbortHandle {
        if !self
            .inner
            .following
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            tokio::spawn(follow_list(Arc::downgrade(&self.inner)));
        }
        let rx = self.inner.listed.subscribe();
        tokio::spawn(tell_list(rx, tx)).abort_handle()
    }

    /// Starts a terminal and tells the client how it went: false once the
    /// channel ended.
    async fn run(&self, id: u32, spec: RunSpec, tx: &mpsc::Sender<Vec<u8>>) -> bool {
        let result = self
            .inner
            .runtime
            .run(spec)
            .await
            .map(|info| info.id)
            .map_err(|e| e.to_string());
        send(tx, &TermDown::Ran { id, result }).await
    }
}

impl<R> Inner<R>
where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
{
    /// The screen of `term`, shared with whoever watches it already.
    async fn screen(&self, term: TermId) -> Result<Arc<Screen>, String> {
        let mut screens = self.screens.lock().await;
        screens.retain(|_, s| s.strong_count() > 0);
        // A screen whose terminal can no longer be watched is not shared:
        // the terminal is attached afresh.
        if let Some(screen) = screens.get(&term).and_then(Weak::upgrade)
            && screen.ended.borrow().is_none()
        {
            return Ok(screen);
        }
        let attachment = self
            .runtime
            .attach(term, SEED_LINES)
            .await
            .map_err(|e| format!("it cannot be attached: {e}"))?;
        let screen = Arc::new(Screen::open(term, attachment, self.engines.clone()));
        screens.insert(term, Arc::downgrade(&screen));
        Ok(screen)
    }
}

async fn not_attached(tx: &mpsc::Sender<Vec<u8>>, term: TermId) -> bool {
    let why = "it is not attached".to_owned();
    send(tx, &TermDown::Detached { term, why }).await
}

/// A terminal size a client may ask for.
fn size(cols: u16, rows: u16) -> Result<(), String> {
    if (1..=MAX_DIM).contains(&cols) && (1..=MAX_DIM).contains(&rows) {
        Ok(())
    } else {
        Err(format!("a terminal of {cols}x{rows}"))
    }
}

fn entry(info: &TermInfo) -> TermEntry {
    TermEntry {
        id: info.id,
        name: info.name.clone(),
        argv: info.argv.clone(),
        cwd: info.cwd.clone(),
        title: info.title.clone(),
        cols: info.cols,
        rows: info.rows,
        status: info.status.clone(),
        ended: match &info.state {
            TermState::Live => None,
            TermState::Finished(exit) => Some(match (exit.code, exit.signal) {
                (Some(code), _) => format!("{} ({code})", exit.reason),
                (None, Some(signal)) => format!("{} (signal {signal})", exit.reason),
                (None, None) => exit.reason.clone(),
            }),
        },
    }
}

/// Keeps the list up to the runtime's terminals for as long as anyone
/// serves them, trying the runtime again while it cannot be reached.
async fn follow_list<R: TerminalRuntime>(inner: Weak<Inner<R>>)
where
    R::Events: 'static,
{
    let mut retry = RETRY_FIRST;
    loop {
        let Some(terms) = inner.upgrade() else {
            return;
        };
        let listed = terms.listed.clone();
        let events = terms.runtime.events().await;
        drop(terms);
        let why = match events {
            Ok(mut events) => {
                retry = RETRY_FIRST;
                let mut known: BTreeMap<TermId, TermInfo> = BTreeMap::new();
                loop {
                    match events.next().await {
                        Ok(Some(TermEvent::Reset(all))) => {
                            known = all.into_iter().map(|t| (t.id, t)).collect();
                        }
                        Ok(Some(TermEvent::Upsert(info))) => {
                            known.insert(info.id, info);
                        }
                        Ok(Some(TermEvent::Removed(id))) => {
                            known.remove(&id);
                        }
                        Ok(None) => break "the terminal runtime went away".to_owned(),
                        Err(e) => break e.to_string(),
                    }
                    listed.send_replace(Listing::Known(known.values().map(entry).collect()));
                }
            }
            Err(e) => e.to_string(),
        };
        log(&format!("terminals unavailable: {why}"));
        listed.send_replace(Listing::Unavailable(why));
        tokio::time::sleep(retry).await;
        retry = (retry * 2).min(RETRY_MAX);
    }
}

/// Tells a client the terminal list, now and on every change.
async fn tell_list(mut listing: watch::Receiver<Listing>, tx: mpsc::Sender<Vec<u8>>) {
    loop {
        let now = listing.borrow_and_update().clone();
        let down = match now {
            Listing::Starting => None,
            Listing::Known(terms) => Some(TermDown::Terms(terms)),
            Listing::Unavailable(why) => Some(TermDown::Unavailable { why }),
        };
        if let Some(down) = down
            && !send(&tx, &down).await
        {
            return;
        }
        if listing.changed().await.is_err() {
            return;
        }
    }
}

/// One client's view of a screen.
/// A client watching a terminal. The view task holds the screen: once it
/// ends (the terminal did), nothing keeps the screen or its thread alive.
struct Viewer {
    screen: Weak<Screen>,
    task: AbortHandle,
}

/// Sends `screen`'s frames to a client until the terminal ends or the
/// client's channel does.
async fn view(screen: Arc<Screen>, tx: mpsc::Sender<Vec<u8>>) {
    let (mut frames, mut ended) = (screen.frames.clone(), screen.ended.clone());
    let mut sent = NOTHING_SENT;
    loop {
        let over = ended.borrow_and_update().clone();
        if let Some(why) = over {
            let term = screen.term;
            send(&tx, &TermDown::Detached { term, why }).await;
            return;
        }
        // Waiting for room lets changes pile up into one frame.
        let Ok(permit) = tx.reserve().await else {
            return;
        };
        frames.borrow_and_update();
        if let Some(frame) = screen.frame_since(sent).await {
            sent = match &frame {
                TermFrame::Snapshot(s) => s.frame_no,
                TermFrame::Diff(d) => d.frame_no,
            };
            permit.send(codec::encode(&TermDown::Frame(frame)));
        }
        tokio::time::sleep(FRAME_EVERY).await;
        tokio::select! {
            changed = frames.changed() => if changed.is_err() { return },
            changed = ended.changed() => if changed.is_err() { return },
        }
    }
}

/// What a viewer asks of the attachment.
enum Control {
    Input(Vec<u8>),
    Resize(u16, u16),
}

/// What the engine's thread is asked.
enum Op {
    Resize(u16, u16),
    Feed(Vec<u8>),
    Repaint(Vec<u8>),
    Frame {
        sent: u64,
        reply: oneshot::Sender<Option<TermFrame>>,
    },
}

/// A watched terminal: its attachment, and its engine on its own thread.
struct Screen {
    term: TermId,
    ops: std::sync::mpsc::Sender<Op>,
    control: mpsc::UnboundedSender<Control>,
    /// The engine's frame number.
    frames: watch::Receiver<u64>,
    /// Why the terminal can no longer be watched, once it cannot.
    ended: watch::Receiver<Option<String>>,
    pump: AbortHandle,
}

impl Screen {
    fn open<A: TermAttachment + 'static>(term: TermId, attachment: A, engines: Engines) -> Self {
        let (ops, inbox) = std::sync::mpsc::channel();
        let (numbered, frames) = watch::channel(0);
        let (end, ended) = watch::channel(None);
        std::thread::Builder::new()
            .name(format!("vt-{}", term.0))
            .spawn(move || render(term, &inbox, &engines, &numbered))
            .expect("the OS starts a thread");
        let (control, controls) = mpsc::unbounded_channel();
        let pump = tokio::spawn(pump(attachment, ops.clone(), controls, end)).abort_handle();
        Self {
            term,
            ops,
            control,
            frames,
            ended,
            pump,
        }
    }

    /// Hands `control` to the attachment. True: a terminal that ended
    /// tells its viewers so itself.
    fn control(&self, control: Control) -> bool {
        // Closed only once the pump ended, which `ended` reports.
        let _ = self.control.send(control);
        true
    }

    async fn frame_since(&self, sent: u64) -> Option<TermFrame> {
        let (reply, frame) = oneshot::channel();
        self.ops.send(Op::Frame { sent, reply }).ok()?;
        frame.await.ok().flatten()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Detaches; the engine's thread ends with its last sender.
        self.pump.abort();
    }
}

/// Carries the attachment: output and sizes to the engine, viewers'
/// input and sizes to the terminal.
async fn pump<A: TermAttachment>(
    mut attachment: A,
    ops: std::sync::mpsc::Sender<Op>,
    mut controls: mpsc::UnboundedReceiver<Control>,
    end: watch::Sender<Option<String>>,
) {
    let why = loop {
        tokio::select! {
            event = attachment.next() => match event {
                Ok(Some(AttachEvent::Output(bytes))) => {
                    let _ = ops.send(Op::Feed(bytes));
                }
                Ok(Some(AttachEvent::Repaint(bytes))) => {
                    let _ = ops.send(Op::Repaint(bytes));
                }
                Ok(Some(AttachEvent::Resized { cols, rows })) => {
                    let _ = ops.send(Op::Resize(cols, rows));
                }
                Ok(None) => break "the terminal ended".to_owned(),
                Err(e) => break format!("the terminal failed: {e}"),
            },
            control = controls.recv() => {
                let done = match control {
                    Some(Control::Input(bytes)) => attachment.input(bytes).await,
                    Some(Control::Resize(cols, rows)) => attachment.resize(cols, rows).await,
                    // Every viewer let go.
                    None => return,
                };
                if let Err(e) = done {
                    break format!("the terminal failed: {e}");
                }
            }
        }
    };
    end.send_replace(Some(why));
}

/// The engine's thread: what the attachment says goes in, frames come out.
/// Output before the first size has no screen to go to and is dropped.
fn render(
    term: TermId,
    inbox: &std::sync::mpsc::Receiver<Op>,
    engines: &Engines,
    numbered: &watch::Sender<u64>,
) {
    let mut engine: Option<Box<dyn VtEngine>> = None;
    for op in inbox {
        match op {
            Op::Resize(cols, rows) => match engine.as_mut() {
                Some(engine) => engine.resize(cols, rows),
                None => engine = Some(engines(term, cols, rows)),
            },
            Op::Feed(bytes) => {
                if let Some(engine) = engine.as_mut() {
                    engine.feed(&bytes);
                }
            }
            Op::Repaint(bytes) => {
                if let Some(engine) = engine.as_mut() {
                    engine.repaint(&bytes);
                }
            }
            Op::Frame { sent, reply } => {
                let _ = reply.send(engine.as_mut().and_then(|e| e.frame_since(sent)));
                continue;
            }
        }
        if let Some(engine) = &engine {
            numbered.send_replace(engine.frame_no());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use core_ports::RunSpec;
    use testkit::{FakeTerminalRuntime, FakeVtEngine};

    use super::*;

    #[tokio::test]
    async fn a_screen_that_ended_is_not_handed_out_again() {
        let runtime = FakeTerminalRuntime::default();
        let term = runtime
            .run(RunSpec {
                argv: vec!["sh".to_owned()],
                cwd: "/".to_owned(),
                env: BTreeMap::new(),
                labels: BTreeMap::new(),
                cols: 20,
                rows: 5,
            })
            .await
            .unwrap()
            .id;
        let engines: Engines =
            Arc::new(|term, cols, rows| Box::new(FakeVtEngine::new(term, cols, rows)));
        let terms = Terms::start(runtime.clone(), engines);
        let first = terms.inner.screen(term).await.unwrap();

        // Its attachment ends while the terminal runs on.
        runtime.detach(term);
        let mut ended = first.ended.clone();
        tokio::time::timeout(Duration::from_secs(5), ended.wait_for(Option::is_some))
            .await
            .unwrap()
            .unwrap();

        // Whoever attaches next gets the terminal attached afresh.
        let again = terms.inner.screen(term).await.unwrap();
        assert!(!Arc::ptr_eq(&first, &again));
        assert!(again.ended.borrow().is_none());
    }
}
