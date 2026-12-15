//! The host's terminals for the desk's panes (design §10): herdr's list,
//! followed, and each terminal a pane shows attached. The desktop runs the
//! terminal's VT engine in its own process, so collied plays no part.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use core_ports::{AttachEvent, RunSpec, TermEvent, TermEvents as _, TermInfo, TerminalRuntime};
use core_schema::ids::TermId;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// The herdr core collied uses: `[terminal] hc` in `<root>/collie.toml`,
/// else `hc` on `PATH`.
///
/// # Errors
/// The file is unreadable or invalid.
pub fn hc(root: &Path) -> Result<PathBuf, String> {
    collie_config::Config::load(root)
        .map(|config| config.terminal.hc)
        .map_err(|e| e.to_string())
}

/// The most bytes of the attached terminal's output on their way to the
/// screen: past it, the terminal is read no further until the screen took
/// some in, and hc holds the rest back.
const OUTPUT_BUDGET: usize = 4 << 20;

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
    /// An attached terminal's output, through its attachment `.1`.
    Output(TermId, u64, Output),
    /// Output that draws its whole screen again.
    Repaint(TermId, u64, Output),
    /// An attached terminal has this size now.
    Resized {
        term: TermId,
        attach: u64,
        cols: u16,
        rows: u16,
    },
    /// An attached terminal can no longer be watched through `attach`.
    Detached {
        term: TermId,
        attach: u64,
        why: String,
    },
    /// A terminal the desktop started.
    Started(TermInfo),
    Failed(String),
}

/// Output on its way to the screen, holding its share of
/// [`OUTPUT_BUDGET`] until dropped: once taken in.
#[derive(Debug)]
pub struct Output {
    pub bytes: Vec<u8>,
    _held: tokio::sync::OwnedSemaphorePermit,
}

enum Control {
    Input(Vec<u8>),
    Resize(u16, u16),
}

struct Attached {
    attach: u64,
    control: mpsc::UnboundedSender<Control>,
    pump: AbortHandle,
}

/// The terminals; dropping it stops following them and detaches.
pub struct Shells<R> {
    runtime: Arc<R>,
    news: mpsc::UnboundedSender<News>,
    follow: AbortHandle,
    attached: BTreeMap<TermId, Attached>,
}

impl<R> std::fmt::Debug for Shells<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shells")
            .field("attached", &self.attached.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl<R> Drop for Shells<R> {
    fn drop(&mut self) {
        self.follow.abort();
        for attached in self.attached.values() {
            attached.pump.abort();
        }
    }
}

impl<R> Shells<R>
where
    R: TerminalRuntime + 'static,
    R::Attachment: 'static,
    R::Events: 'static,
{
    /// Starts following `runtime`'s terminals; news goes to `news`.
    #[must_use]
    pub fn start(runtime: R, news: mpsc::UnboundedSender<News>) -> Self {
        let runtime = Arc::new(runtime);
        let follow = tokio::spawn(follow(runtime.clone(), news.clone())).abort_handle();
        Self {
            runtime,
            news,
            follow,
            attached: BTreeMap::new(),
        }
    }

    /// The terminals attached, each with its attachment.
    #[must_use]
    pub fn attached(&self) -> BTreeMap<TermId, u64> {
        self.attached.iter().map(|(t, a)| (*t, a.attach)).collect()
    }

    /// Watches `term` through attachment `attach`, letting go of the
    /// attachment it had.
    pub fn attach(&mut self, term: TermId, attach: u64) {
        self.detach(term);
        let (control, controls) = mpsc::unbounded_channel();
        let runtime = self.runtime.clone();
        let news = self.news.clone();
        let pump = tokio::spawn(async move {
            let why = match runtime.attach(term, 0).await {
                Ok(attachment) => pump(term, attach, attachment, controls, &news).await,
                Err(e) => format!("cannot attach: {e}"),
            };
            let _ = news.send(News::Detached { term, attach, why });
        })
        .abort_handle();
        self.attached.insert(
            term,
            Attached {
                attach,
                control,
                pump,
            },
        );
    }

    pub fn detach(&mut self, term: TermId) {
        if let Some(attached) = self.attached.remove(&term) {
            attached.pump.abort();
        }
    }

    /// Types `bytes` into `term`, if attached.
    pub fn input(&self, term: TermId, bytes: Vec<u8>) {
        if let Some(attached) = self.attached.get(&term) {
            let _ = attached.control.send(Control::Input(bytes));
        }
    }

    /// Gives `term` this size, if attached.
    pub fn resize(&self, term: TermId, cols: u16, rows: u16) {
        if let Some(attached) = self.attached.get(&term) {
            let _ = attached.control.send(Control::Resize(cols, rows));
        }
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

/// Carries one attachment until it ends; why it ended.
async fn pump<A: core_ports::TermAttachment>(
    term: TermId,
    attach: u64,
    mut attachment: A,
    mut controls: mpsc::UnboundedReceiver<Control>,
    news: &mpsc::UnboundedSender<News>,
) -> String {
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
        tokio::select! {
            held = room, if waiting.is_some() => {
                let (repaint, bytes) = waiting.take().expect("waiting");
                let output = Output { bytes, _held: held.expect("never closed") };
                let _ = news.send(if repaint {
                    News::Repaint(term, attach, output)
                } else {
                    News::Output(term, attach, output)
                });
            }
            event = attachment.next(), if waiting.is_none() => match event {
                Ok(Some(AttachEvent::Output(bytes))) => waiting = Some((false, bytes)),
                Ok(Some(AttachEvent::Repaint(bytes))) => waiting = Some((true, bytes)),
                Ok(Some(AttachEvent::Resized { cols, rows })) => {
                    let _ = news.send(News::Resized { term, attach, cols, rows });
                }
                Ok(None) => return "the terminal ended".to_owned(),
                Err(e) => return format!("the terminal failed: {e}"),
            },
            control = controls.recv() => {
                let done = match control {
                    Some(Control::Input(bytes)) => attachment.input(bytes).await,
                    Some(Control::Resize(cols, rows)) => attachment.resize(cols, rows).await,
                    None => return "detached".to_owned(),
                };
                if let Err(e) = done {
                    return format!("the terminal failed: {e}");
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
