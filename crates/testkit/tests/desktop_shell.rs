//! A shell in a desk's pane on a real hc: started by the prefix's command,
//! typed into through the desk's own key handling, and its screen read
//! from the desktop's engines' thread, as the desktop's loop does it.

#[path = "../../term-herdr/tests/common/isolated.rs"]
mod isolated;

use std::collections::BTreeMap;
use std::time::Duration;

use core_ports::{RunSpec, TerminalRuntime as _};
use desktop_tui::model::{Desk, Effect, Focus};
use desktop_tui::shells::{News, Shells};
use desktop_tui::vt::{Shown, Vt};
use isolated::Isolated;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use term_herdr::HerdrRuntime;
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
    vt: Vt,
    shown: mpsc::UnboundedReceiver<Shown>,
    cwd: String,
    /// hc itself, to read the screen when the desktop's differs.
    hc: HerdrRuntime,
    /// What the desk asked to save, and what the engines saved.
    saved: Vec<String>,
    /// Where the engines save a terminal's text.
    saves: tempfile::TempDir,
    /// Read-backs asked for, each once.
    read: std::collections::BTreeSet<(core_schema::ids::TermId, u64)>,
}

impl Loop {
    fn carry_out(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::RunShell { cwd, argv } => self.shells.run(RunSpec {
                    argv,
                    cwd: cwd.unwrap_or_else(|| self.cwd.clone()),
                    env: BTreeMap::new(),
                    labels: BTreeMap::new(),
                    cols: 60,
                    rows: 12,
                }),
                Effect::ShellInput { term, bytes } => self.shells.input(term, bytes).unwrap(),
                Effect::ShellRelease {
                    term,
                    attach,
                    bytes,
                } => self.shells.release(term, attach, bytes).unwrap(),
                Effect::TermRows {
                    term,
                    attach,
                    generation,
                    from,
                    count,
                } => self.vt.rows(term, attach, generation, from, count),
                Effect::TermFind { term, attach, find } => self.vt.find(term, attach, find),
                Effect::TermExport {
                    job,
                    term,
                    attach,
                    export,
                } => self
                    .vt
                    .export(job, term, attach, export, self.saves.path().to_owned()),
                Effect::Export { text, .. } => self.saved.push(text),
                other => panic!("not the terminals' effect: {other:?}"),
            }
        }
        // Watched as the desk shows them, their engines kept first.
        self.vt.keep(self.desk.engines());
        let wanted = self.desk.watched();
        for (term, attach) in self.shells.attached() {
            if wanted.get(&term).map(|(a, _)| *a) != Some(attach) {
                self.shells.detach(term);
            }
        }
        for (term, (attach, created_ms)) in wanted {
            if self.shells.attached().get(&term) != Some(&attach) {
                self.shells.attach(term, attach, created_ms);
            }
        }
        for (term, (attach, cols, rows)) in self.desk.read_backs() {
            if self.read.insert((term, attach)) {
                self.shells.read_back(term, attach, cols, rows);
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
    /// joined up again as hc reads it; in copy mode, its view's.
    fn lines(&self) -> Vec<String> {
        if let Some(copying) = &self.desk.copying {
            return (copying.top..copying.top + u64::from(copying.height()))
                .map(|id| {
                    copying
                        .row(id)
                        .map_or_else(String::new, |(row, _)| row_text(row).trim_end().to_owned())
                })
                .collect();
        }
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
            self.hear(what, deadline).await;
        }
    }

    /// Takes news in until the desk passes `done`.
    async fn until_desk(&mut self, what: &str, done: impl Fn(&Desk) -> bool) {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while !done(&self.desk) {
            self.hear(what, deadline).await;
        }
    }

    /// Takes news in until the desk asks to save something.
    async fn until_saved(&mut self) -> String {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while self.saved.is_empty() {
            self.hear("its text read to save", deadline).await;
        }
        self.saved.remove(0)
    }

    /// Takes in one piece of news, or fails saying it was waiting for
    /// `what`.
    async fn hear(&mut self, what: &str, deadline: tokio::time::Instant) {
        {
            let heard = tokio::time::timeout_at(deadline, async {
                tokio::select! {
                    news = self.news.recv() => Ok(news.expect("the shells run")),
                    shown = self.shown.recv() => Err(shown.expect("the engines run")),
                }
            });
            let Ok(heard) = heard.await else {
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
            match heard {
                Err(Shown::Screen {
                    term,
                    attach,
                    screen,
                }) => {
                    self.desk.screen(term, attach, *screen);
                }
                Err(Shown::Rows { term, attach, read }) => {
                    let effects = self.desk.rows_read(term, attach, read);
                    self.carry_out(effects);
                }
                Err(Shown::Found {
                    term,
                    attach,
                    ticket,
                    found,
                }) => {
                    let effects = self.desk.term_found(term, attach, ticket, found);
                    self.carry_out(effects);
                }
                Err(Shown::Exported { job, text, .. }) => {
                    if let Ok((path, _)) = &text {
                        self.saved.push(std::fs::read_to_string(path).unwrap());
                    }
                    let effects = self.desk.term_exported(job, text);
                    self.carry_out(effects);
                }
                Err(Shown::Silent { term, attach }) => self.desk.silent(term, attach),
                Err(Shown::Pixels { .. }) => {}
                Ok(news) => {
                    let effects = self.desk.terms_news(news);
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
    let (shown_tx, shown) = mpsc::unbounded_channel();
    let vt = Vt::start(term_herdr::PROFILE, term_vt::DEFAULT_SCROLLBACK, move |s| {
        let _ = shown_tx.send(s);
    })
    .unwrap();
    let seen = vt.clone();
    let mut run = Loop {
        desk: Desk::default(),
        shells: Shells::start(
            HerdrRuntime::new(core.command.clone()),
            tx,
            std::sync::Arc::new(move |s| seen.seen(s)),
        ),
        news,
        vt,
        shown,
        cwd: core.root().to_string_lossy().into_owned(),
        hc: HerdrRuntime::new(core.command.clone()),
        saved: Vec::new(),
        saves: tempfile::tempdir().unwrap(),
        read: std::collections::BTreeSet::new(),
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

    // Out of sight in another tab, it stays watched through the same
    // attachment, what it prints meanwhile taken in; back, it shows.
    let watched = run.desk.watched();
    run.typed(if cfg!(windows) {
        "Start-Sleep -Milliseconds 500; echo later-7"
    } else {
        "sleep 0.5; echo later-7"
    });
    run.prefixed('c');
    assert_eq!(run.desk.watched(), watched);
    assert_eq!(run.lines(), Vec::<String>::new());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    run.prefixed('1');
    run.until_shown("later-7", 2).await;

    history(&mut run).await;
    ending(&mut run).await;
}

/// Rows printed past the screen are read back, found, copied and saved.
async fn history(run: &mut Loop) {
    // Rows printed past the screen are read back in copy mode: the
    // history hc seeded and the engine kept, paged from its thread.
    run.typed(if cfg!(windows) {
        "1..400 | % { \"row-$_.\" }"
    } else {
        "for i in $(seq 400); do echo row-$i.; done"
    });
    run.until_shown("row-400.", 1).await;
    run.prefixed('[');
    assert_eq!(run.desk.focus, Focus::Copy);
    // Scrolled off: only history has it.
    assert!(!run.lines().iter().any(|l| l == "row-17."));
    // Found upward in the history the engine keeps: the view goes to it.
    run.key(key(KeyCode::Char('?')));
    run.typed("row-17.");
    run.until("row-17. found", |lines| {
        lines.iter().any(|l| l == "row-17.")
    })
    .await;
    let copying = run.desk.copying.as_ref().unwrap();
    assert_eq!(copying.cursor.1, 0);
    assert!(copying.hit.is_some());
    run.key(key(KeyCode::Char('g')));
    run.until("row-1. read back from history", |lines| {
        lines.iter().any(|l| l == "row-1.")
    })
    .await;
    // Its lines are copied whole: down to row-3, from where row-1 is.
    let at = run.lines().iter().position(|l| l == "row-1.").unwrap();
    let top = run.desk.copying.as_ref().unwrap().top;
    run.key(key(KeyCode::Char('H')));
    for _ in 0..at {
        run.key(key(KeyCode::Char('j')));
    }
    assert_eq!(run.desk.copying.as_ref().unwrap().cursor.0, top + at as u64);
    run.key(key(KeyCode::Char('V')));
    run.key(key(KeyCode::Char('j')));
    run.key(key(KeyCode::Char('j')));
    assert_eq!(
        run.desk.key(key(KeyCode::Char('y'))),
        [Effect::Copy("row-1.\nrow-2.\nrow-3.".to_owned())]
    );
    // Nothing typed went to the shell meanwhile; q gives it the keys back.
    run.key(key(KeyCode::Char('q')));
    assert_eq!(run.desk.focus, Focus::Shell);

    // Everything it keeps, saved: the history the engine reads back, then
    // the screen.
    run.prefixed('E');
    let saved = run.until_saved().await;
    let rows: Vec<&str> = saved.lines().filter(|l| l.starts_with("row-")).collect();
    let all: Vec<String> = (1..=400).map(|i| format!("row-{i}.")).collect();
    assert_eq!(rows, all);
}

/// It ends out of sight, then a desk opened afresh reads it back.
async fn ending(run: &mut Loop) {
    // It ends out of sight: back, its last screen shows, as it ended.
    let term = run.desk.focused_term().unwrap();
    run.prefixed('c');
    run.prefixed('1');
    run.typed("exit 3");
    run.prefixed('c');
    run.until_desk("its end", |desk| {
        desk.terms.iter().any(|t| t.id == term && !Desk::is_live(t))
            && desk.screens[&term].ended.is_some()
    })
    .await;
    run.prefixed('1');
    assert!(run.lines().iter().any(|l| l == "row-400."));
    // A desk opened afresh on it: ended before it was shown, its text is
    // read back from hc into an engine of its own, never watched.
    let kept = run.desk.kept();
    let terms = run.desk.terms.clone();
    run.vt.keep(BTreeMap::new());
    run.desk = Desk::default();
    run.desk.restore(kept);
    let effects = run.desk.terms_news(News::Listed(terms));
    run.carry_out(effects);
    let shell = &run.desk.screens[&term];
    assert!(shell.read.is_some() && shell.ended.is_some());
    assert_eq!(run.desk.watched().get(&term), None);
    run.until_shown("row-400.", 1).await;
    // Its text, read back, is copy mode's like any other's.
    run.prefixed('[');
    assert_eq!(run.desk.focus, Focus::Copy);
}
