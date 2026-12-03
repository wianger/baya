//! The v1 `terminal` capability (design §6), served by the host's terminal
//! runtime directly, never through cockpitd: a daemon restart leaves the
//! agent and the commands it runs alone. The terminals live in herdr's
//! core, so they outlive the worker and show up beside the user's own.
//!
//! An agent works with the terminals it created: another ID is unknown to
//! it, the way an ID it never received would be.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use core_ports::{PortError, PortResult, RunSpec, TermExit, TermState, TermWait, TerminalRuntime};
use core_schema::ids::TermId;

type Boxed<'a, T> = Pin<Box<dyn Future<Output = PortResult<T>> + Send + 'a>>;

/// What the capability needs of a [`TerminalRuntime`], object-safe.
pub trait Terminals: Send + Sync {
    fn run(&self, spec: RunSpec) -> Boxed<'_, TermId>;
    /// The screen and its history as text, and how the program ended if
    /// it has.
    fn output(&self, id: TermId) -> Boxed<'_, (String, Option<TermExit>)>;
    /// Waits until the program exits.
    fn exited(&self, id: TermId) -> Boxed<'_, TermExit>;
    fn kill(&self, id: TermId) -> Boxed<'_, ()>;
    /// Kills the program if it runs, then forgets the terminal.
    fn release(&self, id: TermId) -> Boxed<'_, ()>;
}

/// Lines of history read with the screen.
const HISTORY: u32 = 10_000;

impl<T: TerminalRuntime> Terminals for T {
    fn run(&self, spec: RunSpec) -> Boxed<'_, TermId> {
        Box::pin(async move { Ok(TerminalRuntime::run(self, spec).await?.id) })
    }

    fn output(&self, id: TermId) -> Boxed<'_, (String, Option<TermExit>)> {
        Box::pin(async move {
            let text = self.read(id, HISTORY).await?;
            let exit = match self.get(id).await?.state {
                TermState::Live => None,
                TermState::Finished(exit) => Some(exit),
            };
            Ok((text, exit))
        })
    }

    fn exited(&self, id: TermId) -> Boxed<'_, TermExit> {
        Box::pin(async move {
            loop {
                // A status change (idle, waiting …) is not an exit.
                if let TermWait::Exited(exit) = self.wait(id).await? {
                    return Ok(exit);
                }
            }
        })
    }

    fn kill(&self, id: TermId) -> Boxed<'_, ()> {
        Box::pin(TerminalRuntime::kill(self, id))
    }

    fn release(&self, id: TermId) -> Boxed<'_, ()> {
        Box::pin(async move {
            if self.get(id).await?.state == TermState::Live {
                TerminalRuntime::kill(self, id).await?;
                self.exited(id).await?;
            }
            self.remove(id).await
        })
    }
}

/// How a terminal's program ended, as ACP says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitStatus {
    pub code: Option<u32>,
    pub signal: Option<String>,
}

impl From<&TermExit> for ExitStatus {
    fn from(exit: &TermExit) -> Self {
        Self {
            // Windows exit codes are unsigned (NTSTATUS values among them):
            // the bits are the code. Unix codes are 0–255 either way.
            code: exit.code.map(|c| u32::from_ne_bytes(c.to_ne_bytes())),
            signal: exit.signal.map(signal_name),
        }
    }
}

/// `SIGTERM` and its kind for the usual signals, the number otherwise.
fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        6 => "SIGABRT",
        9 => "SIGKILL",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return signal.to_string(),
    };
    name.to_owned()
}

/// What `terminal/output` answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub text: String,
    pub truncated: bool,
    pub exit: Option<ExitStatus>,
}

/// One agent's terminals.
pub struct AgentTerminals {
    runtime: Arc<dyn Terminals>,
    /// Added to every terminal's labels.
    labels: BTreeMap<String, String>,
    /// The agent's terminals and their output limits.
    owned: Mutex<BTreeMap<TermId, Option<u64>>>,
}

impl std::fmt::Debug for AgentTerminals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentTerminals")
            .field("labels", &self.labels)
            .finish_non_exhaustive()
    }
}

/// The size of an agent's terminal: wide, so command output rarely wraps.
const COLS: u16 = 200;
const ROWS: u16 = 50;

impl AgentTerminals {
    #[must_use]
    pub fn new(runtime: Arc<dyn Terminals>, labels: BTreeMap<String, String>) -> Self {
        Self {
            runtime,
            labels,
            owned: Mutex::new(BTreeMap::new()),
        }
    }

    /// The map holds no invariant a panic could break midway.
    fn owned(&self) -> MutexGuard<'_, BTreeMap<TermId, Option<u64>>> {
        self.owned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mine(&self, id: &str) -> PortResult<(TermId, Option<u64>)> {
        let id = id.parse().map(TermId).map_err(|_| PortError::NotFound)?;
        let owned = self.owned.lock().expect("never poisoned");
        owned
            .get(&id)
            .map(|limit| (id, *limit))
            .ok_or(PortError::NotFound)
    }

    /// Starts `argv` in `cwd`; the terminal's ID.
    ///
    /// # Errors
    /// The runtime refused or is unreachable.
    pub async fn create(
        &self,
        argv: Vec<String>,
        cwd: String,
        env: BTreeMap<String, String>,
        output_limit: Option<u64>,
    ) -> PortResult<String> {
        let id = self
            .runtime
            .run(RunSpec {
                argv,
                cwd,
                env,
                labels: self.labels.clone(),
                cols: COLS,
                rows: ROWS,
            })
            .await?;
        self.owned().insert(id, output_limit);
        Ok(id.0.to_string())
    }

    /// The output so far, within the terminal's limit.
    ///
    /// # Errors
    /// An unknown ID, or the runtime failed.
    pub async fn output(&self, id: &str) -> PortResult<Output> {
        let (id, limit) = self.mine(id)?;
        let (text, exit) = self.runtime.output(id).await?;
        let (text, truncated) = keep_last(text, limit);
        Ok(Output {
            text,
            truncated,
            exit: exit.as_ref().map(ExitStatus::from),
        })
    }

    /// # Errors
    /// An unknown ID, or the runtime failed.
    pub async fn wait_for_exit(&self, id: &str) -> PortResult<ExitStatus> {
        let (id, _) = self.mine(id)?;
        Ok(ExitStatus::from(&self.runtime.exited(id).await?))
    }

    /// # Errors
    /// An unknown ID, or the runtime failed.
    pub async fn kill(&self, id: &str) -> PortResult<()> {
        let (id, _) = self.mine(id)?;
        self.runtime.kill(id).await
    }

    /// # Errors
    /// An unknown ID, or the runtime failed.
    pub async fn release(&self, id: &str) -> PortResult<()> {
        let (id, _) = self.mine(id)?;
        self.runtime.release(id).await?;
        self.owned().remove(&id);
        Ok(())
    }
}

/// The last `limit` bytes of `text`, cut at a character boundary, and
/// whether anything was cut.
fn keep_last(text: String, limit: Option<u64>) -> (String, bool) {
    let Some(limit) = limit.and_then(|l| usize::try_from(l).ok()) else {
        return (text, false);
    };
    if text.len() <= limit {
        return (text, false);
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_owned(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_cut_from_the_front_at_a_character() {
        assert_eq!(keep_last("abc".to_owned(), None), ("abc".to_owned(), false));
        assert_eq!(
            keep_last("abc".to_owned(), Some(3)),
            ("abc".to_owned(), false)
        );
        assert_eq!(
            keep_last("abcdef".to_owned(), Some(2)),
            ("ef".to_owned(), true)
        );
        // "é" is two bytes: keeping 3 of "aéé" would split the first one.
        assert_eq!(keep_last("aéé".to_owned(), Some(3)), ("é".to_owned(), true));
    }

    #[test]
    fn exits_read_as_acp_says_them() {
        let exit = |code, signal| TermExit {
            code,
            signal,
            reason: String::new(),
        };
        assert_eq!(
            ExitStatus::from(&exit(Some(3), None)),
            ExitStatus {
                code: Some(3),
                signal: None
            }
        );
        assert_eq!(
            ExitStatus::from(&exit(Some(-1_073_741_510), None)).code,
            Some(0xC000_013A),
            "a Windows NTSTATUS"
        );
        assert_eq!(
            ExitStatus::from(&exit(None, Some(9))).signal.as_deref(),
            Some("SIGKILL")
        );
        assert_eq!(
            ExitStatus::from(&exit(None, Some(64))).signal.as_deref(),
            Some("64")
        );
    }
}
