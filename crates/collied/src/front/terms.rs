//! Ch2 (design §5): the host's terminals, as the one VT state machine of
//! each sees them.
//!
//! - Every live terminal has one [`Screen`]: the runtime's attachment and
//!   an engine in the [VT pool](super::vt), watched or not, so its history
//!   is the engine's own from the start (hc's replay of what came before
//!   loses wraps and links). Every viewer shares it; while none does, the
//!   engine only keeps track.
//! - Each viewer sends frames as fast as its client takes them and at most
//!   [`FRAME_EVERY`]: it asks the engine for what brings the client from the
//!   frame it last sent to the screen now. A client that falls behind skips
//!   frames and gets the changes in one diff, or a snapshot; it never
//!   receives a frame it cannot apply.
//! - The terminal list follows the runtime's events from the start, which
//!   is also how screens come and go. A client that asked for the list
//!   hears every change.
//! - A screen is opened in a task of its own, outside every lock: one
//!   terminal slow to attach holds back no other, and whoever wants it
//!   meanwhile waits for that same opening. One that fails is tried again,
//!   ever more slowly, while its terminal lives.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use core_ports::{
    AttachEnd, AttachEvent, RunSpec, TermAttachment, TermEvent, TermEvents as _, TermInfo,
    TermState, TerminalRuntime, labels,
};
use core_schema::bulk::ImageRefused;
use core_schema::codec;
use core_schema::ids::{ImageKey, TermId};
use core_schema::term::{
    FRAME_PART, MAX_DIM, MAX_INPUT, RowId, RowsRefused, TermDown, TermEntry, TermFrame, TermRows,
    TermUp,
};
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;

use super::images::Images;
use super::vt::{Engine, Engines, Feed, Input, Pool};
use super::{Pipe, send};
use crate::daemon::log;

/// The fastest a viewer sends frames: 60 a second.
pub const FRAME_EVERY: Duration = Duration::from_micros(16_667);
/// The first and the longest wait before the runtime is tried again.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// What a terminal not reading its input holds before more is refused.
const CONTROLS: usize = 16;
/// The lines of hc's history a new engine starts from.
const SEED_LINES: u32 = 10_000;
/// What a viewer that has sent nothing yet asks for: a snapshot.
const NOTHING_SENT: u64 = u64::MAX;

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
    /// The data directory: terminals another one's labels claim are never
    /// listed or watched here.
    root: String,
    pool: Pool,
    images: Arc<Images>,
    /// The live terminals' screens, and those being opened. Never held
    /// across an await.
    screens: Mutex<BTreeMap<TermId, Slot>>,
    /// The terminals live, as the runtime last said.
    live: Mutex<BTreeSet<TermId>>,
    listed: watch::Sender<Listing>,
}

/// What an opening comes to, once it has.
type Opened = Option<Result<Arc<Screen>, String>>;

/// A terminal's screen, or its opening.
enum Slot {
    Ready(Arc<Screen>),
    Opening(watch::Receiver<Opened>),
}

impl<R> Terms<R>
where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    /// Serves `runtime`'s terminals, each rendered by an engine `engines`
    /// makes, but for those the labels of another data directory than
    /// `root` claim.
    pub fn start(runtime: R, engines: Engines, root: String) -> Self {
        let images = Arc::new(Images::default());
        let inner = Arc::new(Inner {
            runtime,
            root,
            pool: Pool::new(engines, images.clone()),
            images,
            screens: Mutex::new(BTreeMap::new()),
            live: Mutex::new(BTreeSet::new()),
            listed: watch::Sender::new(Listing::Starting),
        });
        tokio::spawn(follow_list(Arc::downgrade(&inner)));
        Self { inner }
    }

    /// A page of `term`'s history.
    pub(super) async fn rows(
        &self,
        term: TermId,
        generation: u64,
        from: RowId,
        count: u16,
    ) -> Result<TermRows, RowsRefused> {
        match self.inner.ready(term) {
            Some(screen) => screen.engine.rows(generation, from, count).await,
            None => Err(RowsRefused::Unavailable("no such live terminal".to_owned())),
        }
    }

    /// Image `key` as `term` draws it, as a PNG.
    ///
    /// # Errors
    /// It is gone, or too large to send.
    pub(super) async fn image(
        &self,
        term: TermId,
        key: ImageKey,
    ) -> Result<Arc<[u8]>, ImageRefused> {
        let screen = self.inner.ready(term);
        let read = async {
            match screen {
                Some(screen) => screen.engine.image(key).await,
                None => None,
            }
        };
        self.inner.images.png(term, key, read).await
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
                TermUp::Unlist => {
                    if let Some(listing) = listing.take() {
                        listing.abort();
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
                    Ok(()) => Ok(self.by_hand(id, (cwd, argv), (cols, rows), &tx).await),
                    Err(why) => Err(why),
                },
                TermUp::Attach { term, watch } => {
                    Ok(self.attach(&mut viewers, &tx, term, watch).await)
                }
                TermUp::Detach { term, watch } => {
                    if viewers.get(&term).is_some_and(|v| v.watch == watch)
                        && let Some(viewer) = viewers.remove(&term)
                    {
                        viewer.task.abort();
                    }
                    Ok(true)
                }
                TermUp::Input { term, watch, bytes } => {
                    if bytes.len() > MAX_INPUT {
                        Err(format!("{} bytes of input in one frame", bytes.len()))
                    } else {
                        Ok(control(&viewers, &tx, (term, watch), Control::Input(bytes)).await)
                    }
                }
                TermUp::Resize {
                    term,
                    watch,
                    cols,
                    rows,
                } => match size(cols, rows) {
                    Ok(()) => {
                        Ok(
                            control(&viewers, &tx, (term, watch), Control::Resize(cols, rows))
                                .await,
                        )
                    }
                    Err(why) => Err(why),
                },
                TermUp::Kill { id, term } => {
                    let result = self
                        .inner
                        .runtime
                        .kill(term)
                        .await
                        .map_err(|e| e.to_string());
                    Ok(send(&tx, &TermDown::Killed { id, result }).await)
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

    /// Runs what a client asked for by hand, tagged as this data
    /// directory's; false once the channel ended.
    async fn by_hand(
        &self,
        id: u32,
        (cwd, argv): (String, Vec<String>),
        (cols, rows): (u16, u16),
        tx: &mpsc::Sender<Vec<u8>>,
    ) -> bool {
        let spec = RunSpec {
            argv,
            cwd,
            env: BTreeMap::new(),
            labels: labels::by_hand(
                &self.inner.root,
                &labels::fresh_tag(crate::daemon::random()),
            ),
            cols,
            rows,
        };
        self.run(id, spec, tx).await
    }

    /// Attaches `term` for a client as watch `watch`, in place of the
    /// watch before; false once the channel ended.
    async fn attach(
        &self,
        viewers: &mut BTreeMap<TermId, Viewer>,
        tx: &mpsc::Sender<Vec<u8>>,
        term: TermId,
        watch: u64,
    ) -> bool {
        // The watch it replaces sends nothing more; what it queued
        // already, the client knows by its number.
        if let Some(old) = viewers.remove(&term) {
            old.task.abort();
        }
        match self.inner.screen(term).await {
            Ok(screen) => {
                let viewer = Viewer {
                    watch,
                    screen: Arc::downgrade(&screen),
                    task: tokio::spawn(view(screen, watch, tx.clone())).abort_handle(),
                };
                viewers.insert(term, viewer);
                true
            }
            Err(why) => send(tx, &TermDown::Detached { term, watch, why }).await,
        }
    }

    /// Tells a client the terminal list from now on.
    fn list(&self, tx: mpsc::Sender<Vec<u8>>) -> AbortHandle {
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
    fn slots(&self) -> std::sync::MutexGuard<'_, BTreeMap<TermId, Slot>> {
        self.screens.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `term`'s screen, if it is open.
    fn ready(&self, term: TermId) -> Option<Arc<Screen>> {
        match self.slots().get(&term) {
            Some(Slot::Ready(screen)) => Some(screen.clone()),
            _ => None,
        }
    }

    /// The screen of `term`, waiting for its opening if one is under way.
    /// One whose terminal can no longer be watched is not handed out: the
    /// terminal is attached afresh.
    async fn screen(self: &Arc<Self>, term: TermId) -> Result<Arc<Screen>, String> {
        let mut opening = {
            let mut screens = self.slots();
            match screens.get(&term) {
                Some(Slot::Ready(screen)) if screen.ended.borrow().is_none() => {
                    return Ok(screen.clone());
                }
                Some(Slot::Opening(opening)) => opening.clone(),
                _ => self.open(&mut screens, term, RETRY_FIRST),
            }
        };
        let opened = opening
            .wait_for(Option::is_some)
            .await
            .map_err(|_| "the host stopped".to_owned())?
            .clone();
        opened.unwrap_or_else(|| Err("it was not opened".to_owned()))
    }

    /// Opens `term`'s screen in a task of its own, in its slot meanwhile.
    /// It takes the slot only if that is still its own: a terminal no
    /// longer live, or opened afresh meanwhile, is not taken back. One
    /// that fails is tried again `retry` later while the terminal lives,
    /// each time twice as late, at most [`RETRY_MAX`].
    fn open(
        self: &Arc<Self>,
        screens: &mut BTreeMap<TermId, Slot>,
        term: TermId,
        retry: Duration,
    ) -> watch::Receiver<Opened> {
        let (tell, opening) = watch::channel(None);
        screens.insert(term, Slot::Opening(opening.clone()));
        let inner = self.clone();
        let mine = opening.clone();
        tokio::spawn(async move {
            let opened = inner.attach(term).await;
            let failed = opened.is_err();
            let current = {
                let mut screens = inner.slots();
                let current = matches!(
                    screens.get(&term),
                    Some(Slot::Opening(now)) if now.same_channel(&mine)
                );
                if current {
                    match &opened {
                        Ok(screen) => screens.insert(term, Slot::Ready(screen.clone())),
                        Err(_) => screens.remove(&term),
                    };
                }
                current
            };
            if let Err(why) = &opened {
                log(&format!("terminal {}: {why}", term.0));
            }
            let _ = tell.send(Some(if current {
                opened
            } else {
                Err("the terminal is gone".to_owned())
            }));
            if failed && current {
                let inner = Arc::downgrade(&inner);
                tokio::time::sleep(retry).await;
                if let Some(inner) = inner.upgrade() {
                    inner.again(term, (retry * 2).min(RETRY_MAX));
                }
            }
        });
        opening
    }

    /// Opens `term` again after it failed, if it is still live and no one
    /// opened it meanwhile.
    fn again(self: &Arc<Self>, term: TermId, retry: Duration) {
        let live = self
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&term);
        let mut screens = self.slots();
        if live && !screens.contains_key(&term) {
            self.open(&mut screens, term, retry);
        }
    }

    async fn attach(&self, term: TermId) -> Result<Arc<Screen>, String> {
        let attachment = self
            .runtime
            .attach(term, SEED_LINES)
            .await
            .map_err(|e| format!("it cannot be attached: {e}"))?;
        let (feed, engine) = self.pool.open(term);
        Ok(Arc::new(Screen::open(term, attachment, feed, engine)))
    }

    /// Keeps a screen, or its opening, for every live terminal and none
    /// for any other.
    fn keep_up(self: &Arc<Self>, live: BTreeSet<TermId>) {
        let mut screens = self.slots();
        screens.retain(|term, _| live.contains(term));
        for &term in &live {
            let open = match screens.get(&term) {
                Some(Slot::Ready(screen)) => screen.ended.borrow().is_none(),
                Some(Slot::Opening(_)) => true,
                None => false,
            };
            if !open {
                self.open(&mut screens, term, RETRY_FIRST);
            }
        }
        drop(screens);
        *self.live.lock().unwrap_or_else(PoisonError::into_inner) = live;
    }
}

/// Hands `control` to the terminal of watch `watch`, if that is its latest
/// and it still takes any; else tells the client the watch is over, so
/// what it typed is known not to have been taken. False once the channel
/// ended.
async fn control(
    viewers: &BTreeMap<TermId, Viewer>,
    tx: &mpsc::Sender<Vec<u8>>,
    (term, watch): (TermId, u64),
    control: Control,
) -> bool {
    let screen = viewers
        .get(&term)
        .filter(|v| v.watch == watch)
        .and_then(|v| v.screen.upgrade());
    let why = match screen {
        Some(screen) => match screen.control(control) {
            Ok(()) => return true,
            Err(Untaken::Busy) => return send(tx, &TermDown::Unsent { term, watch }).await,
            Err(Untaken::Ended(why)) => why,
        },
        None => "it is not attached".to_owned(),
    };
    send(tx, &TermDown::Detached { term, watch, why }).await
}

/// A terminal size a client may ask for.
fn size(cols: u16, rows: u16) -> Result<(), String> {
    if (1..=MAX_DIM).contains(&cols) && (1..=MAX_DIM).contains(&rows) {
        Ok(())
    } else {
        Err(format!("a terminal of {cols}x{rows}"))
    }
}

fn entry(info: &TermInfo, root: &str) -> TermEntry {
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
            TermState::Finished(exit) => Some(exit.describe()),
        },
        association: match labels::scope(root, &info.labels) {
            labels::Scope::Ours(association) => association,
            labels::Scope::Other | labels::Scope::Unowned => None,
        },
    }
}

/// Keeps the list up to the runtime's terminals for as long as anyone
/// serves them, trying the runtime again while it cannot be reached.
async fn follow_list<R>(inner: Weak<Inner<R>>)
where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    let mut retry = RETRY_FIRST;
    loop {
        let Some(terms) = inner.upgrade() else {
            return;
        };
        let listed = terms.listed.clone();
        let root = terms.root.clone();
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
                            known.insert(info.id, *info);
                        }
                        Ok(Some(TermEvent::Removed(id))) => {
                            known.remove(&id);
                        }
                        Ok(None) => break "the terminal runtime went away".to_owned(),
                        Err(e) => break e.to_string(),
                    }
                    // Another data directory's are not this host's to show.
                    let ours = || {
                        known
                            .values()
                            .filter(|t| labels::scope(&root, &t.labels) != labels::Scope::Other)
                    };
                    listed.send_replace(Listing::Known(ours().map(|t| entry(t, &root)).collect()));
                    let live = ours()
                        .filter(|t| matches!(t.state, TermState::Live))
                        .map(|t| t.id)
                        .collect();
                    let Some(terms) = inner.upgrade() else {
                        return;
                    };
                    terms.keep_up(live);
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

/// A client watching a terminal. The view task holds the screen, so a
/// terminal that ended goes once its viewers were told.
struct Viewer {
    watch: u64,
    screen: Weak<Screen>,
    task: AbortHandle,
}

/// Sends `screen`'s frames to a client as watch `watch` until the terminal
/// ends or the client's channel does. A terminal that ended has taken in
/// all it said before it reports so: its last frame goes first.
async fn view(screen: Arc<Screen>, watch: u64, tx: mpsc::Sender<Vec<u8>>) {
    let _watching = Watching::new(screen.clone());
    let (mut frames, mut ended) = (screen.engine.frames.clone(), screen.ended.clone());
    let mut sent = NOTHING_SENT;
    loop {
        let over = ended.borrow_and_update().clone();
        if let Some(why) = over {
            if let Some((_, messages)) = fitted(&screen, watch, sent).await {
                for message in messages {
                    if tx.send(message).await.is_err() {
                        return;
                    }
                }
            }
            let term = screen.term;
            send(&tx, &TermDown::Detached { term, watch, why }).await;
            return;
        }
        // Waiting for room lets changes pile up into one frame.
        let Ok(permit) = tx.reserve().await else {
            return;
        };
        frames.borrow_and_update();
        if let Some((frame_no, mut messages)) = fitted(&screen, watch, sent).await {
            sent = frame_no;
            if messages.len() == 1 {
                permit.send(messages.remove(0));
            } else {
                drop(permit);
                for message in messages {
                    if tx.send(message).await.is_err() {
                        return;
                    }
                }
            }
        }
        tokio::time::sleep(FRAME_EVERY).await;
        tokio::select! {
            changed = frames.changed() => if changed.is_err() { return },
            changed = ended.changed() => if changed.is_err() { return },
        }
    }
}

/// What brings a client from frame `sent` to the screen now, encoded for
/// watch `watch`, and the frame it is then at: a diff, or a snapshot in
/// place of one too large, in parts if it is too large itself.
async fn fitted(screen: &Screen, watch: u64, sent: u64) -> Option<(u64, Vec<Vec<u8>>)> {
    let snapshot = match screen.engine.frame_since(sent).await? {
        TermFrame::Snapshot(snapshot) => snapshot,
        TermFrame::Diff(diff) => {
            let frame_no = diff.frame_no;
            let frame = TermFrame::Diff(diff);
            let message = codec::encode(&TermDown::Frame { watch, frame });
            if message.len() <= FRAME_PART {
                return Some((frame_no, vec![message]));
            }
            match screen.engine.frame_since(NOTHING_SENT).await? {
                TermFrame::Snapshot(snapshot) => snapshot,
                _ => return None,
            }
        }
        // An engine makes whole snapshots; parts are made here.
        TermFrame::Lines(_) => return None,
    };
    let frame_no = snapshot.frame_no;
    let messages = snapshot
        .into_parts(FRAME_PART)
        .into_iter()
        .map(|frame| codec::encode(&TermDown::Frame { watch, frame }))
        .collect();
    Some((frame_no, messages))
}

/// One viewer's share in a screen being watched.
struct Watching(Arc<Screen>);

impl Watching {
    fn new(screen: Arc<Screen>) -> Self {
        let mut viewers = screen
            .viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *viewers += 1;
        if *viewers == 1 {
            screen.engine.watch(true);
        }
        drop(viewers);
        Self(screen)
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        // Told under the lock, so that the engine hears in order.
        let mut viewers = self
            .0
            .viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *viewers -= 1;
        if *viewers == 0 {
            self.0.engine.watch(false);
        }
    }
}

/// What a viewer asks of the attachment.
enum Control {
    Input(Vec<u8>),
    Resize(u16, u16),
}

/// Why a control was not taken.
enum Untaken {
    /// The terminal has not read what came before.
    Busy,
    /// It takes nothing more, and why.
    Ended(String),
}

/// A live terminal: its attachment, and its engine.
struct Screen {
    term: TermId,
    engine: Engine,
    viewers: Mutex<usize>,
    control: mpsc::Sender<Control>,
    /// Why the terminal can no longer be watched, once it cannot.
    ended: watch::Receiver<Option<String>>,
    pump: AbortHandle,
}

impl Screen {
    fn open<A: TermAttachment + 'static>(
        term: TermId,
        attachment: A,
        feed: Feed,
        engine: Engine,
    ) -> Self {
        let (end, ended) = watch::channel(None);
        let (control, controls) = mpsc::channel(CONTROLS);
        let pump = tokio::spawn(pump(attachment, feed, controls, end)).abort_handle();
        Self {
            term,
            engine,
            viewers: Mutex::new(0),
            control,
            ended,
            pump,
        }
    }

    /// Hands `control` to the attachment, if it has room for it.
    fn control(&self, control: Control) -> Result<(), Untaken> {
        if self.ended.borrow().is_none() {
            match self.control.try_send(control) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => return Err(Untaken::Busy),
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        Err(Untaken::Ended(
            self.ended
                .borrow()
                .clone()
                .unwrap_or_else(|| "the terminal ended".to_owned()),
        ))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Detaches; the engine goes with its feed and its asker.
        self.pump.abort();
    }
}

/// Carries the attachment: what the terminal says to the engine, read only
/// once the engine has room for it, and viewers' input and sizes to the
/// terminal.
async fn pump<A: TermAttachment>(
    mut attachment: A,
    feed: Feed,
    mut controls: mpsc::Receiver<Control>,
    end: watch::Sender<Option<String>>,
) {
    let mut viewed = true;
    let why = loop {
        tokio::select! {
            event = attachment.next() => {
                let input = match event {
                    Ok(Some(AttachEvent::Output(bytes))) => Input::Feed(bytes),
                    Ok(Some(AttachEvent::Repaint(bytes))) => Input::Repaint(bytes),
                    Ok(Some(AttachEvent::Resized { cols, rows })) => Input::Resize(cols, rows),
                    Ok(Some(AttachEvent::Ended(AttachEnd::Exited(exit)))) => {
                        break format!("the terminal ended: {}", exit.describe());
                    }
                    Ok(Some(AttachEvent::Ended(AttachEnd::Lost(why)))) => {
                        break format!("the terminal can no longer be watched: {why}");
                    }
                    Ok(None) => break "the terminal ended".to_owned(),
                    Err(e) => break format!("the terminal failed: {e}"),
                };
                if !feed.put(input).await {
                    return;
                }
            }
            control = controls.recv(), if viewed => {
                let done = match control {
                    Some(Control::Input(bytes)) => attachment.input(bytes).await,
                    Some(Control::Resize(cols, rows)) => attachment.resize(cols, rows).await,
                    // The screen went; it aborts this.
                    None => {
                        viewed = false;
                        continue;
                    }
                };
                if let Err(e) = done {
                    break format!("the terminal failed: {e}");
                }
            }
        }
    };
    // The end is told once the engine took in all that came before it, so
    // viewers send the last of it first.
    feed.finish().await;
    end.send_replace(Some(why));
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
        let terms = Terms::start(runtime.clone(), engines, "/r".to_owned());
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

    fn spec() -> RunSpec {
        RunSpec {
            argv: Vec::new(),
            cwd: "/".to_owned(),
            env: BTreeMap::new(),
            labels: BTreeMap::new(),
            cols: 20,
            rows: 4,
        }
    }

    fn engines() -> Engines {
        Arc::new(|term, cols, rows| Box::new(FakeVtEngine::new(term, cols, rows)))
    }

    #[tokio::test]
    async fn one_terminal_slow_to_attach_holds_back_no_other() {
        let runtime = FakeTerminalRuntime::default();
        let slow = runtime.run(spec()).await.unwrap().id;
        let quick = runtime.run(spec()).await.unwrap().id;
        let go = runtime.hold_attach(slow);
        let terms = Terms::start(runtime.clone(), engines(), "/r".to_owned());

        let waiting = |terms: &Terms<FakeTerminalRuntime>| {
            let inner = terms.inner.clone();
            tokio::spawn(async move { inner.screen(slow).await })
        };
        let (first, second) = (waiting(&terms), waiting(&terms));
        tokio::time::timeout(Duration::from_secs(2), terms.inner.screen(quick))
            .await
            .expect("a terminal waited on another's attach")
            .unwrap();
        assert!(!first.is_finished() && !second.is_finished());

        go.send(()).unwrap();
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "the terminal was attached twice"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_screen_that_failed_to_open_is_tried_again_while_its_terminal_lives() {
        let runtime = FakeTerminalRuntime::default();
        let term = runtime.run(spec()).await.unwrap().id;
        runtime.refuse_attach(term, 2);
        let terms = Terms::start(runtime.clone(), engines(), "/r".to_owned());
        let started = tokio::time::Instant::now();
        while terms.inner.ready(term).is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(started.elapsed() < Duration::from_secs(10), "never opened");
        }
        // Refused at once and a second later: open after 1 s and 2 s more.
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(3) && took < Duration::from_secs(4),
            "{took:?}"
        );
    }

    async fn next(rx: &mut mpsc::Receiver<Vec<u8>>) -> TermDown {
        let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("in time")
            .expect("a message");
        codec::decode(&frame).unwrap()
    }

    fn cursor(frame: &TermFrame) -> u16 {
        match frame {
            TermFrame::Snapshot(s) => s.cursor.col,
            TermFrame::Diff(d) => d.cursor.col,
            TermFrame::Lines(_) => panic!("a part of a small screen"),
        }
    }

    /// A program that writes its last and ends within a frame's wait:
    /// its last frame goes before the end, both of the watch.
    #[tokio::test]
    async fn the_last_output_comes_before_the_end() {
        let runtime = FakeTerminalRuntime::default();
        let term = runtime
            .run(RunSpec {
                argv: Vec::new(),
                cwd: "/".to_owned(),
                env: BTreeMap::new(),
                labels: BTreeMap::new(),
                cols: 20,
                rows: 4,
            })
            .await
            .unwrap()
            .id;
        let engines: Engines =
            Arc::new(|term, cols, rows| Box::new(FakeVtEngine::new(term, cols, rows)));
        let terms = Terms::start(runtime.clone(), engines, "/r".to_owned());
        let screen = terms.inner.screen(term).await.unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        runtime.emit(term, b"begin");
        let task = tokio::spawn(view(screen, 7, tx));
        loop {
            match next(&mut rx).await {
                TermDown::Frame { watch: 7, frame } if cursor(&frame) == 5 => break,
                TermDown::Frame { watch: 7, .. } => {}
                other => panic!("{other:?}"),
            }
        }
        runtime.emit(term, b"final");
        runtime.detach(term);
        let mut last = 5;
        loop {
            match next(&mut rx).await {
                TermDown::Frame { watch: 7, frame } => last = cursor(&frame),
                TermDown::Detached { watch: 7, .. } => break,
                other => panic!("{other:?}"),
            }
        }
        task.await.unwrap();
        assert_eq!(last, 10, "the end came before the last frame");
    }
}
