//! A shell in a desk's pane on a real hc: started by the prefix's command,
//! typed into through the desk's own key handling, and its screen read
//! from the desktop's engine, as the desktop's loop does it.

#[path = "../../term-herdr/tests/common/isolated.rs"]
mod isolated;

use std::collections::BTreeMap;
use std::time::Duration;

use core_ports::{RunSpec, TerminalRuntime as _, VtEngine as _};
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
    /// The engine of the terminal watched, and its attachment.
    engine: Option<(u64, GhosttyEngine)>,
    cwd: String,
    /// hc itself, to read the screen when the desktop's differs.
    hc: HerdrRuntime,
}

impl Loop {
    fn carry_out(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::RunShell { cwd } => self.shells.run(RunSpec {
                    argv: Vec::new(),
                    cwd: cwd.unwrap_or_else(|| self.cwd.clone()),
                    env: BTreeMap::new(),
                    labels: BTreeMap::new(),
                    cols: 60,
                    rows: 12,
                }),
                Effect::ShellInput { term, bytes } => self.shells.input(term, bytes),
                other => panic!("not the terminals' effect: {other:?}"),
            }
        }
        // Watched as the desk shows them; each attachment a new engine.
        let wanted = self.desk.watched();
        for (term, attach) in self.shells.attached() {
            if wanted.get(&term) != Some(&attach) {
                self.shells.detach(term);
                self.engine = None;
            }
        }
        for (term, attach) in wanted {
            if self.shells.attached().get(&term) != Some(&attach) {
                self.shells.attach(term, attach);
                self.engine = None;
            }
        }
    }

    /// The prefix, then `c`.
    fn prefixed(&mut self, c: char) {
        self.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        self.key(key(KeyCode::Char(c)));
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

    /// The watched screen's lines as text, a line the terminal wrapped
    /// joined up again as hc reads it.
    fn lines(&self) -> Vec<String> {
        let Some(screen) = self
            .desk
            .focused_term()
            .and_then(|t| self.desk.screens.get(&t))
            .and_then(|s| s.screen.as_ref())
        else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let mut line = String::new();
        for row in &screen.lines {
            let text = row_text(row);
            if row.wrapped {
                line.push_str(&text);
            } else {
                line.push_str(text.trim_end());
                lines.push(std::mem::take(&mut line));
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }

    /// Takes news in until the screen's rows pass `done`.
    async fn until(&mut self, what: &str, done: impl Fn(&[String]) -> bool) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while !done(&self.lines()) {
            let Ok(news) = tokio::time::timeout_at(deadline, self.news.recv()).await else {
                let read = match self.desk.focused_term() {
                    Some(term) => self
                        .hc
                        .read(term, 0)
                        .await
                        .unwrap_or_else(|e| e.to_string()),
                    None => String::new(),
                };
                panic!(
                    "never {what}; the screen shows\n{}\nwhile hc reads\n{}",
                    self.lines().join("\n").trim_end(),
                    read.trim_end()
                );
            };
            match news.expect("the shells run") {
                News::Output(term, attach, output) => {
                    if let Some((_, engine)) = self.engine.as_mut().filter(|(a, _)| *a == attach) {
                        engine.feed(&output.bytes);
                        let screen = engine.snapshot();
                        self.desk.screen(term, screen);
                    }
                }
                News::Repaint(term, attach, output) => {
                    if let Some((_, engine)) = self.engine.as_mut().filter(|(a, _)| *a == attach) {
                        engine.repaint(&output.bytes);
                        let screen = engine.snapshot();
                        self.desk.screen(term, screen);
                    }
                }
                News::Resized {
                    term,
                    attach,
                    cols,
                    rows,
                } => match self.engine.as_mut().filter(|(a, _)| *a == attach) {
                    Some((_, engine)) => engine.resize(cols, rows),
                    None => {
                        self.engine = Some((
                            attach,
                            GhosttyEngine::new(
                                term,
                                cols,
                                rows,
                                term_vt::Config::new(term_herdr::PROFILE),
                            ),
                        ));
                    }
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
        hc: HerdrRuntime::new(core.command.clone()),
    };
    // A shell for the desk's empty pane.
    run.prefixed('t');
    // Typed once the shell shows something: its prompt.
    run.until("a prompt", |lines| {
        lines.iter().any(|l| !l.trim().is_empty())
    })
    .await;
    assert_eq!(run.desk.focus, Focus::Shell);
    // Every shell has it: the command line, then what it printed.
    run.typed("echo desk-42");
    run.until_shown("desk-42", 2).await;

    // Out of sight in another tab, it is let go of; back, it is watched
    // afresh and its screen comes back whole.
    run.prefixed('c');
    assert!(run.desk.watched().is_empty());
    assert_eq!(run.lines(), Vec::<String>::new());
    run.prefixed('1');
    run.until_shown("desk-42", 2).await;
}
