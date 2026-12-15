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
use core_schema::control::ShellOutcome;
use core_schema::hex::hex;
use core_schema::ids::SessionId;
use core_schema::term::TermSize;

/// What the daemon asks for: `session`'s shell in `cwd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provide {
    pub session: SessionId,
    pub cwd: String,
    pub size: TermSize,
}

/// The shell side of the daemon, injected so it never sees the runtime.
pub trait Shells: Send + Sync + 'static {
    fn provide(&self, ask: Provide) -> Pin<Box<dyn Future<Output = ShellOutcome> + Send>>;
}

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
    fn provide(&self, ask: Provide) -> Pin<Box<dyn Future<Output = ShellOutcome> + Send>> {
        let (runtime, root) = (self.runtime.clone(), self.root.clone());
        Box::pin(async move { provide(&*runtime, &root, ask).await })
    }
}

async fn provide<R: TerminalRuntime>(runtime: &R, root: &str, ask: Provide) -> ShellOutcome {
    let live = match companions(runtime, root, ask.session).await {
        Ok(live) => live,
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
    let tag = hex(&crate::daemon::random::<8>());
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
) -> Result<Vec<core_schema::ids::TermId>, PortError> {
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

    use core_ports::{PortError, RunSpec, TermExit, TerminalRuntime as _, labels};
    use core_schema::control::ShellOutcome;
    use core_schema::ids::{SessionId, TermId};
    use core_schema::term::TermSize;
    use testkit::{FakeTerminalRuntime, RunFault};

    use super::{Provide, Shells as _};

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
        started(&fake, labels::by_hand(ROOT)).await;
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
        fake.fail_lists(1);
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
}
