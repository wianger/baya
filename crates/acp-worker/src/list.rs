//! `acp-worker list`: the sessions an agent keeps itself (ACP
//! `session/list`), for a client to import one. One agent process follows
//! every page: ACP does not promise that a cursor means anything to
//! another process, so none outlives the listing.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema as v1;
use agent_client_protocol::v2::schema as v2;
use agent_client_protocol::{Agent, Client, ConnectTo, Error};
use core_schema::control::AgentSession;
use core_schema::ids::UnixMillis;
use core_schema::worker::Listing;
use time::OffsetDateTime;
use time::format_description::well_known::{Iso8601, Rfc3339};

use crate::link::{AgentProcess, AgentSpawn, tail_text};

/// The most sessions one listing takes; past them it is not complete.
pub const MOST: usize = 2_000;
/// The longest one listing takes, from starting the agent.
pub const LIMIT: Duration = Duration::from_secs(30);
/// The most pages: an agent whose cursor never ends is not followed for
/// ever.
const PAGES: usize = 200;

/// What to list, and as whom.
#[derive(Clone, Debug)]
pub struct Ask {
    pub agent: AgentSpawn,
    /// Where the agent runs.
    pub cwd: PathBuf,
    /// Only the sessions of this directory, if any.
    pub only: Option<PathBuf>,
    pub client_name: String,
    pub client_version: String,
}

/// Lists the agent's sessions: v2 if it speaks it, else v1.
pub async fn list(ask: Ask) -> Listing {
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let found: Arc<Mutex<Option<Listing>>> = Arc::default();
    let (v2_ask, v1_ask) = (ask.clone(), ask.clone());
    let (v2_found, v1_found) = (found.clone(), found.clone());
    let spawn = ask.agent.clone();
    let cwd = ask.cwd.clone();
    let tail = stderr.clone();
    let connected = tokio::time::timeout(
        LIMIT,
        Client
            .protocol_connector()
            .with_v2(move || V2 {
                ask: v2_ask.clone(),
                found: v2_found.clone(),
            })
            .with_v1(move || V1 {
                ask: v1_ask.clone(),
                found: v1_found.clone(),
            })
            .connect_to(move || AgentProcess {
                spawn: spawn.clone(),
                cwd: cwd.clone(),
                stderr: tail.clone(),
            }),
    )
    .await;
    if let Some(listing) = found
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        return listing;
    }
    let why = match connected {
        Err(_) => format!("the agent did not list its sessions within {LIMIT:?}"),
        Ok(Err(e)) => e.to_string(),
        Ok(Ok(())) => "the agent closed the connection".to_owned(),
    };
    let stderr = tail_text(&stderr);
    Listing::Failed(if stderr.is_empty() {
        why
    } else {
        format!("{why}\n{stderr}")
    })
}

/// Pages gathered so far, and whether they are all there are.
#[derive(Default)]
struct Pages {
    sessions: Vec<AgentSession>,
    complete: bool,
}

impl Pages {
    /// Takes one page; `true` while there may be more to ask for.
    fn take(&mut self, page: impl IntoIterator<Item = AgentSession>, next: bool) -> bool {
        for session in page {
            if self.sessions.len() == MOST {
                return false;
            }
            self.sessions.push(session);
        }
        self.complete = !next;
        next
    }

    fn listing(self) -> Listing {
        Listing::Listed {
            sessions: self.sessions,
            complete: self.complete,
        }
    }
}

/// An agent's time, ISO 8601 (v1) or RFC 3339 (v2); `None` if it is
/// neither.
fn when(at: Option<&str>) -> Option<UnixMillis> {
    let at = at?;
    let parsed = OffsetDateTime::parse(at, &Rfc3339)
        .or_else(|_| OffsetDateTime::parse(at, &Iso8601::DEFAULT))
        .ok()?;
    let millis = parsed.unix_timestamp_nanos() / 1_000_000;
    u64::try_from(millis).ok().map(UnixMillis)
}

fn path(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

struct V2 {
    ask: Ask,
    found: Arc<Mutex<Option<Listing>>>,
}

impl ConnectTo<Agent> for V2 {
    async fn connect_to(self, agent: impl ConnectTo<Client>) -> Result<(), Error> {
        let Self { ask, found } = self;
        Client
            .v2()
            .name(ask.client_name.clone())
            .connect_with(agent, async move |cx| {
                let initialized = cx
                    .send_request(v2::InitializeRequest::new(
                        ProtocolVersion::V2,
                        v2::Implementation::new(ask.client_name, ask.client_version),
                    ))
                    .block_task()
                    .await?;
                // v2's baseline session methods include `session/list`.
                let listing = if initialized.capabilities.session.is_none() {
                    Listing::Unsupported
                } else {
                    let mut pages = Pages::default();
                    let mut cursor: Option<v2::SessionListCursor> = None;
                    for _ in 0..PAGES {
                        let page = cx
                            .send_request(
                                v2::ListSessionsRequest::new()
                                    .cwd(ask.only.clone().map(v2::AbsolutePath::new))
                                    .cursor(cursor.take()),
                            )
                            .block_task()
                            .await?;
                        let sessions = page.sessions.into_iter().map(|s| AgentSession {
                            id: s.session_id.0.to_string(),
                            cwd: path(s.cwd.as_ref()),
                            title: s.title,
                            updated: when(s.updated_at.as_deref()),
                            dirs: s
                                .additional_directories
                                .iter()
                                .map(|d| path(d.as_ref()))
                                .collect(),
                        });
                        let next = page.next_cursor.is_some();
                        if !pages.take(sessions, next) {
                            break;
                        }
                        cursor = page.next_cursor;
                    }
                    pages.listing()
                };
                *found
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listing);
                Ok(())
            })
            .await
    }
}

struct V1 {
    ask: Ask,
    found: Arc<Mutex<Option<Listing>>>,
}

impl ConnectTo<Agent> for V1 {
    async fn connect_to(self, agent: impl ConnectTo<Client>) -> Result<(), Error> {
        let Self { ask, found } = self;
        Client
            .v1()
            .name(ask.client_name.clone())
            .connect_with(agent, async move |cx| {
                let initialized = cx
                    .send_request(
                        v1::InitializeRequest::new(ProtocolVersion::V1).client_info(
                            v1::Implementation::new(ask.client_name, ask.client_version),
                        ),
                    )
                    .block_task()
                    .await?;
                let listing = if initialized
                    .agent_capabilities
                    .session_capabilities
                    .list
                    .is_none()
                {
                    Listing::Unsupported
                } else {
                    let mut pages = Pages::default();
                    let mut cursor: Option<String> = None;
                    for _ in 0..PAGES {
                        let page = cx
                            .send_request(
                                v1::ListSessionsRequest::new()
                                    .cwd(ask.only.clone())
                                    .cursor(cursor.take()),
                            )
                            .block_task()
                            .await?;
                        let sessions = page.sessions.into_iter().map(|s| AgentSession {
                            id: s.session_id.0.to_string(),
                            cwd: path(&s.cwd),
                            title: s.title,
                            updated: when(s.updated_at.as_deref()),
                            dirs: s.additional_directories.iter().map(|d| path(d)).collect(),
                        });
                        let next = page.next_cursor.is_some();
                        if !pages.take(sessions, next) {
                            break;
                        }
                        cursor = page.next_cursor;
                    }
                    pages.listing()
                };
                *found
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listing);
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_times_read_whichever_form_they_take() {
        let at = Some(UnixMillis(1_765_600_496_000));
        assert_eq!(when(Some("2025-12-13T04:34:56Z")), at);
        assert_eq!(when(Some("2025-12-13T12:34:56+08:00")), at);
        assert_eq!(when(Some("2025-12-13T04:34:56.000Z")), at);
        assert_eq!(when(Some("yesterday")), None);
        assert_eq!(when(None), None);
    }

    #[test]
    fn a_listing_stops_at_its_most() {
        let session = |n: usize| AgentSession {
            id: n.to_string(),
            cwd: "/w".to_owned(),
            title: None,
            updated: None,
            dirs: Vec::new(),
        };
        let mut pages = Pages::default();
        assert!(pages.take((0..10).map(session), true));
        assert!(!pages.take((10..MOST + 5).map(session), true));
        assert!(matches!(
            pages.listing(),
            Listing::Listed { sessions, complete: false } if sessions.len() == MOST
        ));
        let mut pages = Pages::default();
        assert!(!pages.take((0..3).map(session), false));
        assert!(matches!(
            pages.listing(),
            Listing::Listed { complete: true, .. }
        ));
    }
}
