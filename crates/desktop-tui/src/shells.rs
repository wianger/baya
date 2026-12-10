//! The host's terminals for the shell pane (design §10): herdr's list,
//! followed, and one terminal attached at a time. The desktop runs the
//! terminal's VT engine in its own process, so cockpitd plays no part.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use core_ports::{AttachEvent, RunSpec, TermEvent, TermEvents as _, TermInfo, TerminalRuntime};
use core_schema::ids::TermId;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

/// The herdr core cockpitd uses: `[terminal] hc` in `<root>/cockpit.toml`,
/// else `hc` on `PATH`. The rest of the file is cockpitd's, which checks it.
///
/// # Errors
/// The file is unreadable or not TOML, or `hc` is not a path.
pub fn hc(root: &Path) -> Result<PathBuf, String> {
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        terminal: Terminal,
    }
    #[derive(serde::Deserialize)]
    struct Terminal {
        #[serde(default = "bare")]
        hc: PathBuf,
    }
    impl Default for Terminal {
        fn default() -> Self {
            Self { hc: bare() }
        }
    }
    fn bare() -> PathBuf {
        PathBuf::from("hc")
    }
    let path = root.join("cockpit.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(bare()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    toml::from_str::<File>(&text)
        .map(|file| file.terminal.hc)
        .map_err(|e| format!("{}: {e}", path.display()))
}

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
    /// The attached terminal's output.
    Output(TermId, Vec<u8>),
    /// The attached terminal has this size now.
    Resized {
        term: TermId,
        cols: u16,
        rows: u16,
    },
    /// The attached terminal can no longer be watched.
    Detached {
        term: TermId,
        why: String,
    },
    /// A terminal the desktop started.
    Started(TermInfo),
    Failed(String),
}

enum Control {
    Input(Vec<u8>),
    Resize(u16, u16),
}

struct Attached {
    term: TermId,
    control: mpsc::UnboundedSender<Control>,
    pump: AbortHandle,
}

/// The terminals; dropping it stops following them and detaches.
pub struct Shells<R> {
    runtime: Arc<R>,
    news: mpsc::UnboundedSender<News>,
    follow: AbortHandle,
    attached: Option<Attached>,
}

impl<R> std::fmt::Debug for Shells<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shells")
            .field("attached", &self.attached.as_ref().map(|a| a.term))
            .finish_non_exhaustive()
    }
}

impl<R> Drop for Shells<R> {
    fn drop(&mut self) {
        self.follow.abort();
        if let Some(attached) = self.attached.take() {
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
            attached: None,
        }
    }

    /// The terminal attached, if any.
    #[must_use]
    pub fn attached(&self) -> Option<TermId> {
        self.attached.as_ref().map(|a| a.term)
    }

    /// Watches `term`, letting go of the one watched before.
    pub fn attach(&mut self, term: TermId) {
        self.detach();
        let (control, controls) = mpsc::unbounded_channel();
        let runtime = self.runtime.clone();
        let news = self.news.clone();
        let pump = tokio::spawn(async move {
            let why = match runtime.attach(term).await {
                Ok(attachment) => pump(term, attachment, controls, &news).await,
                Err(e) => format!("cannot attach: {e}"),
            };
            let _ = news.send(News::Detached { term, why });
        })
        .abort_handle();
        self.attached = Some(Attached {
            term,
            control,
            pump,
        });
    }

    pub fn detach(&mut self) {
        if let Some(attached) = self.attached.take() {
            attached.pump.abort();
        }
    }

    /// Types `bytes` into the attached terminal.
    pub fn input(&self, bytes: Vec<u8>) {
        if let Some(attached) = &self.attached {
            let _ = attached.control.send(Control::Input(bytes));
        }
    }

    /// Gives the attached terminal this size.
    pub fn resize(&self, cols: u16, rows: u16) {
        if let Some(attached) = &self.attached {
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
    mut attachment: A,
    mut controls: mpsc::UnboundedReceiver<Control>,
    news: &mpsc::UnboundedSender<News>,
) -> String {
    loop {
        tokio::select! {
            event = attachment.next() => match event {
                Ok(Some(AttachEvent::Output(bytes))) => {
                    let _ = news.send(News::Output(term, bytes));
                }
                Ok(Some(AttachEvent::Resized { cols, rows })) => {
                    let _ = news.send(News::Resized { term, cols, rows });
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
                        let _ = news.send(News::Changed(info));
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
