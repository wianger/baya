//! Sessions' lifecycle from the desk (round M, M5), fed by hand: what is
//! asked of collied, what shows meanwhile, and what each answer does.

use core_ports::SessionOrigin;
use core_schema::collab::{Workspace, WorkspaceMode};
use core_schema::control::{
    AgentSession, Importable, NewSession, Place, Refusal, Refused, Reply, Request,
};
use core_schema::event::{BlockContent, Event, Persisted};
use core_schema::ids::{Seq, SessionId, TurnId, UnixMillis};
use core_schema::prompt::Part;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use desktop_tui::collied::Heard;
use desktop_tui::feed::{Loaded, Update};
use desktop_tui::lifecycle::{Field, Sheet, look};
use desktop_tui::model::{Desk, Effect, Focus};
use desktop_tui::panes::Leaf;

/// No effect at all.
const NONE: [Effect; 0] = [];

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The desk as its loop drives it: after each event, what it keeps is
/// handed to the journal and written, and what waited for that goes.
trait Looped {
    fn step(&mut self, key: KeyEvent) -> Vec<Effect>;
    fn journal(&mut self) -> Vec<Effect>;
}

impl Looped for Desk {
    fn step(&mut self, key: KeyEvent) -> Vec<Effect> {
        let mut effects = self.key(key);
        effects.extend(Looped::journal(self));
        effects
    }

    fn journal(&mut self) -> Vec<Effect> {
        static REV: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let rev = REV.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut effects = self.covered(rev);
        effects.extend(self.journaled(rev, Ok(())));
        effects
    }
}

fn prefixed(desk: &mut Desk, c: char) -> Vec<Effect> {
    desk.step(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
    desk.step(key(KeyCode::Char(c)))
}

fn typed(desk: &mut Desk, text: &str) -> Vec<Effect> {
    text.chars()
        .flat_map(|c| desk.step(key(KeyCode::Char(c))))
        .collect()
}

/// A desk that has read the host through and reached a ready collied
/// with `agents`, started in `here`.
fn ready(agents: &[&str], here: &str) -> Desk {
    let mut desk = Desk::default();
    here.clone_into(&mut desk.here);
    desk.update(Update::Ready, UnixMillis(0));
    desk.heard(Heard::Up);
    desk.heard(Heard::Agents(
        agents.iter().map(|a| (*a).to_owned()).collect(),
    ));
    desk.heard(Heard::Repos(Vec::new()));
    desk.heard(Heard::Ready);
    desk
}

/// The one ask among `effects`.
fn asked(effects: &[Effect]) -> (u64, Request) {
    let asks: Vec<_> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Ask { asked, request } => Some((*asked, request.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(asks.len(), 1, "{effects:?}");
    asks.into_iter().next().unwrap()
}

/// Looks at the folder as the loop would.
fn looked(desk: &mut Desk, effects: &[Effect]) {
    for effect in effects {
        if let Effect::Look { asked, typed } = effect {
            desk.looked(*asked, look(typed));
        }
    }
}

fn created(request: &Request) -> &NewSession {
    match request {
        Request::Create(new) => new,
        other => panic!("not a create: {other:?}"),
    }
}

fn session_in(n: u8, dir: &str, events: Vec<Event>) -> Update {
    session_with(SessionId([n; 16]), dir, events)
}

fn session_with(session: SessionId, dir: &str, events: Vec<Event>) -> Update {
    let origin = SessionOrigin {
        session,
        agent: "echo".to_owned(),
        workspace: Workspace {
            mode: WorkspaceMode::Worktree,
            path: dir.to_owned(),
            base: None,
            dirs: Vec::new(),
            source: None,
        },
        parent: None,
        budget: None,
        run: None,
        created_at: UnixMillis(1),
    };
    let log = events
        .into_iter()
        .zip(1..)
        .map(|(event, seq)| Persisted {
            created_seq: Seq(seq),
            updated_seq: Seq(seq),
            event,
        })
        .collect();
    Update::Loaded(Box::new(Loaded::new(origin, log, UnixMillis(1))))
}

#[test]
fn the_lifecycle_waits_for_collied_and_says_why() {
    use desktop_tui::commands::Command;
    let mut desk = Desk::default();
    desk.update(Update::Ready, UnixMillis(0));
    assert_eq!(
        desk.unavailable(Command::NewSession).as_deref(),
        Some("collied is being reached")
    );
    desk.heard(Heard::Down(
        "collied is not running on this computer".to_owned(),
    ));
    assert_eq!(
        desk.unavailable(Command::Import).as_deref(),
        Some("collied is not running on this computer")
    );
    // Asked anyway: said, nothing asked.
    assert_eq!(prefixed(&mut desk, 'a'), NONE);
    assert!(desk.troubles.last().unwrap().text.contains("not running"));
    desk.heard(Heard::Up);
    assert_eq!(
        desk.unavailable(Command::NewSession).as_deref(),
        Some("collied is still finding its workers")
    );
    desk.heard(Heard::Agents(Vec::new()));
    desk.heard(Heard::Ready);
    let why = desk.unavailable(Command::NewSession).unwrap();
    assert!(why.starts_with("no agent is configured"), "{why}");
    desk.heard(Heard::Agents(vec!["echo".to_owned()]));
    assert_eq!(desk.unavailable(Command::NewSession), None);
    // Session commands need a session in the pane.
    assert_eq!(
        desk.unavailable(Command::Rename).as_deref(),
        Some("no session in this pane")
    );
}

#[test]
fn a_new_session_is_asked_once_and_shows_until_its_log_is_read() {
    let here = tempfile::tempdir().unwrap();
    let here_path = here.path().to_str().unwrap().to_owned();
    let mut desk = ready(&["echo", "claude"], &here_path);
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    assert_eq!(desk.focus, Focus::Lifecycle);
    typed(&mut desk, "fix the build");
    let effects = desk.step(key(KeyCode::Enter));
    let (created_ask, request) = asked(&effects);
    let new = created(&request).clone();
    assert_eq!(new.agent, "echo");
    assert_eq!(
        new.place,
        Place::Directory {
            path: here_path.clone()
        }
    );
    assert_eq!(
        new.prompt,
        vec![Part::Block(BlockContent::Text("fix the build".to_owned()))]
    );
    // It shows at once in the pane, as starting.
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(new.session));
    assert!(desk.lifecycle.coming.contains_key(&new.session));
    assert_eq!(desk.focus, Focus::Timeline);
    // Come, the keys are in its editor.
    desk.update(
        session_with(new.session, "/src/app", Vec::new()),
        UnixMillis(2),
    );
    assert_eq!(desk.focus, Focus::Input);
    desk.heard(Heard::Replied {
        asked: created_ask,
        reply: Reply::Created {
            session: new.session,
        },
    });
    // The next form is a new session.
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_ne!(form.session, new.session);
}

#[test]
fn an_unanswered_create_asks_again_for_the_same_session() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    let (first_ask, first) = asked(&desk.step(key(KeyCode::Enter)));
    let session = created(&first).session;
    desk.heard(Heard::Unknown {
        asked: first_ask,
        why: "collied stopped".to_owned(),
    });
    let failed = desk.lifecycle.coming[&session].failed.clone().unwrap();
    assert!(
        failed.contains("asks again for this same session"),
        "{failed}"
    );
    // A late answer to it is not taken.
    desk.heard(Heard::Replied {
        asked: first_ask,
        reply: Reply::Created { session },
    });
    assert!(desk.lifecycle.coming[&session].failed.is_some());
    // Sent again from the starts that failed: the same session and first
    // prompt, which collied makes and the worker takes once.
    prefixed(&mut desk, 'A');
    let (_, again) = asked(&desk.step(key(KeyCode::Char('r'))));
    assert_eq!(created(&again), created(&first));
    assert!(desk.lifecycle.coming[&session].failed.is_none());
}

#[test]
fn a_refused_create_comes_back_to_its_form_with_why() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    typed(&mut desk, "kept");
    let (refused_ask, request) = asked(&desk.step(key(KeyCode::Enter)));
    desk.heard(Heard::Replied {
        asked: refused_ask,
        reply: Reply::Refused(Refusal::new(
            Refused::LaunchFailed,
            "the agent would not start",
        )),
    });
    let session = created(&request).session;
    assert!(
        desk.lifecycle.coming[&session]
            .failed
            .as_deref()
            .unwrap()
            .contains("the agent would not start")
    );
    // New is the draft alone; the start waits apart, with why.
    prefixed(&mut desk, 'a');
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_eq!(form.prompt.text(), "");
    typed(&mut desk, "draft");
    desk.step(key(KeyCode::Esc));
    prefixed(&mut desk, 'A');
    assert!(screen(&desk).contains("the agent would not start"));
    // Edited as new: its text under IDs of its own.
    desk.step(key(KeyCode::Char('e')));
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_eq!(form.prompt.text(), "kept");
    assert_ne!(form.session, session);
    // Put aside, the edit never takes the draft's place.
    desk.step(key(KeyCode::Esc));
    prefixed(&mut desk, 'a');
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_eq!(form.prompt.text(), "draft");
    desk.step(key(KeyCode::Esc));
    // Let go: no start waits.
    prefixed(&mut desk, 'A');
    desk.step(key(KeyCode::Char('f')));
    assert_eq!(desk.lifecycle.sheet, None);
    assert!(!desk.lifecycle.coming.contains_key(&session));
    let refused = prefixed(&mut desk, 'A');
    assert_eq!(refused, NONE);
    assert!(
        desk.troubles
            .iter()
            .any(|t| t.text.contains("no start failed"))
    );
}

#[test]
fn an_edited_form_asks_anew_and_one_being_sent_is_never_reopened() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    typed(&mut desk, "first");
    let (first_ask, first) = asked(&desk.step(key(KeyCode::Enter)));
    let first = created(&first).clone();
    // While it is being sent, New is a new form.
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_ne!(form.session, first.session);
    assert_eq!(form.prompt.text(), "");
    desk.step(key(KeyCode::Esc));
    desk.heard(Heard::Unknown {
        asked: first_ask,
        why: "collied stopped".to_owned(),
    });
    // Unanswered: edited, it asks for another session.
    prefixed(&mut desk, 'A');
    desk.step(key(KeyCode::Char('e')));
    typed(&mut desk, "!");
    let (_, second) = asked(&desk.step(key(KeyCode::Enter)));
    let second = created(&second);
    assert_ne!(second.session, first.session);
    assert!(
        !desk.lifecycle.coming.contains_key(&first.session),
        "asked anew, the first is answered by it"
    );
}

#[test]
fn enter_waits_for_the_folder_as_typed_now() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    // The folder changes: what was read of it before is of no use.
    let Some(Sheet::New(form)) = &mut desk.lifecycle.sheet else {
        panic!("no form");
    };
    form.field = Field::Folder;
    let typing = typed(&mut desk, "/");
    assert!(
        desk.step(key(KeyCode::Enter)).is_empty(),
        "nothing goes before the look"
    );
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert!(form.starting);
    // The look comes: it goes, as the folder reads now.
    let mut asks = Vec::new();
    for effect in &typing {
        if let Effect::Look { asked, typed } = effect {
            asks.extend(desk.looked(*asked, look(typed)));
        }
    }
    asks.extend(Looped::journal(&mut desk));
    let (_, request) = asked(&asks);
    let Place::Directory { path } = &created(&request).place else {
        panic!("not a directory");
    };
    assert_eq!(std::path::Path::new(path), here.path());

    // A key while waiting cancels the wait.
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    let Some(Sheet::New(form)) = &mut desk.lifecycle.sheet else {
        panic!("no form");
    };
    form.field = Field::Folder;
    let typing = typed(&mut desk, "x");
    desk.step(key(KeyCode::Enter));
    desk.step(key(KeyCode::Tab));
    for effect in &typing {
        if let Effect::Look { asked, typed } = effect {
            assert!(
                desk.looked(*asked, look(typed)).is_empty(),
                "no longer waiting"
            );
        }
    }
}

#[test]
fn a_folder_completes_and_a_worktree_needs_a_repository() {
    let top = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(top.path().join("repo/.git")).unwrap();
    std::fs::create_dir_all(top.path().join("repo/src")).unwrap();
    std::fs::create_dir(top.path().join("plain")).unwrap();
    std::fs::create_dir(top.path().join(".hidden")).unwrap();
    // Paths as this system writes them.
    let at = |rel: &str| top.path().join(rel).to_string_lossy().into_owned();
    let open = |rel: &str| format!("{}{}", at(rel), std::path::MAIN_SEPARATOR);

    let found = look(&at("re"));
    assert_eq!(found.dirs, [at("repo")]);
    assert!(!found.exists);
    assert_eq!(look(&open("")).dirs, [at("plain"), at("repo")]);
    assert_eq!(look(&at(".h")).dirs, [at(".hidden")]);
    assert_eq!(look(&at("repo/src")).repo, Some(at("repo")));
    assert_eq!(look(&at("plain")).repo, None);

    // Typed and completed in the form; a worktree of its repository.
    let mut desk = ready(&["echo"], &at("plain"));
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    desk.step(key(KeyCode::Up)); // Works
    desk.step(key(KeyCode::Right));
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert!(form.worktree, "toggled");
    // Not in a repository: refused on the form.
    assert_eq!(desk.step(key(KeyCode::Enter)), NONE);
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_eq!(
        form.error.as_deref(),
        Some("a worktree needs a folder in a repository")
    );
    desk.step(key(KeyCode::Up)); // Folder
    for _ in 0.."plain".len() {
        desk.step(key(KeyCode::Backspace));
    }
    let effects = typed(&mut desk, "re");
    looked(&mut desk, &effects);
    let effects = desk.step(key(KeyCode::Tab));
    looked(&mut desk, &effects);
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_eq!(form.folder.text(), open("repo"));
    assert_eq!(form.look.repo, Some(at("repo")));
    // A worktree asked for stays asked for, whatever was read between.
    assert!(form.worktree);
    let (_, request) = asked(&desk.step(key(KeyCode::Enter)));
    assert_eq!(
        created(&request).place,
        Place::Worktree {
            repo: at("repo"),
            base: None
        }
    );
}

#[test]
fn a_session_is_renamed_stopped_resumed_and_deleted_from_the_desk() {
    use desktop_tui::commands::Command;
    let mut desk = ready(&["echo"], "/");
    desk.update(
        session_in(
            1,
            "/w/one",
            vec![Event::StateUpdate(core_schema::event::StateField::Title(
                "agent's".to_owned(),
            ))],
        ),
        UnixMillis(1),
    );
    let one = SessionId([1; 16]);
    // The first session read fills the empty desk.
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(one));

    // Renamed: one line, or nothing to take the name back.
    prefixed(&mut desk, 'r');
    let Some(Sheet::Rename { title, .. }) = &desk.lifecycle.sheet else {
        panic!("no rename sheet");
    };
    assert_eq!(title.text(), "agent's");
    for _ in 0.."agent's".len() {
        desk.step(key(KeyCode::Backspace));
    }
    typed(&mut desk, &"x".repeat(201));
    assert_eq!(desk.step(key(KeyCode::Enter)), NONE);
    let Some(Sheet::Rename { error, title, .. }) = &mut desk.lifecycle.sheet else {
        panic!("closed on a bad title");
    };
    assert!(error.as_deref().unwrap().contains("201"));
    title.clear();
    let (asked_rename, request) = asked(&desk.step(key(KeyCode::Enter)));
    assert_eq!(
        request,
        Request::Rename {
            session: one,
            title: None
        }
    );
    desk.heard(Heard::Replied {
        asked: asked_rename,
        reply: Reply::Done,
    });
    assert_eq!(desk.note.as_deref(), Some("Renamed “agent's”."));

    // Stopped agents only resume and are deleted; a stopped one says so.
    assert_eq!(
        desk.unavailable(Command::Stop).as_deref(),
        Some("its agent is not running")
    );
    let (asked_resume, request) = asked(&prefixed(&mut desk, 'R'));
    assert_eq!(request, Request::Resume { session: one });
    assert_eq!(
        desk.unavailable(Command::Resume).as_deref(),
        Some("it is resuming")
    );
    desk.heard(Heard::NotSent {
        asked: asked_resume,
        why: "collied stopped".to_owned(),
    });
    assert!(
        desk.troubles
            .last()
            .unwrap()
            .text
            .contains("nothing was done")
    );

    // Deleted after asking, naming what stays.
    prefixed(&mut desk, 'D');
    let rows = screen(&desk);
    assert!(rows.contains("Delete “agent's”?"), "{rows}");
    assert!(rows.contains("Its worktree /w/one stays"), "{rows}");
    let (_, request) = asked(&desk.step(key(KeyCode::Char('y'))));
    assert_eq!(
        request,
        Request::Delete {
            session: one,
            stop_shells: Vec::new()
        }
    );
}

#[test]
fn a_busy_agent_is_stopped_only_after_asking() {
    let mut desk = ready(&["echo"], "/");
    desk.update(
        session_in(
            1,
            "/w/one",
            vec![Event::TurnStarted {
                turn: TurnId(1),
                at: UnixMillis(1),
            }],
        ),
        UnixMillis(1),
    );
    let one = SessionId([1; 16]);
    desk.update(
        Update::Live {
            session: one,
            generation: 1,
            link: ipc_local::worker::Link::closed(),
        },
        UnixMillis(0),
    );
    desk.update(
        Update::CaughtUp {
            session: one,
            generation: 1,
        },
        UnixMillis(0),
    );
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(one));
    assert_eq!(prefixed(&mut desk, 'S'), NONE);
    assert!(matches!(desk.lifecycle.sheet, Some(Sheet::Stop(_))));
    // Enter does nothing; n closes; asked again, y stops it.
    assert_eq!(desk.step(key(KeyCode::Enter)), NONE);
    assert!(matches!(desk.lifecycle.sheet, Some(Sheet::Stop(_))));
    assert_eq!(desk.step(key(KeyCode::Char('n'))), NONE);
    assert_eq!(desk.lifecycle.sheet, None);
    assert_ne!(desk.focus, Focus::Lifecycle);
    assert_eq!(prefixed(&mut desk, 'S'), NONE);
    assert_eq!(desk.step(key(KeyCode::Char('y'))), vec![Effect::Stop(one)]);
    assert!(desk.lifecycle.stopping.contains(&one));
}

#[test]
fn an_agents_own_sessions_are_listed_and_imported() {
    let mut desk = ready(&["echo"], "/w");
    let (listing, request) = asked(&prefixed(&mut desk, 'i'));
    assert_eq!(
        request,
        Request::Importable {
            agent: "echo".to_owned(),
            only: Some("/w".to_owned())
        }
    );
    let kept = |id: &str, title: &str, imported: Option<SessionId>| Importable {
        session: AgentSession {
            id: id.to_owned(),
            cwd: "/w".to_owned(),
            title: Some(title.to_owned()),
            updated: Some(UnixMillis(5)),
            dirs: Vec::new(),
        },
        imported,
    };
    desk.heard(Heard::Replied {
        asked: listing,
        reply: Reply::Importable {
            sessions: vec![
                kept("a", "port the parser", None),
                kept("b", "here already", Some(SessionId([9; 16]))),
            ],
            complete: true,
        },
    });
    typed(&mut desk, "parser");
    let (asked_import, request) = asked(&desk.step(key(KeyCode::Enter)));
    assert_eq!(
        request,
        Request::Import {
            agent: "echo".to_owned(),
            agent_session: "a".to_owned(),
            only: Some("/w".to_owned())
        }
    );
    let made = SessionId([3; 16]);
    desk.heard(Heard::Replied {
        asked: asked_import,
        reply: Reply::Created { session: made },
    });
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(made));
    assert!(desk.lifecycle.coming[&made].importing);

    // One already here opens instead.
    let (listing, _) = asked(&prefixed(&mut desk, 'i'));
    desk.heard(Heard::Replied {
        asked: listing,
        reply: Reply::Importable {
            sessions: vec![kept("b", "here already", Some(SessionId([9; 16])))],
            complete: true,
        },
    });
    assert_eq!(desk.step(key(KeyCode::Enter)), NONE);
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(SessionId([9; 16])));
}

/// What the desk draws on an 80 × 24 terminal, as one text.
fn screen(desk: &Desk) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| {
            desktop_tui::view::draw(frame, desk, &mut desktop_tui::view::Painter::default());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..24 {
        for x in 0..100 {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text
}

/// Live terminal `n` with Collie's `labels`.
fn shell(n: u32, labels: std::collections::BTreeMap<String, String>) -> core_ports::TermInfo {
    core_ports::TermInfo {
        id: core_schema::ids::TermId(n),
        created_ms: 1_700_000_000_000 + u64::from(n),
        name: None,
        argv: Vec::new(),
        cwd: "/w/one".into(),
        title: format!("sh{n}"),
        labels,
        cols: 80,
        rows: 24,
        status: None,
        state: core_ports::TermState::Live,
        pid: None,
        foreground: None,
    }
}

#[test]
fn a_new_sessions_shell_shows_beside_it_unless_the_desk_moved_meanwhile() {
    use core_schema::control::ShellOutcome;
    use core_schema::ids::TermId;
    use core_schema::term::TermSize;
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    desk.panes_area = Some(ratatui::layout::Rect::new(0, 0, 120, 40));
    let create = |desk: &mut Desk| {
        let effects = prefixed(desk, 'a');
        looked(desk, &effects);
        created(&asked(&desk.step(key(KeyCode::Enter))).1).clone()
    };
    let new = create(&mut desk);
    // Sized for the pane it will show in: 40% of the width, inside its
    // border.
    assert_eq!(new.shell, Some(TermSize { cols: 46, rows: 38 }));
    let focus = desk.focus;
    desk.heard(Heard::Companion {
        session: new.session,
        outcome: ShellOutcome::Opened {
            term: TermId(7),
            created: true,
        },
    });
    assert!(desk.panes.is_visible(Leaf::Terminal(TermId(7))));
    // The keys stay with the conversation.
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(new.session));
    assert_eq!(desk.focus, focus);

    // The user moved on before it came: it waits in the sidebar.
    let other = create(&mut desk);
    let focus = desk.focus;
    desk.step(key(KeyCode::Tab));
    assert_ne!(desk.focus, focus, "Tab moved nothing");
    let before = desk.panes.clone();
    desk.heard(Heard::Companion {
        session: other.session,
        outcome: ShellOutcome::Opened {
            term: TermId(8),
            created: true,
        },
    });
    assert_eq!(desk.panes, before);

    // Too late: the same.
    desk.focus = Focus::Input;
    let late = create(&mut desk);
    desk.tick(UnixMillis(desk.now.0 + 60_000));
    let before = desk.panes.clone();
    desk.heard(Heard::Companion {
        session: late.session,
        outcome: ShellOutcome::Opened {
            term: TermId(9),
            created: true,
        },
    });
    assert_eq!(desk.panes, before);

    // None could be opened: said.
    let failed = create(&mut desk);
    desk.heard(Heard::Companion {
        session: failed.session,
        outcome: ShellOutcome::Failed("no hc".to_owned()),
    });
    assert!(desk.troubles.last().unwrap().text.contains("no hc"));
}

#[test]
fn prefix_t_on_a_session_shows_its_shell_offers_a_choice_or_asks_for_one() {
    use core_ports::labels;
    use core_schema::control::ShellOutcome;
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = ready(&["echo"], "/");
    desk.root = "/data".into();
    desk.update(session_in(1, "/w/one", Vec::new()), UnixMillis(1));
    let one = SessionId([1; 16]);
    assert_eq!(desk.panes.leaf(), Leaf::Conversation(one));

    // None yet: collied is asked.
    let (asked_shell, request) = asked(&prefixed(&mut desk, 't'));
    assert_eq!(
        request,
        Request::OpenShell {
            session: one,
            size: None
        }
    );
    desk.heard(Heard::Replied {
        asked: asked_shell,
        reply: Reply::Shell(ShellOutcome::Choose(vec![TermId(3), TermId(4)])),
    });
    assert!(matches!(desk.lifecycle.sheet, Some(Sheet::Shells { .. })));
    desk.step(key(KeyCode::Down));
    assert_eq!(desk.step(key(KeyCode::Enter)), NONE);
    assert!(desk.panes.is_visible(Leaf::Terminal(TermId(4))));
    assert!(desk.panes.is_visible(Leaf::Conversation(one)));
    assert_eq!(desk.focus, Focus::Shell);

    // One live: shown where it is, nothing asked.
    desk.terms_news(News::Listed(vec![
        shell(5, labels::companion("/data", one, "c")),
        shell(6, labels::by_hand("/data", "h")),
    ]));
    desk.panes.show(Leaf::Conversation(one));
    desk.focus = Focus::Input;
    assert_eq!(prefixed(&mut desk, 't'), NONE);
    assert_eq!(desk.panes.leaf(), Leaf::Terminal(TermId(5)));
    assert_eq!(desk.focus, Focus::Shell);
}

#[test]
fn deleting_a_session_with_shells_keeps_or_stops_those_shown() {
    use core_ports::labels;
    use core_schema::control::ShellCleanup;
    use core_schema::ids::TermId;
    use desktop_tui::shells::News;
    let mut desk = ready(&["echo"], "/");
    desk.root = "/data".into();
    desk.update(session_in(1, "/w/one", Vec::new()), UnixMillis(1));
    let one = SessionId([1; 16]);
    desk.terms_news(News::Listed(vec![shell(
        5,
        labels::companion("/data", one, "c"),
    )]));
    let stop = |desk: &mut Desk, key_: char| {
        prefixed(desk, 'D');
        let rows = screen(desk);
        assert!(rows.contains("Its shells run: sh5 #5 in /w/one"), "{rows}");
        asked(&desk.step(key(KeyCode::Char(key_))))
    };
    let (_, request) = stop(&mut desk, 'y');
    assert_eq!(
        request,
        Request::Delete {
            session: one,
            stop_shells: Vec::new()
        }
    );
    let (asked_delete, request) = stop(&mut desk, 's');
    assert_eq!(
        request,
        Request::Delete {
            session: one,
            stop_shells: vec!["c".to_owned()]
        }
    );
    desk.heard(Heard::Replied {
        asked: asked_delete,
        reply: Reply::Deleted(ShellCleanup {
            stopped: vec![TermId(5)],
            kept: Vec::new(),
            failed: Vec::new(),
            unseen: None,
            uncertain: Vec::new(),
            phase: core_schema::control::CleanupPhase::Settled,
        }),
    });
    assert!(
        desk.note
            .as_deref()
            .unwrap()
            .contains("Stopped its shell 5"),
        "{:?}",
        desk.note
    );
}

/// Why a start failed shows whole on its own row, whatever the length
/// of its folder.
#[test]
fn why_a_start_failed_shows_whole_whatever_its_folder() {
    let top = tempfile::tempdir().unwrap();
    for n in 1..=100 {
        let here = top.path().join("f".repeat(n));
        std::fs::create_dir(&here).unwrap();
        let mut desk = ready(&["echo"], here.to_str().unwrap());
        let effects = prefixed(&mut desk, 'a');
        looked(&mut desk, &effects);
        let (refused_ask, _) = asked(&desk.step(key(KeyCode::Enter)));
        desk.heard(Heard::Replied {
            asked: refused_ask,
            reply: Reply::Refused(Refusal::new(
                Refused::LaunchFailed,
                "the agent would not start",
            )),
        });
        prefixed(&mut desk, 'A');
        let rows = screen(&desk);
        assert!(rows.contains("the agent would not start"), "{n}: {rows}");
    }
}

/// Shells not all seen to after a delete are said, and once the host
/// stops trying, asked for again from the commands.
#[test]
fn shells_not_seen_to_after_a_delete_are_asked_for_again() {
    use core_schema::control::{CleanupPhase, ShellCleanup};
    use core_schema::ids::TermId;
    use desktop_tui::commands::Command;
    let mut desk = ready(&["echo"], "/");
    desk.update(session_in(1, "/w/one", Vec::new()), UnixMillis(1));
    let one = SessionId([1; 16]);
    assert!(desk.unavailable(Command::RetryCleanups).is_some());
    prefixed(&mut desk, 'D');
    let (asked_delete, _) = asked(&desk.step(key(KeyCode::Char('y'))));
    let stuck = ShellCleanup {
        failed: vec![(TermId(5), "it would not exit".to_owned())],
        phase: CleanupPhase::InProgress,
        ..ShellCleanup::default()
    };
    desk.heard(Heard::Replied {
        asked: asked_delete,
        reply: Reply::Deleted(stuck.clone()),
    });
    desk.update(Update::Removed(one), UnixMillis(2));
    assert!(
        desk.troubles
            .iter()
            .any(|t| t.text.contains("tries again for a few"))
    );
    // The host gave up: said with how to ask again, by the name it had.
    desk.heard(Heard::ShellCleanup {
        session: one,
        cleanup: ShellCleanup {
            phase: CleanupPhase::Exhausted,
            ..stuck
        },
    });
    let said = &desk.troubles.last().unwrap().text;
    assert!(
        said.contains("See to deleted sessions' shells again"),
        "{said}"
    );
    assert!(said.contains("“"), "{said}");
    let effects = desk.run(Command::RetryCleanups);
    let (asked_again, request) = asked(&effects);
    assert_eq!(request, Request::RetryShellCleanup { session: one });
    desk.heard(Heard::Replied {
        asked: asked_again,
        reply: Reply::Deleted(ShellCleanup {
            stopped: vec![TermId(5)],
            ..ShellCleanup::default()
        }),
    });
    assert!(desk.lifecycle.cleanups.is_empty());
    assert!(desk.unavailable(Command::RetryCleanups).is_some());
}

#[test]
fn a_worktree_asked_for_is_never_turned_into_the_folder_itself() {
    let top = tempfile::tempdir().unwrap();
    let plain = top.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    let mut desk = ready(&["echo"], top.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    desk.step(key(KeyCode::Up)); // Works
    desk.step(key(KeyCode::Right));
    desk.step(key(KeyCode::Up)); // Folder
    let effects = typed(&mut desk, "/plain");
    // The look says it is in no repository: still a worktree, refused.
    looked(&mut desk, &effects);
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert!(form.worktree);
    assert!(screen(&desk).contains("not in a repository"));
    assert_eq!(desk.step(key(KeyCode::Enter)), NONE);
    let Some(Sheet::New(form)) = &desk.lifecycle.sheet else {
        panic!("no form");
    };
    assert_eq!(
        form.error.as_deref(),
        Some("a worktree needs a folder in a repository")
    );
}

#[test]
fn a_paste_into_a_rename_or_an_import_keeps_its_sheet() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    desk.update(session_in(1, "/src/app", Vec::new()), UnixMillis(1));
    desk.panes.show(Leaf::Conversation(SessionId([1; 16])));
    prefixed(&mut desk, 'r');
    desk.paste("a\nname");
    let Some(Sheet::Rename { title, .. }) = &desk.lifecycle.sheet else {
        panic!("the sheet went");
    };
    assert_eq!(title.text(), "a name");
    desk.step(key(KeyCode::Esc));
    prefixed(&mut desk, 'i');
    desk.paste("found");
    let Some(Sheet::Import(import)) = &desk.lifecycle.sheet else {
        panic!("the sheet went");
    };
    assert_eq!(import.query.text(), "found");
}

#[test]
fn a_start_whose_session_came_without_its_answer_settles_by_its_log() {
    use core_schema::event::PromptQueued;
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    typed(&mut desk, "go");
    let (ask, request) = asked(&desk.step(key(KeyCode::Enter)));
    let new = created(&request).clone();
    desk.heard(Heard::Unknown {
        asked: ask,
        why: "collied stopped".to_owned(),
    });
    // Its session comes, its first prompt not yet read: still waiting.
    desk.update(
        session_with(new.session, "/src/app", Vec::new()),
        UnixMillis(2),
    );
    assert!(desk.has_failed_starts());
    // The log has it: settled.
    desk.update(
        session_with(
            new.session,
            "/src/app",
            vec![Event::PromptQueued(PromptQueued {
                id: new.prompt_id,
                turn_target: TurnId(1),
                content: Vec::new(),
            })],
        ),
        UnixMillis(3),
    );
    assert!(!desk.has_failed_starts());
}

/// A form value that wraps goes on under its value column, a first
/// prompt keeps its lines, and the cursor is where its row and column are
/// measured to be, however the values above it wrapped.
#[test]
fn form_values_wrap_in_their_column_and_the_cursor_follows() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    // Works: a worktree, not in a repository, which says so at length.
    // The form opens on the first prompt: Works is the field above.
    desk.step(key(KeyCode::Up));
    desk.step(key(KeyCode::Char(' ')));
    desk.step(key(KeyCode::Down));
    typed(&mut desk, "first line");
    desk.step(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    typed(&mut desk, "second");
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(64, 24)).unwrap();
    terminal
        .draw(|frame| {
            desktop_tui::view::draw(frame, &desk, &mut desktop_tui::view::Painter::default());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..24)
        .map(|y| {
            (0..64)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect()
        })
        .collect();
    let works = rows
        .iter()
        .position(|r| r.contains("Works"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    let column = rows[works]
        .find("‹ a worktree")
        .unwrap_or_else(|| panic!("{rows:#?}"));
    let next = &rows[works + 1];
    assert!(
        next[..column].trim_start_matches('│').trim().is_empty() && next[column..].trim().len() > 1,
        "the Works value goes on under its column: {rows:#?}"
    );
    let first = rows
        .iter()
        .position(|r| r.contains("first line"))
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert_eq!(rows[first].find("first line"), Some(column), "{rows:#?}");
    assert_eq!(
        rows[first + 1].find("second"),
        Some(column),
        "a line of its own: {rows:#?}"
    );
    // The cursor after "second", on its row.
    let at = terminal.get_cursor_position().unwrap();
    assert_eq!(usize::from(at.y), first + 1, "{rows:#?}");
    let before: String = rows[first + 1].chars().take(usize::from(at.x)).collect();
    assert!(before.ends_with("second"), "cursor after {before:?}");
}

/// One frame as the loop draws it, `width` by `height`: what it painted
/// is handed back to the desk.
fn drawn(desk: &mut Desk, width: u16, height: u16) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    let mut painter = desktop_tui::view::Painter::default();
    terminal
        .draw(|frame| desktop_tui::view::draw(frame, desk, &mut painter))
        .unwrap();
    desk.laid_out(
        &painter.readings,
        &painter.decisions,
        &painter.painted,
        painter.offered.clone(),
        &painter.patches,
        painter.panes_area,
    );
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

/// Starts `n` sessions, each refused with `why(i)`: each start sent.
fn refused_starts(desk: &mut Desk, n: usize, why: impl Fn(usize) -> String) -> Vec<NewSession> {
    (0..n)
        .map(|i| {
            let effects = prefixed(desk, 'a');
            looked(desk, &effects);
            typed(desk, "go");
            let (ask, request) = asked(&desk.step(key(KeyCode::Enter)));
            desk.heard(Heard::Replied {
                asked: ask,
                reply: Reply::Refused(Refusal::new(Refused::LaunchFailed, why(i))),
            });
            created(&request).clone()
        })
        .collect()
}

/// A start that settles between the frame and the key is not taken for
/// the one now under the cursor: that one is let go only once shown.
#[test]
fn a_start_acted_on_is_the_one_shown_under_the_cursor() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let starts = refused_starts(&mut desk, 2, |i| format!("refused {i}"));
    prefixed(&mut desk, 'A');
    drawn(&mut desk, 100, 24);
    let shown = desk.failed_starts()[0];
    // It settles: its session came, its first prompt in its log.
    let new = starts.iter().find(|n| n.session == shown).unwrap();
    desk.update(
        session_with(
            shown,
            "/src/app",
            vec![Event::PromptQueued(core_schema::event::PromptQueued {
                id: new.prompt_id,
                turn_target: TurnId(1),
                content: Vec::new(),
            })],
        ),
        UnixMillis(3),
    );
    assert_eq!(desk.failed_starts().len(), 1, "it did not settle");
    desk.step(key(KeyCode::Char('f')));
    assert_eq!(desk.failed_starts().len(), 1, "let go unseen");
    drawn(&mut desk, 100, 24);
    desk.step(key(KeyCode::Char('f')));
    assert!(!desk.has_failed_starts());
}

/// However long why each start failed, the one under the cursor shows.
#[test]
fn the_start_under_the_cursor_shows_however_long_the_errors() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let long = "and so it goes on ".repeat(12);
    let starts = refused_starts(&mut desk, 5, |i| format!("error {i}: {long}"));
    prefixed(&mut desk, 'A');
    let order = desk.failed_starts();
    for _ in 0..4 {
        drawn(&mut desk, 60, 14);
        desk.step(key(KeyCode::Down));
    }
    let rows = drawn(&mut desk, 60, 14);
    let last = starts.iter().position(|n| n.session == order[4]).unwrap();
    assert!(rows.contains(&format!("error {last}:")), "{rows}");
}

/// The keys going to a new session as it comes are the desk's doing, not
/// a move: its shell still shows beside it. Going away and back is one:
/// it waits in the sidebar.
#[test]
fn a_shell_coming_late_shows_beside_unless_the_user_moved_by_hand() {
    use core_schema::control::ShellOutcome;
    use core_schema::ids::TermId;
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    desk.panes_area = Some(ratatui::layout::Rect::new(0, 0, 120, 40));
    let create = |desk: &mut Desk| {
        let effects = prefixed(desk, 'a');
        looked(desk, &effects);
        typed(desk, "go");
        created(&asked(&desk.step(key(KeyCode::Enter))).1).clone()
    };
    let opened = |term| ShellOutcome::Opened {
        term: TermId(term),
        created: true,
    };
    let new = create(&mut desk);
    let focus = desk.focus;
    // Its session comes first: the keys go to its input.
    desk.update(
        session_with(new.session, here.path().to_str().unwrap(), Vec::new()),
        UnixMillis(2),
    );
    assert_ne!(desk.focus, focus, "the keys did not move");
    desk.heard(Heard::Companion {
        session: new.session,
        outcome: opened(7),
    });
    assert!(desk.panes.is_visible(Leaf::Terminal(TermId(7))));

    // Away and back by hand: the same keys, but it was moved.
    let other = create(&mut desk);
    let at = desk.focus;
    desk.step(key(KeyCode::Tab));
    desk.step(key(KeyCode::BackTab));
    assert_eq!(desk.focus, at);
    let before = desk.panes.clone();
    desk.heard(Heard::Companion {
        session: other.session,
        outcome: opened(8),
    });
    assert_eq!(desk.panes, before);
}

/// A start sent again keeps the shell size it was asked with.
#[test]
fn a_start_sent_again_keeps_its_shell_size() {
    use core_schema::term::TermSize;
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    desk.panes_area = Some(ratatui::layout::Rect::new(0, 0, 120, 40));
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    let (ask, first) = asked(&desk.step(key(KeyCode::Enter)));
    assert_eq!(created(&first).shell, Some(TermSize { cols: 46, rows: 38 }));
    desk.heard(Heard::Unknown {
        asked: ask,
        why: "collied stopped".to_owned(),
    });
    // Asked again from a desk of another size.
    desk.panes_area = Some(ratatui::layout::Rect::new(0, 0, 200, 60));
    prefixed(&mut desk, 'A');
    let (_, again) = asked(&desk.step(key(KeyCode::Char('r'))));
    assert_eq!(created(&again), created(&first));
}

/// What a new session's form holds, open or put aside, and a start sent
/// but not answered, are kept: the next desk has the form's text, and the
/// start to ask again as it was.
#[test]
fn a_form_and_a_start_outlive_the_desk() {
    let here = tempfile::tempdir().unwrap();
    let dir = here.path().to_str().unwrap();
    let mut desk = ready(&["echo"], dir);
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    typed(&mut desk, "first");
    // Closed as the start is asked, before any answer.
    let (_, first) = asked(&desk.step(key(KeyCode::Enter)));
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    typed(&mut desk, "half");
    let kept = desk.kept();
    assert_eq!(
        kept.draft.as_ref().map(|f| f.prompt.text.as_str()),
        Some("half")
    );
    assert_eq!(kept.starts.len(), 1);

    let mut next = ready(&["echo"], dir);
    next.restore(kept);
    assert_eq!(next.failed_starts(), [created(&first).session]);
    prefixed(&mut next, 'A');
    let (_, again) = asked(&next.step(key(KeyCode::Char('r'))));
    assert_eq!(created(&again), created(&first));
    let effects = prefixed(&mut next, 'a');
    looked(&mut next, &effects);
    let Some(Sheet::New(form)) = &next.lifecycle.sheet else {
        panic!("no form");
    };
    assert_eq!(form.prompt.text(), "half");
}

/// A start is asked only once a copy of it is kept; one that cannot be
/// is not asked, and the start its edit replaced is back.
#[test]
fn a_start_that_cannot_be_kept_is_not_asked_and_what_it_replaced_stays() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    typed(&mut desk, "kept");
    let (ask, original) = asked(&desk.step(key(KeyCode::Enter)));
    desk.heard(Heard::Replied {
        asked: ask,
        reply: Reply::Refused(Refusal::new(Refused::LaunchFailed, "no")),
    });
    prefixed(&mut desk, 'A');
    desk.step(key(KeyCode::Char('e')));
    // Sent, its copy not yet written: not asked.
    assert_eq!(desk.key(key(KeyCode::Enter)), NONE);
    desk.covered(1_000_000);
    assert_eq!(desk.journaled(1_000_000, Err("disk full".to_owned())), NONE);
    let starts = desk.failed_starts();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(starts.contains(&created(&original).session));
}

/// A narrow form with a long repository path scrolls whole: the prompt's
/// cursor shows on its row, and what went wrong, cut to a row if need be.
#[test]
fn a_narrow_form_keeps_its_cursor_and_what_went_wrong_in_view() {
    let here = tempfile::tempdir().unwrap();
    let mut desk = ready(&["echo"], here.path().to_str().unwrap());
    let effects = prefixed(&mut desk, 'a');
    looked(&mut desk, &effects);
    typed(&mut desk, "hello");
    let repo = format!(
        "/{}",
        ["deep", "folders", "of", "a", "repository"]
            .repeat(4)
            .join("/")
    );
    let Some(Sheet::New(form)) = &mut desk.lifecycle.sheet else {
        panic!("no form");
    };
    form.look.repo = Some(repo);
    form.worktree = true;
    form.error = Some("the agent could not start: it said something long ".repeat(3));
    for height in [8, 9, 10, 11, 12, 14, 16, 30] {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, height)).unwrap();
        let mut painter = desktop_tui::view::Painter::default();
        terminal
            .draw(|frame| desktop_tui::view::draw(frame, &desk, &mut painter))
            .unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y: u16| -> String { (0..40).map(|x| buffer[(x, y)].symbol()).collect() };
        let rows: Vec<String> = (0..height).map(row).collect();
        assert!(
            row(cursor.y).contains("hello") && cursor.x > 0 && cursor.y + 1 < height,
            "{height} rows, cursor {cursor:?}: {rows:#?}"
        );
        assert!(
            rows.iter().any(|r| r.contains("the agent could not")),
            "{height} rows: {rows:#?}"
        );
    }
}
