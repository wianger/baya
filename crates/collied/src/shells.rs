//! Companion shells (round M, M6): the one shell made for a session a
//! person started, in its folder, found again by its labels
//! ([`core_ports::labels`]). The daemon decides when; this does the
//! terminal runtime's part, on a runtime of its own (its own connection),
//! so the front's view of the terminals is never this one's to write.
//!
//! - Only live terminals carrying the full label tuple count: one is
//!   the shell (found, never resized), several are the user's to choose
//!   from, none is started.
//! - A start that is not answered is not followed by another: the
//!   terminals are looked through once more for its tag, and if it is not
//!   there the outcome is [`ShellOutcome::Unknown`]. A listing that fails
//!   is never taken for "none".

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use core_ports::{PortError, RunSpec, TermState, TerminalRuntime, labels};
use core_schema::cleanup::KeptCleanup;
use core_schema::control::{Refusal, Refused, ShellCleanup, ShellOutcome};
use core_schema::hex::hex;
use core_schema::ids::{SessionId, TermId};
use core_schema::term::TermSize;

/// What the daemon asks for: `session`'s shell in `cwd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provide {
    pub session: SessionId,
    pub cwd: String,
    pub size: TermSize,
}

pub(crate) type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The shell side of the daemon, injected so it never sees the runtime.
pub trait Shells: Send + Sync + 'static {
    fn provide(&self, ask: Provide) -> Boxed<ShellOutcome>;
    /// `session`'s live companions, each with the tag of its start.
    fn companions(&self, session: SessionId) -> Boxed<Result<Vec<(TermId, String)>, String>>;
    /// Stops `term` if it is still the start tagged `tag`, and forgets it:
    /// done once it has exited. One already gone is done.
    fn stop(&self, term: TermId, tag: String) -> Boxed<Result<(), String>>;
    /// Makes `term`, if it is still the start tagged `tag`, the user's own:
    /// it belongs to no session any more, this data directory's still.
    fn release(&self, term: TermId, tag: String) -> Boxed<Result<(), String>>;
}

/// The most a shell is waited for to exit once stopped.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// [`Shells`] over a terminal runtime, for the data directory `root`.
pub struct RuntimeShells<R> {
    runtime: Arc<R>,
    root: String,
}

impl<R> std::fmt::Debug for RuntimeShells<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeShells")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl<R: TerminalRuntime + 'static> RuntimeShells<R> {
    pub fn new(runtime: R, root: String) -> Self {
        Self {
            runtime: Arc::new(runtime),
            root,
        }
    }
}

impl<R: TerminalRuntime + 'static> Shells for RuntimeShells<R> {
    fn provide(&self, ask: Provide) -> Boxed<ShellOutcome> {
        let (runtime, root) = (self.runtime.clone(), self.root.clone());
        Box::pin(async move { provide(&*runtime, &root, ask).await })
    }

    fn companions(&self, session: SessionId) -> Boxed<Result<Vec<(TermId, String)>, String>> {
        let (runtime, root) = (self.runtime.clone(), self.root.clone());
        Box::pin(async move {
            let listed = match runtime.list().await {
                Ok(listed) => listed,
                // No terminals here: no shells either.
                Err(PortError::Absent(_)) => Vec::new(),
                Err(e) => return Err(format!("the terminals cannot be listed: {e}")),
            };
            Ok(listed
                .into_iter()
                .filter(|t| {
                    t.state == TermState::Live && labels::is_companion(&root, session, &t.labels)
                })
                .filter_map(|t| Some((t.id, labels::shell_tag(&t.labels)?.to_owned())))
                .collect())
        })
    }

    fn stop(&self, term: TermId, tag: String) -> Boxed<Result<(), String>> {
        let runtime = self.runtime.clone();
        Box::pin(async move {
            if !still(&*runtime, term, &tag).await? {
                return Ok(());
            }
            runtime
                .kill(term)
                .await
                .map_err(|e| format!("shell {} would not stop: {e}", term.0))?;
            match tokio::time::timeout(STOP_WAIT, runtime.wait(term)).await {
                Ok(Ok(core_ports::TermWait::Exited(_))) => {}
                Ok(Ok(core_ports::TermWait::Status(_)) | Err(_)) | Err(_) => {
                    // Gone from the runtime already is stopped too.
                    if runtime
                        .get(term)
                        .await
                        .is_ok_and(|t| t.state == TermState::Live)
                    {
                        return Err(format!("shell {} did not stop", term.0));
                    }
                }
            }
            match runtime.remove(term).await {
                Ok(()) | Err(PortError::NotFound) => Ok(()),
                Err(e) => Err(format!("shell {} stopped, but stays listed: {e}", term.0)),
            }
        })
    }

    fn release(&self, term: TermId, tag: String) -> Boxed<Result<(), String>> {
        let runtime = self.runtime.clone();
        Box::pin(async move {
            if !still(&*runtime, term, &tag).await? {
                return Ok(());
            }
            runtime
                .label(term, labels::released())
                .await
                .map_err(|e| format!("shell {} keeps its session's name: {e}", term.0))
        })
    }
}

/// Whether `term` is still the live start tagged `tag`: `false` once it
/// is gone or ended; an error if its number is another terminal's now.
async fn still<R: TerminalRuntime>(runtime: &R, term: TermId, tag: &str) -> Result<bool, String> {
    match runtime.get(term).await {
        Ok(info) if info.state != TermState::Live => Ok(false),
        Ok(info) if labels::shell_tag(&info.labels) == Some(tag) => Ok(true),
        Ok(_) => Err(format!("shell {} is another terminal now", term.0)),
        Err(PortError::NotFound) => Ok(false),
        Err(e) => Err(format!("shell {} cannot be read: {e}", term.0)),
    }
}

/// One try of what deleting `kept.session` does to its companions: those
/// tagged in `kept.stop` stopped, the others kept as the user's own.
///
/// Every companion to see to is kept first (`keep`), before any is
/// stopped or released, so a host that stops partway knows, as it starts
/// again, which it was seeing to. A target seen to by an earlier try is
/// left alone; one gone since, not seen to, is uncertain: whether it
/// stopped or exited on its own is not known. The targets, as kept, come
/// back with what the try came to; `None` if they could not be kept, and
/// nothing was done.
pub async fn cleanup(
    shells: &dyn Shells,
    mut kept: KeptCleanup,
    keep: impl FnOnce(KeptCleanup) -> Boxed<Result<(), String>>,
) -> (Option<Vec<(TermId, String)>>, ShellCleanup) {
    let session = kept.session;
    let mut cleanup = ShellCleanup::default();
    let live = match shells.companions(session).await {
        Ok(live) => live,
        Err(why) => {
            // Not seen: nothing was done to any, and each keeps its name.
            crate::daemon::log(&format!("after deleting {}: {why}", hex(&session.0)));
            cleanup.unseen = Some(why);
            return (None, cleanup);
        }
    };
    let mut targets = kept.targets.clone().unwrap_or_default();
    let known = kept.targets.is_some();
    let before = targets.len();
    for (term, tag) in &live {
        if !targets.iter().any(|(t, _)| t == term) {
            targets.push((*term, tag.clone()));
        }
    }
    if !known || targets.len() != before {
        kept.targets = Some(targets.clone());
        if let Err(why) = keep(kept.clone()).await {
            cleanup.unseen = Some(format!(
                "the shells to see to could not be kept first: {why}"
            ));
            return (None, cleanup);
        }
    }
    for (term, tag) in &targets {
        if kept.seen_to(*term) {
            continue;
        }
        if !live.iter().any(|(t, g)| t == term && g == tag) {
            cleanup.uncertain.push(*term);
            continue;
        }
        let stopping = kept.stop.contains(tag);
        let done = if stopping {
            shells.stop(*term, tag.clone()).await
        } else {
            shells.release(*term, tag.clone()).await
        };
        match (done, stopping) {
            (Ok(()), true) => cleanup.stopped.push(*term),
            (Ok(()), false) => cleanup.kept.push(*term),
            (Err(why), _) => cleanup.failed.push((*term, why)),
        }
    }
    (Some(targets), cleanup)
}

/// Whether closing `session` may remove its worktree: its live
/// companions, every one's tag in `stop`.
///
/// # Errors
/// [`Refused::ShellsOpen`] naming those not in `stop`, or a refusal if the
/// shells cannot be seen.
pub async fn open_in(
    shells: &dyn Shells,
    session: SessionId,
    stop: &[String],
) -> Result<Vec<(TermId, String)>, Refusal> {
    let live = shells
        .companions(session)
        .await
        .map_err(|why| Refusal::other(format!("its shells cannot be seen: {why}")))?;
    let unsaid: Vec<(TermId, String)> = live
        .iter()
        .filter(|(_, tag)| !stop.contains(tag))
        .cloned()
        .collect();
    if unsaid.is_empty() {
        return Ok(live);
    }
    let named: Vec<String> = unsaid
        .iter()
        .map(|(t, _)| format!("shell {}", t.0))
        .collect();
    Err(Refusal::new(
        Refused::ShellsOpen { shells: unsaid },
        format!(
            "{} works in its worktree, which closing removes: stop it, or say to",
            named.join(", ")
        ),
    ))
}

/// Stops each of `shells`.
///
/// # Errors
/// Why one could not be stopped; those after it are left as they were.
pub async fn stop_all(port: &dyn Shells, shells: Vec<(TermId, String)>) -> Result<(), String> {
    for (term, tag) in shells {
        port.stop(term, tag).await?;
    }
    Ok(())
}

async fn provide<R: TerminalRuntime>(runtime: &R, root: &str, ask: Provide) -> ShellOutcome {
    let live = match companions(runtime, root, ask.session).await {
        Ok(live) => live,
        Err(PortError::Absent(what)) => {
            return ShellOutcome::Failed(format!("no terminals on this computer: {what}"));
        }
        Err(e) => return ShellOutcome::Failed(format!("the terminals cannot be listed: {e}")),
    };
    match live.as_slice() {
        [] => {}
        [term] => {
            return ShellOutcome::Opened {
                term: *term,
                created: false,
            };
        }
        several => return ShellOutcome::Choose(several.to_vec()),
    }
    let tag = labels::fresh_tag(crate::daemon::random());
    let size = ask.size.usable();
    let spec = RunSpec {
        argv: Vec::new(),
        cwd: ask.cwd,
        env: std::collections::BTreeMap::new(),
        labels: labels::companion(root, ask.session, &tag),
        cols: size.cols,
        rows: size.rows,
    };
    match runtime.run(spec).await {
        Ok(info) => match info.state {
            TermState::Live => ShellOutcome::Opened {
                term: info.id,
                created: true,
            },
            TermState::Finished(exit) => ShellOutcome::Failed(format!(
                "the shell ended as it started: {}",
                exit.describe()
            )),
        },
        // Not answered: it may have started. Looked for once by its tag.
        Err(PortError::Timeout | PortError::Closed) => match runtime.list().await {
            Ok(terms) => terms
                .iter()
                .find(|t| t.state == TermState::Live && labels::shell_tag(&t.labels) == Some(&tag))
                .map_or(ShellOutcome::Unknown, |t| ShellOutcome::Opened {
                    term: t.id,
                    created: true,
                }),
            Err(_) => ShellOutcome::Unknown,
        },
        Err(e) => ShellOutcome::Failed(format!("the shell could not be started: {e}")),
    }
}

/// `session`'s live companions on `root`, in the runtime's order.
async fn companions<R: TerminalRuntime>(
    runtime: &R,
    root: &str,
    session: SessionId,
) -> Result<Vec<TermId>, PortError> {
    Ok(runtime
        .list()
        .await?
        .into_iter()
        .filter(|t| t.state == TermState::Live && labels::is_companion(root, session, &t.labels))
        .map(|t| t.id)
        .collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use core_ports::{PortError, RunSpec, TermExit, TerminalRuntime as _, labels};
    use core_schema::control::{ShellCleanup, ShellOutcome};
    use core_schema::ids::{SessionId, TermId};
    use core_schema::term::TermSize;
    use testkit::{FakeTerminalRuntime, RunFault};

    use super::{Boxed, Provide, Shells};

    const ROOT: &str = "/data/collie";
    const S: SessionId = SessionId([5; 16]);

    fn shells(fake: &FakeTerminalRuntime) -> super::RuntimeShells<FakeTerminalRuntime> {
        super::RuntimeShells::new(fake.clone(), ROOT.to_owned())
    }

    fn ask(size: TermSize) -> Provide {
        Provide {
            session: S,
            cwd: "/work/app".to_owned(),
            size,
        }
    }

    async fn started(fake: &FakeTerminalRuntime, labels: BTreeMap<String, String>) -> TermId {
        fake.run(RunSpec {
            argv: Vec::new(),
            cwd: "/".to_owned(),
            env: BTreeMap::new(),
            labels,
            cols: 80,
            rows: 24,
        })
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn one_shell_is_started_in_the_folder_and_found_after() {
        let fake = FakeTerminalRuntime::default();
        let size = TermSize { cols: 46, rows: 30 };
        let first = shells(&fake).provide(ask(size)).await;
        let ShellOutcome::Opened {
            term,
            created: true,
        } = first
        else {
            panic!("{first:?}");
        };
        let runs = fake.runs();
        assert_eq!(runs.len(), 1);
        assert_eq!(
            (runs[0].cwd.as_str(), runs[0].cols, runs[0].rows),
            ("/work/app", 46, 30)
        );
        assert!(runs[0].argv.is_empty(), "the host's shell");
        assert!(labels::is_companion(ROOT, S, &runs[0].labels));
        // Asked again: the same one, untouched.
        assert_eq!(
            shells(&fake)
                .provide(ask(TermSize { cols: 9, rows: 9 }))
                .await,
            ShellOutcome::Opened {
                term,
                created: false
            }
        );
        assert_eq!(fake.runs().len(), 1);
    }

    #[tokio::test]
    async fn only_this_sessions_live_companions_count() {
        let fake = FakeTerminalRuntime::default();
        started(&fake, labels::companion("/other", S, "a")).await;
        started(&fake, labels::agent(ROOT, S, "claude")).await;
        started(&fake, labels::companion(ROOT, SessionId([6; 16]), "b")).await;
        started(&fake, labels::by_hand(ROOT, "h")).await;
        let ended = started(&fake, labels::companion(ROOT, S, "c")).await;
        fake.exit(
            ended,
            TermExit {
                code: Some(0),
                signal: None,
                reason: "exited".to_owned(),
            },
        );
        let before = fake.runs().len();
        let outcome = shells(&fake).provide(ask(TermSize::DEFAULT)).await;
        assert!(
            matches!(outcome, ShellOutcome::Opened { created: true, .. }),
            "{outcome:?}"
        );
        assert_eq!(fake.runs().len(), before + 1);
    }

    #[tokio::test]
    async fn several_are_the_users_to_choose_from() {
        let fake = FakeTerminalRuntime::default();
        let a = started(&fake, labels::companion(ROOT, S, "a")).await;
        let b = started(&fake, labels::companion(ROOT, S, "b")).await;
        let before = fake.runs().len();
        assert_eq!(
            shells(&fake).provide(ask(TermSize::DEFAULT)).await,
            ShellOutcome::Choose(vec![a, b])
        );
        assert_eq!(fake.runs().len(), before);
    }

    #[tokio::test]
    async fn a_failed_listing_is_never_none() {
        let fake = FakeTerminalRuntime::default();
        fake.fail_list(PortError::Io("the listing failed".to_owned()));
        let outcome = shells(&fake).provide(ask(TermSize::DEFAULT)).await;
        assert!(matches!(outcome, ShellOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(fake.runs().len(), 0, "nothing started");
    }

    #[tokio::test]
    async fn an_unanswered_start_is_looked_for_once_and_never_repeated() {
        // Started, its answer lost: found by its tag.
        let fake = FakeTerminalRuntime::default();
        fake.fault_run(RunFault::LoseReply);
        let outcome = shells(&fake).provide(ask(TermSize::DEFAULT)).await;
        assert!(
            matches!(outcome, ShellOutcome::Opened { created: true, .. }),
            "{outcome:?}"
        );
        assert_eq!(fake.runs().len(), 1);

        // Not answered, and not there when looked for: unknown, and
        // never run again.
        let fake = FakeTerminalRuntime::default();
        fake.fault_run(RunFault::Fail(PortError::Timeout));
        assert_eq!(
            shells(&fake).provide(ask(TermSize::DEFAULT)).await,
            ShellOutcome::Unknown
        );
        assert_eq!(fake.runs().len(), 1);
    }

    #[tokio::test]
    async fn a_refused_start_says_why_and_a_bad_size_is_the_default() {
        let fake = FakeTerminalRuntime::default();
        fake.fault_run(RunFault::Fail(PortError::Refused("no pty".to_owned())));
        let outcome = shells(&fake).provide(ask(TermSize::DEFAULT)).await;
        assert!(
            matches!(&outcome, ShellOutcome::Failed(why) if why.contains("no pty")),
            "{outcome:?}"
        );
        shells(&fake)
            .provide(ask(TermSize {
                cols: 0,
                rows: 5000,
            }))
            .await;
        let last = fake.runs().pop().unwrap();
        assert_eq!((last.cols, last.rows), (80, 24));
    }

    #[tokio::test]
    async fn deleting_stops_the_shells_said_and_keeps_the_others_as_the_users() {
        let fake = FakeTerminalRuntime::default();
        let a = started(&fake, labels::companion(ROOT, S, "a")).await;
        let b = started(&fake, labels::companion(ROOT, S, "b")).await;
        let (targets, cleanup) = super::cleanup(&shells(&fake), asked(&["a"]), kept_ok()).await;
        assert_eq!(
            targets,
            Some(vec![(a, "a".to_owned()), (b, "b".to_owned())])
        );
        assert_eq!(cleanup.stopped, [a]);
        assert_eq!(cleanup.kept, [b]);
        assert!(cleanup.failed.is_empty(), "{:?}", cleanup.failed);
        assert!(fake.get(a).await.is_err(), "stopped and forgotten");
        let kept = fake.get(b).await.unwrap();
        assert_eq!(kept.state, core_ports::TermState::Live);
        assert_eq!(labels::scope(ROOT, &kept.labels), labels::Scope::Ours(None));
    }

    fn asked(stop: &[&str]) -> core_schema::cleanup::KeptCleanup {
        core_schema::cleanup::KeptCleanup::asked(
            S,
            stop.iter().map(|t| (*t).to_owned()).collect(),
            core_schema::ids::UnixMillis(0),
        )
    }

    /// A keeper that keeps everything.
    fn kept_ok() -> impl FnOnce(core_schema::cleanup::KeptCleanup) -> Boxed<Result<(), String>> {
        |_| Box::pin(async { Ok(()) })
    }

    /// The companions to see to are kept before any is touched: kept, with
    /// both, while both still run; not kept, nothing is done.
    #[tokio::test]
    async fn the_shells_to_see_to_are_kept_before_any_is_touched() {
        let fake = FakeTerminalRuntime::default();
        let a = started(&fake, labels::companion(ROOT, S, "a")).await;
        let b = started(&fake, labels::companion(ROOT, S, "b")).await;
        let seen = Arc::new(std::sync::Mutex::new(None));
        let (runtime, seen_by) = (fake.clone(), seen.clone());
        let keep = move |kept: core_schema::cleanup::KeptCleanup| -> Boxed<Result<(), String>> {
            Box::pin(async move {
                let live = [runtime.get(a).await.is_ok(), runtime.get(b).await.is_ok()];
                *seen_by.lock().unwrap() = Some((kept.targets, live));
                Ok(())
            })
        };
        super::cleanup(&shells(&fake), asked(&["a", "b"]), keep).await;
        assert_eq!(
            seen.lock().unwrap().take(),
            Some((
                Some(vec![(a, "a".to_owned()), (b, "b".to_owned())]),
                [true, true]
            ))
        );
        // Not kept: nothing is done, and it is said.
        let c = started(&fake, labels::companion(ROOT, S, "c")).await;
        let refused =
            |_| -> Boxed<Result<(), String>> { Box::pin(async { Err("disk full".to_owned()) }) };
        let (targets, cleanup) = super::cleanup(&shells(&fake), asked(&["c"]), refused).await;
        assert_eq!(targets, None);
        assert!(cleanup.unseen.unwrap().contains("disk full"));
        assert_eq!(
            fake.get(c).await.unwrap().state,
            core_ports::TermState::Live
        );
    }

    /// After a restart, a target gone and not seen to is uncertain, never
    /// taken as stopped; one seen to before is left alone.
    #[tokio::test]
    async fn a_target_gone_after_a_restart_is_uncertain() {
        let fake = FakeTerminalRuntime::default();
        let b = started(&fake, labels::companion(ROOT, S, "b")).await;
        let mut kept = asked(&["a", "b", "c"]);
        let (gone, before) = (TermId(901), TermId(902));
        kept.targets = Some(vec![
            (gone, "a".to_owned()),
            (b, "b".to_owned()),
            (before, "c".to_owned()),
        ]);
        kept.add(
            ShellCleanup {
                stopped: vec![before],
                failed: vec![(gone, "busy".to_owned())],
                ..ShellCleanup::default()
            },
            core_schema::ids::UnixMillis(1),
            true,
        );
        let (targets, cleanup) = super::cleanup(&shells(&fake), kept, kept_ok()).await;
        assert_eq!(targets.unwrap().len(), 3, "nothing new to keep");
        assert_eq!(cleanup.uncertain, [gone]);
        assert_eq!(cleanup.stopped, [b], "the one seen to before is left alone");
        assert_eq!(cleanup.failed, []);
    }

    /// Shells whose companions cannot be listed.
    struct Unlisted;

    impl Shells for Unlisted {
        fn provide(&self, _: Provide) -> Boxed<ShellOutcome> {
            Box::pin(async { ShellOutcome::Failed("not asked".to_owned()) })
        }
        fn companions(&self, _: SessionId) -> Boxed<Result<Vec<(TermId, String)>, String>> {
            Box::pin(async { Err("the terminals did not answer".to_owned()) })
        }
        fn stop(&self, _: TermId, _: String) -> Boxed<Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn release(&self, _: TermId, _: String) -> Boxed<Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn a_cleanup_that_cannot_look_says_so() {
        let (targets, cleanup) = super::cleanup(&Unlisted, asked(&["a"]), kept_ok()).await;
        assert_eq!(targets, None);
        assert_eq!(
            cleanup.unseen.as_deref(),
            Some("the terminals did not answer")
        );
        assert!(cleanup.stopped.is_empty() && cleanup.kept.is_empty() && cleanup.failed.is_empty());
    }

    #[tokio::test]
    async fn closing_names_the_shells_not_said_and_stops_only_those_said() {
        let fake = FakeTerminalRuntime::default();
        let a = started(&fake, labels::companion(ROOT, S, "a")).await;
        let b = started(&fake, labels::companion(ROOT, S, "b")).await;
        let shells = shells(&fake);
        let refused = super::open_in(&shells, S, &["a".to_owned()])
            .await
            .unwrap_err();
        assert_eq!(
            refused.why,
            core_schema::control::Refused::ShellsOpen {
                shells: vec![(b, "b".to_owned())]
            }
        );
        let said = super::open_in(&shells, S, &["a".to_owned(), "b".to_owned()])
            .await
            .unwrap();
        super::stop_all(&shells, said).await.unwrap();
        assert!(fake.get(a).await.is_err() && fake.get(b).await.is_err());
        // None left: nothing to say.
        assert_eq!(super::open_in(&shells, S, &[]).await.unwrap(), []);
    }

    #[tokio::test]
    async fn a_number_another_terminal_holds_now_is_never_stopped() {
        let fake = FakeTerminalRuntime::default();
        let other = started(&fake, labels::by_hand(ROOT, "h")).await;
        let shells = shells(&fake);
        let why = shells.stop(other, "gone".to_owned()).await.unwrap_err();
        assert!(why.contains("another terminal"), "{why}");
        assert!(shells.release(other, "gone".to_owned()).await.is_err());
        assert_eq!(
            fake.get(other).await.unwrap().state,
            core_ports::TermState::Live
        );
        // One gone already is done.
        shells.stop(TermId(99), "x".to_owned()).await.unwrap();
    }

    #[tokio::test]
    async fn no_terminals_here_closes_but_terminals_unseen_hold_it_up() {
        let fake = FakeTerminalRuntime::default();
        let shells = shells(&fake);
        fake.fail_list(PortError::Absent("hc: not found".to_owned()));
        assert_eq!(super::open_in(&shells, S, &[]).await.unwrap(), []);
        fake.fail_list(PortError::Io("hc connect: refused".to_owned()));
        let refused = super::open_in(&shells, S, &[]).await.unwrap_err();
        assert!(
            refused.detail.contains("cannot be seen"),
            "{}",
            refused.detail
        );
    }
}
