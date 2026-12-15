//! What Collie writes on the terminals it starts, and what it reads back
//! (round M, M6): the runtime keeps the labels and is the only record of
//! which terminal is whose. Every label of Collie's is built and read here.
//!
//! - `collie.root`: the data directory the terminal was started for, as
//!   the configuration has it (absolute). A terminal of another data
//!   directory is never this one's.
//! - `collie.session` and `collie.role`: the session it belongs to, as its
//!   companion shell or as one its agent runs.
//! - `collie.shell`: a random tag of one start of a shell (a companion, or
//!   one started by hand), kept for as long as it runs, since a runtime may
//!   number its terminals afresh after a restart: what the user was shown
//!   to stop is the tag, and a pane kept between runs is checked by it,
//!   never by the number alone.
//! - `collie.agent`: the agent a terminal was run for (shown, never read).

use std::collections::BTreeMap;

use core_schema::hex::{hex, unhex};
use core_schema::ids::SessionId;
use core_schema::term::{TermAssociation, TermRole};

pub const ROOT: &str = "collie.root";
pub const SESSION: &str = "collie.session";
pub const ROLE: &str = "collie.role";
pub const SHELL: &str = "collie.shell";
pub const AGENT: &str = "collie.agent";

const COMPANION: &str = "companion";
const AGENT_ROLE: &str = "agent";

/// Whose a terminal is, read from its labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// This data directory's: started by hand (`None`), or for a session.
    Ours(Option<TermAssociation>),
    /// Another data directory's: never shown, never touched.
    Other,
    /// Carries no `collie.root`: the user's own, shown and never adopted.
    Unowned,
}

/// The labels of a session's companion shell, its start tagged `shell`.
#[must_use]
pub fn companion(root: &str, session: SessionId, shell: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (ROOT.to_owned(), root.to_owned()),
        (SESSION.to_owned(), hex(&session.0)),
        (ROLE.to_owned(), COMPANION.to_owned()),
        (SHELL.to_owned(), shell.to_owned()),
    ])
}

/// The labels of a terminal `session`'s agent runs.
#[must_use]
pub fn agent(root: &str, session: SessionId, agent: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (ROOT.to_owned(), root.to_owned()),
        (SESSION.to_owned(), hex(&session.0)),
        (ROLE.to_owned(), AGENT_ROLE.to_owned()),
        (AGENT.to_owned(), agent.to_owned()),
    ])
}

/// The labels of a shell started by hand on this data directory, tagged
/// `shell`.
#[must_use]
pub fn by_hand(root: &str, shell: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (ROOT.to_owned(), root.to_owned()),
        (SHELL.to_owned(), shell.to_owned()),
    ])
}

/// A new start's tag: random, so no two starts share one.
#[must_use]
pub fn fresh_tag(random: [u8; 8]) -> String {
    hex(&random)
}

/// What a kept companion's labels become once its session is deleted:
/// the empty values take the session's away (see
/// [`TerminalRuntime::label`](crate::TerminalRuntime::label)); the root
/// and the start's tag stay, as for a shell started by hand.
#[must_use]
pub fn released() -> BTreeMap<String, String> {
    [SESSION, ROLE, AGENT]
        .into_iter()
        .map(|k| (k.to_owned(), String::new()))
        .collect()
}

/// Whose a terminal with `labels` is, seen from the data directory `root`.
/// A label of Collie's that cannot be read makes the terminal this root's
/// but no session's: it is never taken for a companion.
#[must_use]
pub fn scope(root: &str, labels: &BTreeMap<String, String>) -> Scope {
    match labels.get(ROOT) {
        None => Scope::Unowned,
        Some(r) if r != root => Scope::Other,
        Some(_) => Scope::Ours(association(labels)),
    }
}

fn association(labels: &BTreeMap<String, String>) -> Option<TermAssociation> {
    let session = SessionId(unhex::<16>(labels.get(SESSION)?)?);
    let (role, shell) = match labels.get(ROLE)?.as_str() {
        COMPANION => (TermRole::Companion, Some(shell_tag(labels)?.to_owned())),
        AGENT_ROLE => (TermRole::Agent, None),
        _ => return None,
    };
    Some(TermAssociation {
        session,
        role,
        shell,
    })
}

/// The tag of a shell's start: a companion's, or one started by hand.
#[must_use]
pub fn shell_tag(labels: &BTreeMap<String, String>) -> Option<&str> {
    labels
        .get(SHELL)
        .map(String::as_str)
        .filter(|t| !t.is_empty())
}

/// Whether a terminal with `labels` is `session`'s companion on `root`.
#[must_use]
pub fn is_companion(root: &str, session: SessionId, labels: &BTreeMap<String, String>) -> bool {
    matches!(
        scope(root, labels),
        Scope::Ours(Some(TermAssociation {
            session: s,
            role: TermRole::Companion,
            ..
        })) if s == session
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT_A: &str = "/home/u/.collie";

    #[test]
    fn every_kind_reads_back_as_written() {
        let s = SessionId([7; 16]);
        let companion = companion(ROOT_A, s, "ab12");
        assert!(is_companion(ROOT_A, s, &companion));
        assert_eq!(shell_tag(&companion), Some("ab12"));
        assert_eq!(
            scope(ROOT_A, &agent(ROOT_A, s, "claude")),
            Scope::Ours(Some(TermAssociation {
                session: s,
                role: TermRole::Agent,
                shell: None
            }))
        );
        assert_eq!(scope(ROOT_A, &by_hand(ROOT_A, "h")), Scope::Ours(None));
        assert_eq!(scope(ROOT_A, &BTreeMap::new()), Scope::Unowned);
    }

    #[test]
    fn another_root_and_unreadable_labels_are_never_companions() {
        let s = SessionId([7; 16]);
        assert_eq!(scope("/other", &companion(ROOT_A, s, "t")), Scope::Other);
        assert!(!is_companion(
            ROOT_A,
            SessionId([8; 16]),
            &companion(ROOT_A, s, "t")
        ));
        let mut bad = companion(ROOT_A, s, "t");
        bad.insert(SESSION.to_owned(), "nothex".to_owned());
        assert_eq!(scope(ROOT_A, &bad), Scope::Ours(None));
        // A companion without its tag is not one.
        let mut untagged = companion(ROOT_A, s, "t");
        untagged.remove(SHELL);
        assert_eq!(scope(ROOT_A, &untagged), Scope::Ours(None));
        let mut role = companion(ROOT_A, s, "t");
        role.insert(ROLE.to_owned(), "spy".to_owned());
        assert_eq!(scope(ROOT_A, &role), Scope::Ours(None));
    }

    #[test]
    fn a_released_companion_belongs_to_no_session() {
        let mut labels = companion(ROOT_A, SessionId([7; 16]), "t");
        for (k, v) in released() {
            if v.is_empty() {
                labels.remove(&k);
            }
        }
        assert_eq!(scope(ROOT_A, &labels), Scope::Ours(None));
        assert_eq!(shell_tag(&labels), Some("t"), "still known by its start");
        assert_eq!(labels, by_hand(ROOT_A, "t"), "as if started by hand");
    }
}
