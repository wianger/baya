//! `cockpit-desktop --root <data dir>`: the host's sessions in the
//! terminal, read and driven without cockpitd (design §10).

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use base64::Engine as _;
use core_schema::event::{Block, BlockContent, Decision};
use core_schema::ids::{BlockId, DeviceId, PromptId, SessionId, UnixMillis};
use core_schema::worker::WorkerRequest;
use desktop_tui::feed::{self, Feed, Update};
use desktop_tui::model::{Desk, Effect};
use desktop_tui::view;
use ipc_local::LocalIpc;
use ipc_local::worker::Link;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::{execute, terminal};
use store_sqlite::StoreRoot;
use tokio::sync::mpsc;

const USAGE: &str = "usage: cockpit-desktop --root <data dir>";

#[expect(clippy::print_stderr, reason = "said once the terminal is restored")]
fn fail(message: &str) -> ExitCode {
    eprintln!("cockpit-desktop: {message}");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [flag, root] = args.as_slice() else {
        return fail(USAGE);
    };
    if flag != "--root" {
        return fail(USAGE);
    }
    let root = PathBuf::from(root);
    let host = match StoreRoot::new(&root).host() {
        Ok(host) => host,
        Err(e) => return fail(&e.to_string()),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(&e.to_string()),
    };
    let mut terminal = ratatui::init();
    let enhanced = terminal::supports_keyboard_enhancement().unwrap_or(false);
    let mut out = std::io::stdout();
    let _ = execute!(out, EnableBracketedPaste);
    if enhanced {
        let _ = execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
    }
    let result = runtime.block_on(run(&mut terminal, root, host));
    if enhanced {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(out, DisableBracketedPaste);
    ratatui::restore();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}

fn now() -> UnixMillis {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    UnixMillis(u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// What happens to the desktop, from all sides.
enum Happened {
    Terminal(Event),
    Fed(Update),
    /// A call to a worker failed.
    Failed(String),
}

async fn run(
    terminal: &mut ratatui::DefaultTerminal,
    root: PathBuf,
    host: Option<DeviceId>,
) -> Result<(), String> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Happened>();
    let keys = tx.clone();
    // Blocking reads on a thread of their own; it ends with the process.
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if keys.send(Happened::Terminal(event)).is_err() {
                return;
            }
        }
    });
    let (feed, mut updates) = Feed::start(root, LocalIpc);
    let forward = tx.clone();
    tokio::spawn(async move {
        while let Some(update) = updates.recv().await {
            if forward.send(Happened::Fed(update)).is_err() {
                return;
            }
        }
    });
    let mut desk = Desk::default();
    let mut painter = view::Painter::default();
    let mut links: std::collections::BTreeMap<SessionId, Link> = std::collections::BTreeMap::new();
    let outside = Outside { feed, host, tx };
    loop {
        terminal
            .draw(|frame| view::draw(frame, &desk, &mut painter))
            .map_err(|e| e.to_string())?;
        let Some(first) = rx.recv().await else {
            return Ok(());
        };
        // Everything that already arrived, then one frame for it all.
        let mut next = Some(first);
        while let Some(happened) = next {
            let effects = match happened {
                Happened::Terminal(Event::Key(key)) => desk.key(key),
                Happened::Terminal(Event::Paste(text)) => {
                    desk.paste(&text);
                    Vec::new()
                }
                Happened::Terminal(_) => Vec::new(),
                Happened::Fed(update) => {
                    match &update {
                        Update::Live { session, link } => {
                            links.insert(*session, link.clone());
                        }
                        Update::Stopped(session) | Update::Removed(session) => {
                            links.remove(session);
                        }
                        _ => {}
                    }
                    desk.update(update, now())
                }
                Happened::Failed(why) => {
                    desk.trouble(why);
                    Vec::new()
                }
            };
            for effect in effects {
                outside.carry_out(effect, &links, &mut desk);
            }
            if desk.quit {
                return Ok(());
            }
            next = rx.try_recv().ok();
        }
    }
}

struct Outside {
    feed: Feed,
    host: Option<DeviceId>,
    tx: mpsc::UnboundedSender<Happened>,
}

fn text(text: String) -> Vec<Block> {
    vec![Block {
        id: BlockId(0),
        content: BlockContent::Text(text),
    }]
}

impl Outside {
    fn carry_out(
        &self,
        effect: Effect,
        links: &std::collections::BTreeMap<SessionId, Link>,
        desk: &mut Desk,
    ) {
        let (session, request) = match effect {
            Effect::Resync(session) => return self.feed.resync(session),
            Effect::Copy(text) => {
                // OSC 52: the terminal puts it on the clipboard, over SSH too.
                let encoded = base64::engine::general_purpose::STANDARD.encode(text);
                let mut out = std::io::stdout();
                let _ = write!(out, "\x1b]52;c;{encoded}\x07");
                let _ = out.flush();
                return;
            }
            Effect::Prompt { session, text: t } => {
                let mut id = [0; 16];
                if let Err(e) = getrandom::fill(&mut id) {
                    return desk.trouble(e.to_string());
                }
                (
                    session,
                    WorkerRequest::Prompt {
                        id: PromptId(id),
                        content: text(t),
                    },
                )
            }
            Effect::Steer {
                session,
                turn,
                text: t,
            } => (
                session,
                WorkerRequest::Steer {
                    turn,
                    content: text(t),
                },
            ),
            Effect::Cancel { session, turn } => (session, WorkerRequest::Cancel { turn }),
            Effect::Resolve {
                session,
                approval,
                option,
            } => {
                let Some(host) = self.host else {
                    return desk.trouble(
                        "this host never joined the Tailnet, so a decision cannot say who \
                         made it; start cockpitd once"
                            .to_owned(),
                    );
                };
                (
                    session,
                    WorkerRequest::Resolve {
                        request_id: approval.request_id,
                        fence_epoch: approval.fence_epoch,
                        by_device: host,
                        decision: Decision::Selected(option),
                    },
                )
            }
        };
        let Some(link) = links.get(&session).cloned() else {
            return desk.trouble("no worker runs this session".to_owned());
        };
        let failed = self.tx.clone();
        tokio::spawn(async move {
            if let Err(e) = link.call(request).await {
                let _ = failed.send(Happened::Failed(feed::describe(&e)));
            }
        });
    }
}
