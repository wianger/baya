//! The desk's link to collied on this computer (round M, M5): the
//! lifecycle of sessions (create, import, resume, rename, delete) is
//! collied's, asked over its same-user endpoint. What the desk shows it
//! reads itself, so collied going away interrupts nothing but these.
//!
//! The link comes back by itself, sooner after a short break: a quarter
//! of a second at first, doubling to five, a little apart each time so two
//! desks do not knock together. Every ask is answered exactly once: by
//! collied, or as not sent (nothing was done), or as unknown (it went
//! after the ask left, so it may have been done).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use core_ports::{FrameSink as _, PortError, SplitDuplex as _};
use core_schema::codec;
use core_schema::control::{Control, Notice, Reply, Request};
use ipc_local::worker::Frames;
use tokio::sync::mpsc;

/// How long collied has to answer the Hello.
const HELLO_WAIT: Duration = Duration::from_secs(5);
const PAUSE_FIRST: Duration = Duration::from_millis(250);
const PAUSE_MOST: Duration = Duration::from_secs(5);

/// What the link tells the desk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Connected and greeted: the agents and aliases follow, then `Ready`.
    Up,
    /// Not connected, and why.
    Down(String),
    Agents(Vec<String>),
    Repos(Vec<String>),
    /// collied answers for every session now.
    Ready,
    /// What came of the shell collied opened for a session this desk
    /// created.
    Companion {
        session: core_schema::ids::SessionId,
        outcome: core_schema::control::ShellOutcome,
    },
    /// How seeing to the shells of a session this desk deleted, tried
    /// again by collied unasked, came out at last.
    ShellCleanup {
        session: core_schema::ids::SessionId,
        cleanup: core_schema::control::ShellCleanup,
    },
    /// collied's answer to the ask numbered `asked`.
    Replied {
        asked: u64,
        reply: Reply,
    },
    /// The ask never left: nothing was done.
    NotSent {
        asked: u64,
        why: String,
    },
    /// collied went after the ask left: it may have been done.
    Unknown {
        asked: u64,
        why: String,
    },
}

/// Asks collied; answers come as [`Heard`].
#[derive(Clone, Debug)]
pub struct Collied {
    asks: mpsc::UnboundedSender<(u64, Request)>,
}

impl Collied {
    /// Keeps a link to the collied serving the data whose run directory is
    /// `run`, telling `said` what happens. Must run inside a tokio runtime.
    pub fn spawn(run: PathBuf, said: impl Fn(Heard) + Send + Sync + 'static) -> Self {
        let (asks, rx) = mpsc::unbounded_channel();
        tokio::spawn(keep(run, rx, said));
        Self { asks }
    }

    /// Asks `request`, numbered `asked` by the desk.
    pub fn ask(&self, asked: u64, request: Request) {
        // A closed channel: the desk is closing.
        let _ = self.asks.send((asked, request));
    }
}

async fn keep(
    run: PathBuf,
    mut asks: mpsc::UnboundedReceiver<(u64, Request)>,
    said: impl Fn(Heard) + Send + Sync + 'static,
) {
    let endpoint = ipc_local::collied_endpoint(&run);
    let mut pause = PAUSE_FIRST;
    let mut was_down: Option<String> = None;
    loop {
        let why = match connect(&endpoint).await {
            Ok(stream) => {
                pause = PAUSE_FIRST;
                was_down = None;
                said(Heard::Up);
                match serve(stream, &mut asks, &said).await {
                    Some(why) => why,
                    // The desk is closing.
                    None => return,
                }
            }
            Err(why) => why,
        };
        if was_down.as_ref() != Some(&why) {
            said(Heard::Down(why.clone()));
            was_down = Some(why.clone());
        }
        // Down: asks are answered at once, and the link tried again.
        let wake = tokio::time::sleep(pause + jitter(pause));
        tokio::pin!(wake);
        loop {
            tokio::select! {
                () = &mut wake => break,
                ask = asks.recv() => {
                    let Some((asked, _)) = ask else { return };
                    said(Heard::NotSent { asked, why: why.clone() });
                }
            }
        }
        pause = (pause * 2).min(PAUSE_MOST);
    }
}

/// Up to a quarter of `pause`, from the clock's nanoseconds.
fn jitter(pause: Duration) -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    pause / 4 * (nanos % 1000) / 1000
}

async fn connect(endpoint: &str) -> Result<ipc_local::LocalStream, String> {
    let mut stream = ipc_local::connect(endpoint).await.map_err(|e| match e {
        PortError::NotFound | PortError::Closed => {
            "collied is not running on this computer (collie service start starts it)".to_owned()
        }
        e => format!("collied cannot be reached: {e}"),
    })?;
    match tokio::time::timeout(
        HELLO_WAIT,
        ipc_local::control_hello(&mut stream, env!("CARGO_PKG_VERSION")),
    )
    .await
    {
        Ok(Ok(())) => Ok(stream),
        Ok(Err(e)) => Err(format!("collied cannot be used: {e}")),
        Err(_) => Err("collied did not answer".to_owned()),
    }
}

/// Carries asks and answers until the link ends: why, or `None` when the
/// desk is closing. Asks in flight then are answered as unknown.
async fn serve(
    stream: ipc_local::LocalStream,
    asks: &mut mpsc::UnboundedReceiver<(u64, Request)>,
    said: &(impl Fn(Heard) + Send + Sync),
) -> Option<String> {
    let (mut sink, source) = stream.split();
    let mut frames = Frames::read(source);
    // The desk's number of each ask in flight, by the link's.
    let mut pending: BTreeMap<u32, u64> = BTreeMap::new();
    let mut next: u32 = 0;
    let why = loop {
        tokio::select! {
            ask = asks.recv() => {
                let (asked, body) = ask?;
                next = next.wrapping_add(1);
                pending.insert(next, asked);
                let frame = codec::encode(&Control::Request { id: next, body });
                if let Err(e) = sink.send(frame).await {
                    break format!("collied went away: {e}");
                }
            }
            frame = frames.recv() => {
                let frame = match frame {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break "collied stopped".to_owned(),
                    Err(e) => break format!("collied went away: {e}"),
                };
                match codec::decode::<Control>(&frame) {
                    Ok(Control::Reply { id, body }) => {
                        if let Some(asked) = pending.remove(&id) {
                            said(Heard::Replied { asked, reply: body });
                        }
                    }
                    Ok(Control::Notice(Notice::Agents(agents))) => said(Heard::Agents(agents)),
                    Ok(Control::Notice(Notice::Repos(repos))) => said(Heard::Repos(repos)),
                    Ok(Control::Notice(Notice::Ready)) => said(Heard::Ready),
                    Ok(Control::Notice(Notice::Companion { session, outcome })) => {
                        said(Heard::Companion { session, outcome });
                    }
                    Ok(Control::Notice(Notice::ShellCleanup { session, cleanup })) => {
                        said(Heard::ShellCleanup { session, cleanup });
                    }
                    // Nothing else is said to a local client.
                    Ok(_) => {}
                    Err(e) => break format!("collied said something unreadable: {e}"),
                }
            }
        }
    };
    for asked in pending.into_values() {
        said(Heard::Unknown {
            asked,
            why: why.clone(),
        });
    }
    Some(why)
}
