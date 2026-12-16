//! The engines' thread on the desk's own plumbing: a fake runtime's
//! output through the shells to it, and what it shows.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_ports::{RunSpec, TermInfo, TerminalRuntime as _};
use desktop_tui::shells::Shells;
use desktop_tui::vt::{QUIET, SETTLE_MAX, Shown, Vt};
use testkit::FakeTerminalRuntime;
use tokio::sync::mpsc;

/// What the engines showed, and when.
type Heard = mpsc::UnboundedReceiver<(Instant, Shown)>;

struct Plumbing {
    runtime: FakeTerminalRuntime,
    shells: Shells<FakeTerminalRuntime>,
    vt: Vt,
    heard: Heard,
    _news: mpsc::UnboundedReceiver<desktop_tui::shells::News>,
}

fn plumbing() -> Plumbing {
    let runtime = FakeTerminalRuntime::default();
    let (tx, heard) = mpsc::unbounded_channel();
    let tx = Mutex::new(tx);
    let vt = Vt::start(
        term_herdr::PROFILE,
        term_vt::DEFAULT_SCROLLBACK,
        move |shown| {
            let _ = tx.lock().unwrap().send((Instant::now(), shown));
        },
    )
    .unwrap();
    let (news_tx, news) = mpsc::unbounded_channel();
    let seen = vt.clone();
    let shells = Shells::start(runtime.clone(), news_tx, Arc::new(move |s| seen.seen(s)));
    Plumbing {
        runtime,
        shells,
        vt,
        heard,
        _news: news,
    }
}

async fn running(runtime: &FakeTerminalRuntime) -> TermInfo {
    runtime
        .run(RunSpec {
            argv: vec!["sh".to_owned()],
            cwd: "/".to_owned(),
            env: std::collections::BTreeMap::new(),
            labels: std::collections::BTreeMap::new(),
            cols: 20,
            rows: 4,
        })
        .await
        .unwrap()
}

/// The next screen shown, and when.
async fn screen(heard: &mut Heard) -> (Instant, u64, String) {
    loop {
        let (at, shown) = tokio::time::timeout(Duration::from_secs(5), heard.recv())
            .await
            .expect("a screen in time")
            .expect("the engines run");
        if let Shown::Screen { attach, screen, .. } = shown {
            let text = screen
                .lines
                .iter()
                .map(testkit::contract::row_text)
                .collect::<Vec<_>>()
                .join("\n");
            return (at, attach, text);
        }
    }
}

/// Watched through the desk's order: the engine kept, then attached.
async fn watch(p: &mut Plumbing, info: &TermInfo, attach: u64) {
    p.vt.keep([(info.id, (attach, true))].into());
    p.shells.attach(info.id, attach, info.created_ms);
    // Attached: the fake's size comes first.
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// No screen is shown while output comes on its heels: only once it
/// paused for [`QUIET`], with all of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_screen_shows_once_output_pauses() {
    let mut p = plumbing();
    let info = running(&p.runtime).await;
    watch(&mut p, &info, 1).await;
    p.runtime.emit(info.id, b"one ");
    let last = Instant::now();
    p.runtime.emit(info.id, b"two");
    let (at, attach, text) = screen(&mut p.heard).await;
    assert_eq!(attach, 1);
    assert!(at >= last + QUIET, "shown {:?} after", at - last);
    assert!(text.contains("one two"), "{text}");
}

/// Output that never pauses still gets its screen, at most
/// [`SETTLE_MAX`] after it began (with room for a busy machine).
#[tokio::test(flavor = "multi_thread")]
async fn output_that_never_pauses_still_shows() {
    let mut p = plumbing();
    let info = running(&p.runtime).await;
    watch(&mut p, &info, 1).await;
    let runtime = p.runtime.clone();
    let id = info.id;
    let pouring = tokio::spawn(async move {
        loop {
            runtime.emit(id, b"x");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    let began = Instant::now();
    let (at, _, _) = screen(&mut p.heard).await;
    pouring.abort();
    assert!(at - began < SETTLE_MAX * 4, "shown {:?} after", at - began);
}

/// Another attachment of the terminal gets an engine of its own: what the
/// earlier one showed is never shown as the new one's.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_has_an_engine_of_its_own() {
    let mut p = plumbing();
    let info = running(&p.runtime).await;
    watch(&mut p, &info, 1).await;
    p.runtime.emit(info.id, b"first");
    assert!(screen(&mut p.heard).await.2.contains("first"));
    p.shells.detach(info.id);
    watch(&mut p, &info, 2).await;
    p.runtime.emit(info.id, b"second");
    let (_, attach, text) = screen(&mut p.heard).await;
    assert_eq!(attach, 2);
    assert!(text.contains("second"), "{text}");
    assert!(!text.contains("first"), "{text}");
}

/// A hidden terminal's output is taken in and no screen of it is told;
/// shown again, its screen as it is now comes at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_terminal_takes_its_output_in_and_shows_it_when_shown() {
    let mut p = plumbing();
    let info = running(&p.runtime).await;
    watch(&mut p, &info, 1).await;
    p.runtime.emit(info.id, b"seen ");
    assert!(screen(&mut p.heard).await.2.contains("seen"));
    p.vt.keep([(info.id, (1, false))].into());
    tokio::time::sleep(Duration::from_millis(20)).await;
    p.runtime.emit(info.id, b"unseen");
    tokio::time::sleep(SETTLE_MAX * 2).await;
    while let Ok((_, shown)) = p.heard.try_recv() {
        assert!(!matches!(shown, Shown::Screen { .. }), "told while hidden");
    }
    let revealed = Instant::now();
    p.vt.keep([(info.id, (1, true))].into());
    let (at, attach, text) = screen(&mut p.heard).await;
    assert_eq!(attach, 1);
    assert!(text.contains("seen unseen"), "{text}");
    assert!(
        at - revealed < SETTLE_MAX,
        "shown {:?} after",
        at - revealed
    );
}
