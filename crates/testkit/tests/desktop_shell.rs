//! The desktop's shell pane on a real hc: a shell started from the list,
//! typed into through the desktop's own key handling, and its screen read
//! from the desktop's engine, as the desktop's loop does it.

#[path = "../../term-herdr/tests/common/isolated.rs"]
mod isolated;

use std::collections::BTreeMap;
use std::time::Duration;

use core_ports::{RunSpec, VtEngine as _};
use desktop_tui::model::{Desk, Effect, Focus};
use desktop_tui::shells::{News, Shells};
use isolated::Isolated;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use term_herdr::HerdrRuntime;
use term_vt::GhosttyEngine;
use testkit::contract::row_text;
use tokio::sync::mpsc;

const PATIENCE: Duration = Duration::from_secs(60);

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The desktop's loop, cut down to the terminals.
struct Loop {
    desk: Desk,
    shells: Shells<HerdrRuntime>,
    news: mpsc::UnboundedReceiver<News>,
    engine: Option<GhosttyEngine>,
    cwd: String,
}

impl Loop {
    fn carry_out(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Attach(term) => {
                    self.shells.attach(term);
                    self.engine = None;
                }
                Effect::RunShell => self.shells.run(RunSpec {
                    argv: Vec::new(),
                    cwd: self.cwd.clone(),
                    env: BTreeMap::new(),
                    labels: BTreeMap::new(),
                    cols: 60,
                    rows: 12,
                }),
                Effect::ShellInput(bytes) => self.shells.input(bytes),
                other => panic!("not the terminals' effect: {other:?}"),
            }
        }
    }

    fn key(&mut self, key: KeyEvent) {
        let effects = self.desk.key(key);
        self.carry_out(effects);
    }

    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            self.key(key(KeyCode::Char(c)));
        }
        self.key(key(KeyCode::Enter));
    }

    /// The watched screen's rows as text.
    fn lines(&self) -> Vec<String> {
        self.desk
            .shell
            .as_ref()
            .and_then(|s| s.screen.as_ref())
            .map_or_else(Vec::new, |screen| {
                screen.lines.iter().map(row_text).collect()
            })
    }

    /// Takes news in until the screen's rows pass `done`.
    async fn until(&mut self, what: &str, done: impl Fn(&[String]) -> bool) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while !done(&self.lines()) {
            let Ok(news) = tokio::time::timeout_at(deadline, self.news.recv()).await else {
                panic!(
                    "never {what}; the screen shows\n{}",
                    self.lines().join("\n").trim_end()
                );
            };
            match news.expect("the shells run") {
                News::Output(term, bytes) => {
                    if let Some(engine) = self.engine.as_mut() {
                        engine.feed(&bytes);
                        let screen = engine.snapshot();
                        self.desk.screen(term, screen);
                    }
                }
                News::Resized { term, cols, rows } => match self.engine.as_mut() {
                    Some(engine) => engine.resize(cols, rows),
                    None => self.engine = Some(GhosttyEngine::new(term, cols, rows)),
                },
                other => {
                    let effects = self.desk.terms_news(other);
                    self.carry_out(effects);
                }
            }
        }
    }

    /// Until `wanted` is on `rows` rows.
    async fn until_shown(&mut self, wanted: &str, rows: usize) {
        self.until(&format!("{wanted:?} on {rows} rows"), |lines| {
            lines.iter().filter(|l| l.contains(wanted)).count() >= rows
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_started_from_the_desktop_runs_what_is_typed() {
    let core = Isolated::start("desk");
    let (tx, news) = mpsc::unbounded_channel();
    let mut run = Loop {
        desk: Desk::default(),
        shells: Shells::start(HerdrRuntime::new(core.command.clone()), tx),
        news,
        engine: None,
        cwd: core.root().to_string_lossy().into_owned(),
    };
    run.key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
    // "New shell" is the last entry, and the only one.
    run.key(key(KeyCode::End));
    run.key(key(KeyCode::Enter));
    // Typed once the shell shows something: its prompt.
    run.until("a prompt", |lines| {
        lines.iter().any(|l| !l.trim().is_empty())
    })
    .await;
    assert_eq!(run.desk.focus, Focus::Shell);
    // Every shell has it: the command line, then what it printed.
    run.typed("echo desk-42");
    run.until_shown("desk-42", 2).await;

    // Left and attached again: the screen comes back whole.
    run.key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::CONTROL));
    let term = run.desk.shell.as_ref().expect("watched").term;
    run.desk.shell = None;
    run.desk.term_cursor = run
        .desk
        .terms
        .iter()
        .position(|t| t.id == term)
        .expect("listed");
    run.key(key(KeyCode::Enter));
    run.until_shown("desk-42", 2).await;
}
