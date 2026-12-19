//! `collie-desktop --root <data dir>`: the host's sessions in the
//! terminal, read and driven without collied (design §10).

use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::Engine as _;
use core_ports::{RunSpec, TerminalRuntime as _};
use core_schema::bulk::MAX_PATCH;
use core_schema::collab::{ChangesSource, FileChange};
use core_schema::event::Decision;
use core_schema::ids::TermId;
use core_schema::ids::{SessionId, UnixMillis};
use core_schema::worker::WorkerRequest;
use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange, Event,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use desktop_tui::crash::Crashes;
use desktop_tui::feed::{self, Feed, Update};
use desktop_tui::journal::{self, Journal};
use desktop_tui::kept;
use desktop_tui::model::{Desk, Effect};
use desktop_tui::outer::{self, Images, Outer};
use desktop_tui::shells::{News, Shells};
use desktop_tui::view;
use desktop_tui::vt::{Shown, Vt};
use ipc_local::LocalIpc;
use ipc_local::worker::Link;
use ratatui::layout::Rect;
use std::time::Duration;
use store_sqlite::StoreRoot;
use term_herdr::{HcCommand, HerdrRuntime};
use tokio::sync::mpsc;

/// The first line of [`HELP`], and where the rest is.
fn usage() -> String {
    format!(
        "{}; --help says more",
        HELP.lines().next().unwrap_or_default()
    )
}

const HELP: &str = "usage: collie-desktop [--root <data dir>]

This host's sessions and terminals, in the terminal.

  --root <dir>   the host's data directory (~/.collie; %LOCALAPPDATA%\\Collie
                 on Windows)
  --version      print the version
  -h, --help     print this";

#[expect(clippy::print_stderr, reason = "said once the terminal is restored")]
fn fail(message: &str) -> ExitCode {
    eprintln!("collie-desktop: {message}");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    // Its programs stay while it runs (design §7, `collie update`).
    let _pinned = collie_config::install::pin_self();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let said = |text: &str| {
        let _ = writeln!(std::io::stdout(), "{text}");
        ExitCode::SUCCESS
    };
    let given = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--version"] => return said(&format!("collie-desktop {}", env!("CARGO_PKG_VERSION"))),
        ["-h" | "--help"] => return said(HELP),
        [] => None,
        ["--root", root] => Some(PathBuf::from(root)),
        _ => return fail(&usage()),
    };
    let root = match collie_config::root(given) {
        Ok(root) => root,
        Err(e) => return fail(&e),
    };
    // Panics from here on are kept, once the screen is given back: the
    // hooks ratatui and the modes add run before this one.
    let crashes = Crashes::under(&root);
    crashes.install();
    // The same terminals collied uses, from the same configuration; a
    // configuration that does not read leaves the sessions readable, and
    // says why there are no terminals.
    let terms = desktop_tui::shells::terminal(&root);
    // Few blocking jobs at once: lookups, reads and encodes queue rather
    // than crowd the machine the agents work on.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(BLOCKING_AT_ONCE)
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => return fail(&e.to_string()),
    };
    // A screen to draw on and keys to read, before anything is drawn.
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return fail("needs a terminal to draw in: run it in one");
    }
    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(e) => {
            ratatui::restore();
            return fail(&format!("cannot take the terminal: {e}"));
        }
    };
    let probed = probe();
    let modes = Modes::enter(probed.kitty_keys);
    let result = runtime.block_on(run(&mut terminal, root, terms, probed, &crashes));
    // Closing waits for no lookup or read still going: their answers have
    // nowhere to go.
    runtime.shutdown_background();
    drop(modes);
    ratatui::restore();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}

/// The terminal modes the desktop turns on beyond ratatui's own: bracketed
/// paste, and Kitty's disambiguated keys where the terminal has them. They
/// are turned off once, however the desktop ends: when this is dropped, or
/// first thing in a panic, before ratatui's hook leaves the alternate
/// screen and the message is printed. Once only: popping the Kitty flags
/// twice would pop the shell's own.
struct Modes;

static MODES_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static KITTY_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The outer terminal reports the mouse: turned off on leaving.
static MOUSE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A program's cursor style was given to the outer terminal: its own
/// default back on leaving.
static CURSOR_SET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Modes {
    /// `kitty_keys`: the terminal reported Kitty keyboard flags.
    fn enter(kitty_keys: bool) -> Self {
        use std::sync::atomic::Ordering;
        let mut out = std::io::stdout();
        let _ = execute!(out, EnableBracketedPaste, EnableFocusChange);
        if kitty_keys {
            let _ = execute!(
                out,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                )
            );
            KITTY_ON.store(true, Ordering::SeqCst);
        }
        MODES_ON.store(true, Ordering::SeqCst);
        let earlier = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            Self::leave();
            earlier(info);
        }));
        Self
    }

    fn leave() {
        use std::sync::atomic::Ordering;
        if !MODES_ON.swap(false, Ordering::SeqCst) {
            return;
        }
        let mut out = std::io::stdout();
        // The images sent go while the screen they are on is still shown.
        let _ = out.write_all(&outer::delete_all());
        let _ = out.flush();
        if KITTY_ON.swap(false, Ordering::SeqCst) {
            let _ = execute!(out, PopKeyboardEnhancementFlags);
        }
        if MOUSE_ON.swap(false, Ordering::SeqCst) {
            let off =
                desktop_tui::pointer::Reporting::Drags.change(desktop_tui::pointer::Reporting::Off);
            let _ = out.write_all(off.as_bytes());
            let _ = out.flush();
        }
        if CURSOR_SET.swap(false, Ordering::SeqCst) {
            let _ = out.write_all(desktop_tui::terminal::cursor_style(None).as_bytes());
            let _ = out.flush();
        }
        let _ = execute!(out, DisableBracketedPaste, DisableFocusChange);
    }
}

impl Drop for Modes {
    fn drop(&mut self) {
        Self::leave();
    }
}

/// What the terminal the desktop runs in can do, asked in one round trip
/// before any key is read; keys typed meanwhile come back with it.
#[cfg(unix)]
fn probe() -> outer::Probed {
    let silent = |typed: &[u8]| {
        outer::probed(typed, true).unwrap_or(outer::Probed {
            outer: Outer::Text,
            kitty_keys: false,
            typed: typed.to_vec(),
        })
    };
    let mut out = std::io::stdout();
    if out
        .write_all(outer::PROBE)
        .and_then(|()| out.flush())
        .is_err()
    {
        return silent(&[]);
    }
    let stdin = rustix::stdio::stdin();
    let until = std::time::Instant::now() + outer::PROBE_WAIT;
    let mut replies = Vec::new();
    loop {
        let left = until.saturating_duration_since(std::time::Instant::now());
        let Ok(timeout) = rustix::event::Timespec::try_from(left) else {
            return silent(&replies);
        };
        let mut fds = [rustix::event::PollFd::new(
            &stdin,
            rustix::event::PollFlags::IN,
        )];
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Ok(n) if n > 0 => {}
            _ => return silent(&replies),
        }
        // From the descriptor, as the key reader will: std's stdin reads
        // ahead into a buffer of its own, where keys typed now would stay.
        let mut chunk = [0u8; 256];
        match rustix::io::read(stdin, &mut chunk) {
            Ok(0) | Err(_) => return silent(&replies),
            Ok(n) => replies.extend_from_slice(&chunk[..n]),
        }
        if let Some(found) = outer::probed(&replies, false) {
            return found;
        }
    }
}

/// Windows' console has no Kitty graphics placeholders, and crossterm
/// reads its keys as key events, not bytes.
#[cfg(not(unix))]
fn probe() -> outer::Probed {
    outer::Probed {
        outer: Outer::Text,
        kitty_keys: false,
        typed: Vec::new(),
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
    /// The terminal's keys stopped coming, and why.
    InputEnded(String),
    Fed(Update),
    Terms(News),
    /// The answer to a search.
    Found(u64, Result<Vec<core_ports::SearchHit>, String>),
    /// A listing of a session's changes: as of what state, and its files.
    Listed(u64, Result<(String, Vec<FileChange>), String>),
    /// A file's patch, and whether it was cut.
    Patched(u64, Result<(String, bool), String>),
    /// A call to a worker failed.
    Failed(String),
    /// Deciding a request failed: it can be decided again.
    Undecided(core_schema::ids::RequestId, String),
    /// Where what was asked to be saved went (the save's number).
    Saved(u64, Result<String, String>),
    /// Where a terminal's text was saved (the save's number, the job).
    Exported(u64, u64, Result<String, String>),
    /// What was sent for a session was taken.
    Delivered(SessionId, kept::SubmitId),
    /// What was sent for a session was not taken, or may not have been
    /// (`unknown`: the worker went, or did not answer in time).
    Unsent {
        session: SessionId,
        submission: kept::Submission,
        why: String,
        unknown: bool,
    },
    /// What came of the journal's copy of a revision.
    Journaled(u64, journal::Written),
    /// The files found for a picker's query, and what names each root.
    Files(u64, Vec<String>, host_files::Found),
    /// What collied's link said.
    Collied(desktop_tui::collied::Heard),
    /// What a folder typed in the new session's form holds.
    Looked(u64, desktop_tui::lifecycle::Looked),
    /// An image of a terminal encoded to send, or `None` when it will not be.
    Encoded(outer::Job, Option<Vec<u8>>),
    /// What the terminals' engines show.
    Shown(Shown),
    /// Something the desk has to do of itself is due.
    Due,
    /// A link could not be opened, and why.
    NotOpened(String),
}

/// What was typed for a session, to send through `link`; a written copy
/// of what the desk keeps already holds it.
struct Typed {
    link: Link,
    request: WorkerRequest,
    /// What was sent: none for stopping the agent.
    submission: Option<kept::Submission>,
}

/// Sends `session`'s typed requests one after another, each answered
/// before the next goes, and says how each went.
async fn send_in_order(
    session: SessionId,
    mut jobs: mpsc::UnboundedReceiver<Typed>,
    said: mpsc::UnboundedSender<Happened>,
) {
    while let Some(Typed {
        link,
        request,
        submission,
    }) = jobs.recv().await
    {
        let happened = match (link.call(request).await, submission) {
            (Ok(_), Some(submission)) => Happened::Delivered(session, submission.id),
            // A worker gone while stopping has stopped.
            (Ok(_) | Err(ipc_local::worker::CallError::Gone), None) => continue,
            (Err(e), None) => Happened::Failed(format!("stopping it: {}", feed::describe(&e))),
            (Err(e), Some(submission)) => Happened::Unsent {
                session,
                submission,
                why: feed::describe(&e),
                unknown: matches!(
                    e,
                    ipc_local::worker::CallError::Gone | ipc_local::worker::CallError::TimedOut(_)
                ),
            },
        };
        if said.send(happened).is_err() {
            return;
        }
    }
}

/// Plans the images of every screen the next frame shows, its panes laid
/// out in `panes`: those sent show, the pixels of those admitted are asked
/// of their engines.
fn plan_images(desk: &mut Desk, images: &mut Images, vt: &Vt, panes: Option<Rect>) {
    let (planned, jobs) = images.plan(&desk.image_screens(panes), std::time::Instant::now());
    for (term, attach, part) in jobs {
        vt.pixels(term, attach, part);
    }
    desk.images_planned(planned);
}

/// Each followed worker's link, and which follow it came from.
type Links = std::collections::BTreeMap<SessionId, (u64, Link)>;

/// The fastest the desktop redraws: 60 times a second.
const FRAME_EVERY: Duration = Duration::from_micros(16_667);

/// Blocking jobs that run at once; more wait their turn.
const BLOCKING_AT_ONCE: usize = 8;

#[expect(
    clippy::too_many_lines,
    reason = "the one loop every input goes through"
)]
async fn run(
    terminal: &mut ratatui::DefaultTerminal,
    root: PathBuf,
    terms: Result<collie_config::Terminal, String>,
    probed: outer::Probed,
    crashes: &Crashes,
) -> Result<(), String> {
    let (tx, rx) = mpsc::unbounded_channel::<Happened>();
    // The terminal's own events on a way of their own, taken first: a key
    // never waits behind output or updates.
    let (keys, typed) = mpsc::unbounded_channel::<Happened>();
    let mut rx = Inbox { typed, rest: rx };
    // What was typed while the terminal was asked comes first.
    for key in outer::typed_keys(&probed.typed) {
        let _ = keys.send(Happened::Terminal(Event::Key(key)));
    }
    let outer = probed.outer;
    // Blocking reads on threads of their own; they end with the process,
    // or say why the keys stopped coming.
    desktop_tui::keys::start(move |read| {
        keys.send(match read {
            Ok(event) => Happened::Terminal(event),
            Err(why) => Happened::InputEnded(why),
        })
        .is_ok()
    });
    let (feed, mut updates) = Feed::start(root.clone(), LocalIpc);
    let forward = tx.clone();
    tokio::spawn(async move {
        while let Some(update) = updates.recv().await {
            if forward.send(Happened::Fed(update)).is_err() {
                return;
            }
        }
    });
    let (news_tx, mut news) = mpsc::unbounded_channel();
    let forward = tx.clone();
    tokio::spawn(async move {
        while let Some(said) = news.recv().await {
            if forward.send(Happened::Terms(said)).is_err() {
                return;
            }
        }
    });
    // Inside another multiplexer its prefix stays its own.
    let nested = ["TMUX", "ZELLIJ", "STY", "HERDR_ENV"]
        .iter()
        .any(|v| std::env::var_os(v).is_some());
    let mut saving = desktop_tui::saves::Saves::default();
    let mut desk = Desk::with_prefix(if nested { 'g' } else { 'b' });
    // The run before panicked: said until a frame shows it.
    let mut panicked = crashes.previous();
    if panicked {
        desk.trouble(desktop_tui::crash::NOTICE.to_owned());
    }
    desk.editor = desktop_tui::editor::from_env();
    desk.releases = probed.kitty_keys;
    desk.copy_on_select = terms.as_ref().is_ok_and(|t| t.copy_on_select);
    // History each terminal keeps, as collied's own terminals do.
    let scrollback = terms.as_ref().map_or(term_vt::DEFAULT_SCROLLBACK, |t| {
        usize::try_from(t.scrollback_mib).map_or(usize::MAX, |mib| mib << 20)
    });
    let runtime = terms.map(|t| {
        HerdrRuntime::new(HcCommand {
            program: t.hc,
            ..HcCommand::default()
        })
    });
    let profile = runtime
        .as_ref()
        .map_or(term_herdr::PROFILE, HerdrRuntime::profile);
    // Parts a desktop no longer running left half written go.
    desktop_tui::staged::reap(&root.join("desktop").join("saved"));
    let vt = {
        let tx = tx.clone();
        Vt::start(profile, scrollback, move |shown| {
            let _ = tx.send(Happened::Shown(shown));
        })
        .map_err(|e| format!("cannot start the terminals' engines: {e}"))?
    };
    let mut shells = match runtime {
        Ok(runtime) => {
            let vt = vt.clone();
            Some(Shells::start(
                runtime,
                news_tx,
                std::sync::Arc::new(move |seen| vt.seen(seen)),
            ))
        }
        Err(why) => {
            let why = format!("no terminals: {why}");
            desk.terms_news(News::Unavailable(why.clone()));
            desk.trouble_in(desktop_tui::troubles::Scope::Terminals, why);
            None
        }
    };
    // The engines kept, as last told; the size last asked of each
    // terminal, for its attachment.
    let mut kept_engines = std::collections::BTreeMap::new();
    let mut asked: std::collections::BTreeMap<TermId, (u64, (u16, u16))> =
        std::collections::BTreeMap::new();
    // The images are planned again before the next frame.
    let mut images_stale = true;
    let mut images_arranged = std::collections::BTreeSet::new();
    let mut images_focused: Option<TermId> = None;
    // What was typed and not sent when the desk last closed.
    let (saved, protecting) = match kept::read(&root) {
        Ok(kept) => (kept, false),
        Err(unread) => {
            desk.trouble(unread.why);
            (kept::Kept::default(), unread.protecting)
        }
    };
    desk.restore(saved.clone());
    // Written off the loop by one writer, the newest copy only: typing
    // never waits on a disk.
    let troubles = tx.clone();
    let mut journal = Journal::spawn(root.clone(), saved, protecting, move |rev, written| {
        let _ = troubles.send(Happened::Journaled(rev, written));
    });
    let mut painter = view::Painter::default();
    let mut links = Links::new();
    let collied = {
        let tx = tx.clone();
        desktop_tui::collied::Collied::spawn(root.join("run"), move |heard| {
            let _ = tx.send(Happened::Collied(heard));
        })
    };
    desk.root.clone_from(&root);
    desk.here = std::env::current_dir()
        .map_or_else(|_| String::new(), |d| d.to_string_lossy().into_owned());
    let mut outside = Outside {
        feed,
        collied,
        store: StoreRoot::new(&root),
        tx,
        queues: std::collections::BTreeMap::new(),
        held: Vec::new(),
    };
    let finder = std::sync::Arc::new(host_files::Finder::new());
    let mut images = Images::new(outer);
    // What the outer terminal reports of the mouse.
    let mut reporting = desktop_tui::pointer::Reporting::Off;
    let mut cursor_style = None;
    // Read-backs asked for, each once.
    let mut read_asked: std::collections::BTreeSet<(TermId, u64)> =
        std::collections::BTreeSet::new();
    // Every way out, a close asked for or not, goes through one end.
    let result: Result<(), String> = async {
        loop {
            // The time first: a terminal due to be watched again changes its
            // attachment, which is then reconciled below, in this frame.
            desk.tick(now());
            // Terminals watched as the desk shows them: their engines kept
            // first, so that no output comes for an engine unknown.
            let engines = desk.engines();
            if engines != kept_engines {
                images_stale = true;
                vt.keep(engines.clone());
                asked.retain(|term, (attach, _)| engines.get(term).map(|e| e.0) == Some(*attach));
                kept_engines = engines;
            }
            if let Some(shells) = shells.as_mut() {
                let wanted = desk.watched();
                let attached = shells.attached();
                for (term, attach) in &attached {
                    if wanted.get(term).map(|(a, _)| a) != Some(attach) {
                        shells.detach(*term);
                    }
                }
                for (term, (attach, cols, rows)) in desk.read_backs() {
                    if read_asked.insert((term, attach)) {
                        shells.read_back(term, attach, cols, rows);
                    }
                }
                // The focused terminal's history first, then the others
                // shown, then the hidden ones'.
                let focused = desk.focused_term();
                let mut wanted: Vec<_> = wanted.into_iter().collect();
                wanted.sort_by_key(|(term, _)| {
                    let shown = kept_engines.get(term).is_some_and(|e| e.1);
                    (Some(*term) != focused, !shown)
                });
                for (term, (attach, created_ms)) in wanted {
                    if attached.get(&term) != Some(&attach) {
                        shells.attach(term, attach, created_ms);
                    }
                }
            }
            // Every shown terminal's images, under one budget: what waits is
            // sent as the frame allows, then all are placed again if anything
            // changed (a screen, a pane shown or hidden, the focus, an image
            // sent or done with, one expired).
            // Planned from the panes as they are arranged now, before what
            // waits is flushed: a pane hidden since sends nothing.
            // The frame about to be drawn, laid out now: a pane that a resize,
            // a sheet or copy mode shows or hides counts in this frame.
            let size = terminal.size().map_err(|e| e.to_string())?;
            let panes = view::panes_area(&desk, Rect::new(0, 0, size.width, size.height));
            let arranged = desk.arranged_terms(panes);
            let focused = desk.focused_term();
            if images_stale || focused != images_focused || arranged != images_arranged {
                images_focused = focused;
                images_arranged = arranged;
                plan_images(&mut desk, &mut images, &vt, panes);
                images_stale = false;
            }
            if images.flush() {
                plan_images(&mut desk, &mut images, &vt, panes);
            }
            // The outer terminal reports the mouse as the desk wants it now.
            let wanted = desk.reporting();
            if wanted != reporting {
                let out = terminal.backend_mut();
                out.write_all(reporting.change(wanted).as_bytes())
                    .map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
                MOUSE_ON.store(
                    wanted != desktop_tui::pointer::Reporting::Off,
                    std::sync::atomic::Ordering::SeqCst,
                );
                reporting = wanted;
            }
            // The cursor as the focused program asked, the outer terminal's
            // own whenever another has the keys.
            let style = desk.cursor_style();
            if style != cursor_style {
                let out = terminal.backend_mut();
                out.write_all(desktop_tui::terminal::cursor_style(style).as_bytes())
                    .map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
                CURSOR_SET.store(style.is_some(), std::sync::atomic::Ordering::SeqCst);
                cursor_style = style;
            }
            let sent = images.take_output();
            if !sent.is_empty() {
                let out = terminal.backend_mut();
                out.write_all(&sent).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
            }
            terminal
                .draw(|frame| view::draw(frame, &desk, &mut painter))
                .map_err(|e| e.to_string())?;
            desk.laid_out(
                &painter.readings,
                &painter.decisions,
                &painter.painted,
                painter.offered.clone(),
                &painter.patches,
                painter.panes_area,
            );
            if panicked && crashes.noticed(&painter.painted) {
                panicked = false;
            }
            let drawn = tokio::time::Instant::now();
            // Each terminal follows its pane, when the pane changes, once
            // its screen is drawn.
            if let Some(shells) = shells.as_ref() {
                for (term, size) in &painter.shell_sizes {
                    if let Some(attach) = desk.drawn(*term)
                        && asked.get(term) != Some(&(attach, *size))
                    {
                        shells.resize(*term, size.0, size.1);
                        asked.insert(*term, (attach, *size));
                    }
                }
            }
            // Woken by what happens, or when the desk has something due of
            // itself (a terminal lost, to watch again), an image is to go, or
            // images wait to be sent with the next frame.
            let desk_wait = desk
                .due()
                .map(|due| Duration::from_millis(due.0.saturating_sub(now().0)));
            let images_wait = if images.waiting() {
                Some(FRAME_EVERY)
            } else {
                images
                    .due()
                    .map(|due| due.saturating_duration_since(std::time::Instant::now()))
            };
            let first = match desk_wait.into_iter().chain(images_wait).min() {
                Some(wait) => {
                    tokio::select! {
                        happened = rx.next() => happened,
                        () = tokio::time::sleep(wait) => Some(Happened::Due),
                    }
                }
                None => rx.next().await,
            };
            let Some(first) = first else {
                return Ok(());
            };
            // Everything that arrives until the next frame is due, then one
            // frame for it all.
            let mut next = Some(first);
            while let Some(happened) = next {
                // As of now: a decision is checked against the time it is made.
                desk.now = now();
                let effects = match happened {
                    Happened::Terminal(Event::Key(key)) => desk.key(key),
                    Happened::Terminal(Event::Paste(text)) => desk.paste(&text),
                    Happened::Terminal(Event::Mouse(mouse)) => desk.mouse(mouse),
                    Happened::Terminal(Event::FocusGained) => {
                        desk.window_focused = true;
                        Vec::new()
                    }
                    Happened::Terminal(Event::FocusLost) => {
                        desk.window_focused = false;
                        Vec::new()
                    }
                    // What is due is done as the next frame is made.
                    Happened::Terminal(_) => Vec::new(),
                    // Images that are to go go as they are planned again.
                    Happened::Due => {
                        images_stale = true;
                        Vec::new()
                    }
                    Happened::InputEnded(why) => {
                        let kept = journal.flush(desk.kept(), journal::LAST_WAIT).await;
                        let lost = kept.err().map_or_else(String::new, |e| {
                            format!("; and what you typed was not kept: {e}")
                        });
                        return Err(format!("the terminal's keys stopped coming: {why}{lost}"));
                    }
                    Happened::Fed(update) => {
                        match &update {
                            Update::Live {
                                session,
                                generation,
                                link,
                            } => {
                                links.insert(*session, (*generation, link.clone()));
                            }
                            // Only the follow that ended loses its link.
                            Update::Stopped {
                                session,
                                generation,
                                ..
                            } => {
                                if links.get(session).is_some_and(|(g, _)| g == generation) {
                                    links.remove(session);
                                }
                            }
                            Update::Removed(session) => {
                                links.remove(session);
                            }
                            _ => {}
                        }
                        desk.update(update, now())
                    }
                    Happened::Terms(said) => {
                        // Heard: no longer for closing to say.
                        if let (News::Dropped { said, .. }, Some(shells)) = (&said, shells.as_ref())
                        {
                            shells.heard(*said);
                        }
                        desk.terms_news(said)
                    }
                    Happened::Found(asked, hits) => {
                        desk.found(asked, hits);
                        Vec::new()
                    }
                    Happened::Saved(save, saved) => {
                        saving.heard(save);
                        desk.saved(saved);
                        Vec::new()
                    }
                    Happened::Exported(save, job, saved) => {
                        saving.heard(save);
                        desk.exported(job, saved)
                    }
                    Happened::Listed(asked, listed) => desk.listed(asked, listed),
                    Happened::Patched(asked, patch) => {
                        desk.patched(asked, patch);
                        Vec::new()
                    }
                    Happened::NotOpened(why) => {
                        desk.trouble_in(
                            desktop_tui::troubles::Scope::Terminals,
                            format!("cannot open the link: {why}"),
                        );
                        Vec::new()
                    }
                    Happened::Failed(why) => {
                        desk.call_failed(why);
                        Vec::new()
                    }
                    Happened::Undecided(request, why) => {
                        desk.undecided(request, why);
                        Vec::new()
                    }
                    Happened::Unsent {
                        session,
                        submission,
                        why,
                        unknown,
                    } => desk.unsent(session, submission, &why, unknown),
                    Happened::Delivered(session, submit) => {
                        desk.delivered(session, submit);
                        Vec::new()
                    }
                    Happened::Journaled(rev, written) => desk.journaled(rev, written),
                    Happened::Collied(heard) => desk.heard(heard),
                    Happened::Looked(asked, looked) => desk.looked(asked, looked),
                    Happened::Files(asked, roots, found) => {
                        desk.files(asked, roots, found);
                        Vec::new()
                    }
                    Happened::Encoded(job, png) => {
                        images.encoded(job, png.as_deref());
                        // A job's turn is free: the next part may start.
                        images_stale = true;
                        Vec::new()
                    }
                    Happened::Shown(Shown::Screen {
                        term,
                        attach,
                        screen,
                    }) => {
                        if desk.screen(term, attach, *screen) {
                            images_stale = true;
                        }
                        Vec::new()
                    }
                    Happened::Shown(Shown::Silent { term, attach }) => {
                        desk.silent(term, attach);
                        Vec::new()
                    }
                    Happened::Shown(Shown::Rows { term, attach, read }) => {
                        desk.rows_read(term, attach, read)
                    }
                    Happened::Shown(Shown::Exported { job, text, .. }) => {
                        desk.term_exported(job, text)
                    }
                    Happened::Shown(Shown::Found {
                        term,
                        attach,
                        ticket,
                        found,
                    }) => desk.term_found(term, attach, ticket, found),
                    Happened::Shown(Shown::Pixels {
                        term,
                        attach,
                        part,
                        pixels,
                    }) => {
                        let tx = outside.tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let png = pixels.as_ref().and_then(|p| outer::encode(p, part.1));
                            let _ = tx.send(Happened::Encoded((term, attach, part), png));
                        });
                        Vec::new()
                    }
                };
                // Whatever happened, the desk is settled before the next
                // event: focus, ownership and what shows. Keys a program lost
                // are let go, and the terminal with the focus now is told, and
                // the one that had it.
                desk.settle();
                let mut effects = effects;
                effects.extend(desk.take_outbox());
                effects.extend(desk.focus_reports());
                for effect in effects {
                    match effect {
                        Effect::RunShell { cwd, argv } => {
                            let Some(shells) = shells.as_ref() else {
                                continue;
                            };
                            let cwd = cwd.unwrap_or_else(|| {
                                std::env::current_dir().map_or_else(
                                    |_| String::new(),
                                    |d| d.to_string_lossy().into_owned(),
                                )
                            });
                            let mut tag = [0; 8];
                            if let Err(e) = getrandom::fill(&mut tag) {
                                desk.terms_news(News::Failed(format!("cannot start a shell: {e}")));
                                continue;
                            }
                            shells.run(RunSpec {
                                argv,
                                cwd,
                                env: std::collections::BTreeMap::new(),
                                labels: core_ports::labels::by_hand(
                                    &desk.root.to_string_lossy(),
                                    &core_ports::labels::fresh_tag(tag),
                                ),
                                cols: 80,
                                rows: 24,
                            });
                        }
                        Effect::ShellInput { term, bytes } => {
                            if let Some(Err(why)) = shells.as_ref().map(|s| s.input(term, bytes)) {
                                desk.trouble_in(desktop_tui::troubles::Scope::Terminals, why);
                            }
                        }
                        Effect::ShellRelease {
                            term,
                            attach,
                            bytes,
                        } => {
                            if let Some(Err(why)) =
                                shells.as_ref().map(|s| s.release(term, attach, bytes))
                            {
                                desk.trouble_in(desktop_tui::troubles::Scope::Terminals, why);
                            }
                        }
                        Effect::UseAnyway { term, attach } => vt.anyway(term, attach),
                        Effect::TermRows {
                            term,
                            attach,
                            generation,
                            from,
                            count,
                        } => vt.rows(term, attach, generation, from, count),
                        Effect::TermFind { term, attach, find } => vt.find(term, attach, find),
                        Effect::TermExport {
                            job,
                            term,
                            attach,
                            export,
                        } => vt.export(
                            job,
                            term,
                            attach,
                            export,
                            root.join("desktop").join("saved"),
                        ),
                        Effect::Export { job, text } => {
                            let (dir, tx) =
                                (root.join("desktop").join("saved"), outside.tx.clone());
                            saving.spawn(move |save| {
                                let saved = save_text(&dir, &text, "txt");
                                let _ = tx.send(Happened::Exported(save, job, saved.clone()));
                                saved
                            });
                        }
                        Effect::Save(text) => {
                            let (dir, tx) =
                                (root.join("desktop").join("saved"), outside.tx.clone());
                            saving.spawn(move |save| {
                                let saved = save_text(&dir, &text, "md");
                                let _ = tx.send(Happened::Saved(save, saved.clone()));
                                saved
                            });
                        }
                        Effect::Search { asked, query } => {
                            let store = StoreRoot::new(&root);
                            let tx = outside.tx.clone();
                            tokio::task::spawn_blocking(move || {
                                let hits = store_sqlite::search_index(
                                    &store,
                                    &query,
                                    desktop_tui::model::SEARCH_LIMIT,
                                )
                                .map_err(|e| match e {
                                    core_ports::PortError::NotFound => {
                                        "No search index yet: collied builds it.".to_owned()
                                    }
                                    e => format!("The search index cannot be read: {e}"),
                                });
                                let _ = tx.send(Happened::Found(asked, hits));
                            });
                        }
                        Effect::FindFiles {
                            asked,
                            roots,
                            query,
                        } => {
                            let (tx, finder) = (outside.tx.clone(), finder.clone());
                            tokio::task::spawn_blocking(move || {
                                let found =
                                    finder.find(&roots, &query, desktop_tui::model::FILES_LIMIT);
                                let labels = host_files::labels(&roots);
                                let _ = tx.send(Happened::Files(asked, labels, found));
                            });
                        }
                        Effect::ForgetFiles(roots) => {
                            for root in &roots {
                                finder.forget(root);
                            }
                        }
                        Effect::ListChanges { asked, source } => {
                            let tx = outside.tx.clone();
                            tokio::task::spawn_blocking(move || {
                                let _ = tx.send(Happened::Listed(asked, list_changes(&source)));
                            });
                        }
                        Effect::ReadPatch {
                            asked,
                            source,
                            at,
                            path,
                            from,
                        } => {
                            let tx = outside.tx.clone();
                            tokio::task::spawn_blocking(move || {
                                let dir = Path::new(&source.dir);
                                let patch = vcs::patch(
                                    dir,
                                    (&source.base, &at),
                                    (&path, from.as_deref()),
                                    MAX_PATCH,
                                )
                                .map(|p| (String::from_utf8_lossy(&p.text).into_owned(), p.cut))
                                .map_err(|e| format!("The patch cannot be read: {e}"));
                                let _ = tx.send(Happened::Patched(asked, patch));
                            });
                        }
                        effect => outside.carry_out(effect, &links, &mut desk),
                    }
                }
                // Kept as it changes, so a close of any kind loses nothing; what
                // was sent goes once it is kept.
                let rev = journal.keep(desk.kept());
                for effect in desk.covered(rev) {
                    outside.carry_out(effect, &links, &mut desk);
                }
                outside.send_held();
                if desk.quit {
                    if desk.abandoning {
                        let why = desk.copy_failed.clone().unwrap_or_default();
                        return Err(format!("closed without keeping what you typed: {why}"));
                    }
                    // The last copy, before the desk is gone: not written, the
                    // desk stays open, to be closed without it when asked.
                    match journal.flush(desk.kept(), journal::LAST_WAIT).await {
                        Ok(()) => return Ok(()),
                        Err(why) => desk.unkept_at_close(why),
                    }
                }
                next = rx.before(drawn + FRAME_EVERY).await;
            }
        }
    }
    .await;
    // Keys a program holds are let go there, and what was typed goes,
    // all within one deadline: never left to a drop.
    // Every way it ends is said, not only the first.
    let mut failed: Vec<String> = result.err().into_iter().collect();
    desk.closing();
    for effect in desk.take_outbox() {
        if let Effect::ShellRelease {
            term,
            attach,
            bytes,
        } = effect
            && let Some(shells) = shells.as_ref()
            && let Err(why) = shells.release(term, attach, bytes)
        {
            failed.push(format!(
                "a key held in terminal {} was not let go: {why}",
                term.0
            ));
        }
    }
    if let Some(shells) = shells.as_mut()
        && let Err(why) = shells.close(CLOSE_MOST).await
    {
        failed.push(why);
    }
    failed.extend(saving.close(tokio::time::Instant::now() + CLOSE_MOST).await);
    // Exports under way finish, or are let go of, their files removed,
    // never left half written.
    let engines = vt.clone();
    match tokio::task::spawn_blocking(move || engines.close(CLOSE_MOST)).await {
        Ok(Ok(())) => {}
        Ok(Err(why)) => failed.push(why),
        Err(e) => failed.push(format!("the terminals' engines did not close: {e}")),
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("; "))
    }
}

/// The longest the desk waits, as it closes, for what was typed into the
/// terminals to go.
const CLOSE_MOST: Duration = Duration::from_secs(1);

/// What the loop takes in: the terminal's events first, then the rest.
struct Inbox<T> {
    typed: mpsc::UnboundedReceiver<T>,
    rest: mpsc::UnboundedReceiver<T>,
}

impl<T> Inbox<T> {
    /// What waits now: a key before anything else.
    fn ready(&mut self) -> Option<T> {
        self.typed
            .try_recv()
            .ok()
            .or_else(|| self.rest.try_recv().ok())
    }

    /// The next to arrive, a key first if both have; `None` once both
    /// are closed.
    async fn next(&mut self) -> Option<T> {
        if let Some(next) = self.ready() {
            return Some(next);
        }
        tokio::select! {
            biased;
            Some(next) = self.typed.recv() => Some(next),
            Some(next) = self.rest.recv() => Some(next),
            else => None,
        }
    }

    /// The next of what arrives before the frame `due`: none once it is
    /// due, however much more waits, so a steady stream never holds a
    /// frame back.
    async fn before(&mut self, due: tokio::time::Instant) -> Option<T> {
        if tokio::time::Instant::now() >= due {
            return None;
        }
        if let Some(next) = self.ready() {
            return Some(next);
        }
        tokio::select! {
            biased;
            Some(next) = self.typed.recv() => Some(next),
            Some(next) = self.rest.recv() => Some(next),
            () = tokio::time::sleep_until(due) => None,
        }
    }
}

/// Saves `text` in a new file in `dir`, named by when, published whole:
/// its path.
fn save_text(dir: &Path, text: &str, extension: &str) -> Result<String, String> {
    desktop_tui::staged::save(dir, text, extension).map(|p| p.display().to_string())
}

struct Outside {
    feed: Feed,
    /// The lifecycle of sessions, asked of collied.
    collied: desktop_tui::collied::Collied,
    /// The host's data, whose identity signs each decision: read when
    /// deciding, so one made after collied first ran is signed.
    store: StoreRoot,
    /// Each session's queue of what was typed: sent one after another, in
    /// the order typed.
    queues: std::collections::BTreeMap<SessionId, mpsc::UnboundedSender<Typed>>,
    /// What this batch typed, sent once the journal holds it.
    held: Vec<(SessionId, Typed)>,
    tx: mpsc::UnboundedSender<Happened>,
}

impl Outside {
    fn carry_all(&mut self, effects: Vec<Effect>, links: &Links, desk: &mut Desk) {
        for effect in effects {
            self.carry_out(effect, links, desk);
        }
    }

    /// Opens a web link with the system's opener, off the loop.
    fn open_link(&self, uri: String) {
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(why) = desktop_tui::opener::open(&uri) {
                let _ = tx.send(Happened::NotOpened(why));
            }
        });
    }

    /// Looks at what a folder typed holds, off the loop.
    fn look(&self, asked: u64, typed: String) {
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(Happened::Looked(
                asked,
                desktop_tui::lifecycle::look(&typed),
            ));
        });
    }

    fn carry_out(&mut self, effect: Effect, links: &Links, desk: &mut Desk) {
        let (session, request) = match effect {
            Effect::Resync(session) => return self.feed.resync(session),
            Effect::Stop(session) => return self.stop(session, links, desk),
            Effect::Ask { asked, request } => return self.collied.ask(asked, request),
            Effect::Look { asked, typed } => return self.look(asked, typed),
            // The loop carries these out itself.
            Effect::RunShell { .. }
            | Effect::ShellInput { .. }
            | Effect::ShellRelease { .. }
            | Effect::UseAnyway { .. }
            | Effect::TermRows { .. }
            | Effect::TermFind { .. }
            | Effect::TermExport { .. }
            | Effect::Export { .. }
            | Effect::Search { .. }
            | Effect::FindFiles { .. }
            | Effect::ForgetFiles(_)
            | Effect::ListChanges { .. }
            | Effect::ReadPatch { .. }
            | Effect::Save(_) => return,
            Effect::OpenLink(uri) => return self.open_link(uri),
            Effect::Copy(text) => {
                // OSC 52: the terminal puts it on the clipboard, over SSH too.
                let encoded = base64::engine::general_purpose::STANDARD.encode(text);
                let mut out = std::io::stdout();
                let _ = write!(out, "\x1b]52;c;{encoded}\x07");
                let _ = out.flush();
                return;
            }
            Effect::Prompt {
                session,
                submit,
                id,
                draft,
            } => {
                let request = WorkerRequest::Prompt {
                    id,
                    content: draft.parts(),
                };
                let submission = kept::Submission {
                    id: submit,
                    sent: kept::Sent::Prompt(id),
                    draft,
                };
                return self.send_typed(session, submission, request, links, desk);
            }
            Effect::Steer {
                session,
                submit,
                turn,
                draft,
            } => {
                let request = WorkerRequest::Steer {
                    turn,
                    content: draft.parts(),
                };
                let submission = kept::Submission {
                    id: submit,
                    sent: kept::Sent::Steer(turn),
                    draft,
                };
                return self.send_typed(session, submission, request, links, desk);
            }
            Effect::Cancel { session, turn } => (session, WorkerRequest::Cancel { turn }),
            Effect::Resolve {
                session,
                approval,
                option,
            } => return self.resolve(session, &approval, option, links, desk),
        };
        let Some((_, link)) = links.get(&session).cloned() else {
            return desk.trouble("no worker runs this session".to_owned());
        };
        let failed = self.tx.clone();
        tokio::spawn(async move {
            if let Err(e) = link.call(request).await {
                let _ = failed.send(Happened::Failed(feed::describe(&e)));
            }
        });
    }

    /// Decides `approval` with `option`: a failure lets it be decided again.
    fn resolve(
        &mut self,
        session: SessionId,
        approval: &core_reducer::PendingApproval,
        option: String,
        links: &Links,
        desk: &mut Desk,
    ) {
        let request_id = approval.request_id;
        let host = match self.store.host() {
            Ok(Some(host)) => host,
            Ok(None) => {
                return desk.undecided(
                    request_id,
                    "this host never joined the Tailnet, so a decision cannot say who made it; \
                     start collied once, then decide again"
                        .to_owned(),
                );
            }
            Err(e) => {
                return desk
                    .undecided(request_id, format!("cannot read this host's identity: {e}"));
            }
        };
        let Some((_, link)) = links.get(&session).cloned() else {
            return desk.undecided(request_id, "no worker runs this session".to_owned());
        };
        let request = WorkerRequest::Resolve {
            request_id,
            fence_epoch: approval.fence_epoch,
            by_device: host,
            decision: Decision::Selected(option),
        };
        let failed = self.tx.clone();
        tokio::spawn(async move {
            if let Err(e) = link.call(request).await {
                let _ = failed.send(Happened::Undecided(request_id, feed::describe(&e)));
            }
        });
    }

    /// Stops `session`'s agent after whatever was typed for it before.
    fn stop(&mut self, session: SessionId, links: &Links, desk: &mut Desk) {
        let Some((_, link)) = links.get(&session).cloned() else {
            return desk.trouble("no worker runs this session".to_owned());
        };
        // In order with what this batch typed.
        self.held.push((
            session,
            Typed {
                link,
                request: WorkerRequest::Shutdown,
                submission: None,
            },
        ));
    }

    /// Sends what was typed for `session`, after whatever was typed for it
    /// before: refused, it goes back to the input.
    fn send_typed(
        &mut self,
        session: SessionId,
        submission: kept::Submission,
        request: WorkerRequest,
        links: &Links,
        desk: &mut Desk,
    ) {
        let Some((_, link)) = links.get(&session).cloned() else {
            let effects = desk.unsent(session, submission, "no worker runs this session", false);
            return self.carry_all(effects, links, desk);
        };
        // In order with a stop this batch asked for.
        self.held.push((
            session,
            Typed {
                link,
                request,
                submission: Some(submission),
            },
        ));
    }

    /// Sends what this batch asked to, in the order asked.
    fn send_held(&mut self) {
        for (session, typed) in std::mem::take(&mut self.held) {
            self.enqueue(session, typed);
        }
    }

    /// Puts `typed` in `session`'s queue, sent after what is before it.
    fn enqueue(&mut self, session: SessionId, typed: Typed) {
        let tx = self.tx.clone();
        let queue = self.queues.entry(session).or_insert_with(|| {
            let (queue, jobs) = mpsc::unbounded_channel();
            tokio::spawn(send_in_order(session, jobs, tx));
            queue
        });
        let _ = queue.send(typed);
    }
}

/// A session's changes as they are now: the state they are of, and the
/// files.
fn list_changes(source: &ChangesSource) -> Result<(String, Vec<FileChange>), String> {
    let dir = Path::new(&source.dir);
    let at = match &source.landed {
        Some(landed) => landed.clone(),
        None => vcs::state(dir).map_err(|e| format!("The workspace cannot be read: {e}"))?,
    };
    let files = vcs::changes(dir, &source.base, &at)
        .map_err(|e| format!("Its changes cannot be read: {e}"))?;
    Ok((at, files))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channels<T>() -> (mpsc::UnboundedSender<T>, mpsc::UnboundedSender<T>, Inbox<T>) {
        let (keys, typed) = mpsc::unbounded_channel();
        let (others, rest) = mpsc::unbounded_channel();
        (keys, others, Inbox { typed, rest })
    }

    /// Past its frame, the batch ends with more still waiting.
    #[tokio::test(start_paused = true)]
    async fn a_steady_stream_never_holds_a_frame_back() {
        let (_keys, others, mut inbox) = channels();
        for i in 0..100 {
            others.send(i).unwrap();
        }
        let due = tokio::time::Instant::now() + FRAME_EVERY;
        assert_eq!(inbox.before(due).await, Some(0));
        tokio::time::advance(FRAME_EVERY).await;
        assert_eq!(inbox.before(due).await, None, "the frame waited");
        // Nothing waiting: the frame comes when due.
        let (_keys, _others, mut empty) = channels::<u8>();
        let due = tokio::time::Instant::now() + FRAME_EVERY;
        assert_eq!(empty.before(due).await, None);
        assert!(tokio::time::Instant::now() >= due);
    }

    /// A key typed behind a flood is taken before any of it.
    #[tokio::test(start_paused = true)]
    async fn a_key_never_waits_behind_output() {
        let (keys, others, mut inbox) = channels();
        for i in 0..10_000 {
            others.send(i).unwrap();
        }
        keys.send(-1).unwrap();
        assert_eq!(inbox.next().await, Some(-1));
        let due = tokio::time::Instant::now() + FRAME_EVERY;
        assert_eq!(inbox.before(due).await, Some(0));
        keys.send(-2).unwrap();
        assert_eq!(inbox.before(due).await, Some(-2));
        // Both closed and empty: nothing more.
        drop((keys, others));
        let mut left = 0;
        while inbox.next().await.is_some() {
            left += 1;
        }
        assert_eq!(left, 9_999);
    }

    /// Each save is a new file, never over another, and says where.
    #[test]
    fn what_is_saved_is_a_new_file_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let first = save_text(&dir.path().join("saved"), "one", "md").unwrap();
        let second = save_text(&dir.path().join("saved"), "two", "txt").unwrap();
        assert_ne!(first, second);
        let extension = |p: &str| {
            Path::new(p)
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
        };
        assert_eq!(extension(&first).as_deref(), Some("md"));
        assert_eq!(extension(&second).as_deref(), Some("txt"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "two");
    }
}
