use core_ports::{EventStore, IndexStore, PortError, PortResult, SessionEntry};
use core_reducer::{Session, SessionView, TimelineItem};
use core_schema::event::{StateField, StateKey};
use core_schema::ids::{MessageId, Seq, SessionId};

use crate::events::{Access, SqliteEventStore, read_all};
use crate::layout::{OpenError, StoreRoot};

/// What [`reconcile`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Sessions whose index entry was missing or behind their log.
    pub rebuilt: Vec<SessionId>,
    /// Index entries whose log no longer exists.
    pub removed: Vec<SessionId>,
    pub unchanged: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error("{0}")]
    Port(#[from] PortError),
    #[error("listing sessions: {0}")]
    List(#[from] std::io::Error),
}

/// The index entry for a session, from its reduced view.
#[must_use]
pub fn index_entry(
    store_origin: &core_ports::SessionOrigin,
    view: &SessionView,
    max_updated_seq: Seq,
    updated_at: core_schema::ids::UnixMillis,
) -> SessionEntry {
    let title = match view.state.get(&StateKey::Title) {
        Some(StateField::Title(title)) => title.clone(),
        _ => String::new(),
    };
    SessionEntry {
        id: store_origin.session,
        title,
        agent: store_origin.agent.clone(),
        workspace: store_origin.workspace.clone(),
        parent: store_origin.parent,
        budget: store_origin.budget,
        max_updated_seq,
        updated_at,
    }
}

/// The searchable text of every message: its text blocks, one per line.
#[must_use]
pub fn indexed_texts(view: &SessionView) -> Vec<(MessageId, String)> {
    view.timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Message(m) => Some((
                m.id.clone(),
                m.blocks
                    .iter()
                    .filter_map(|b| b.content.text())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )),
            TimelineItem::Event(_) => None,
        })
        .collect()
}

/// Replaces a session's index entry and text with what its log says.
///
/// # Errors
/// Reading the log or writing the index failed.
pub async fn rebuild_session<S: EventStore, I: IndexStore>(store: &S, index: &I) -> PortResult<()> {
    let events = read_all(store).await?;
    let max_updated_seq = events.last().map_or(Seq(0), |p| p.updated_seq);
    let view = events
        .into_iter()
        .fold(Session::default(), Session::reduce)
        .view();
    let origin = store.origin();
    let updated_at = store
        .meta()
        .await?
        .map_or(origin.created_at, |m| m.updated_at);
    match index.remove_session(origin.session).await {
        Ok(()) | Err(PortError::NotFound) => {}
        Err(e) => return Err(e),
    }
    index
        .upsert_session(index_entry(origin, &view, max_updated_seq, updated_at))
        .await?;
    index.index_text(origin.session, indexed_texts(&view)).await
}

/// Brings the index in line with the session logs: cockpitd runs it at
/// start and whenever it reconnects to a live worker. An entry whose
/// `max_updated_seq` differs from its log is rebuilt; entries without a log
/// are removed. A log from another build stops it: the host must not start.
///
/// # Errors
/// A log cannot be opened or read, or the index cannot be written.
pub async fn reconcile<I: IndexStore>(
    root: &StoreRoot,
    index: &I,
) -> Result<ReconcileReport, ReconcileError> {
    let mut report = ReconcileReport::default();
    let indexed = index.sessions().await?;
    let logs = root.session_ids()?;
    for entry in &indexed {
        if logs.binary_search(&entry.id).is_err() {
            index.remove_session(entry.id).await?;
            report.removed.push(entry.id);
        }
    }
    for id in logs {
        let store = match SqliteEventStore::open(root, id, Access::Reader) {
            Ok(store) => store,
            // Deleted since the listing.
            Err(OpenError::Missing(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        let max = store.max_updated_seq().await?.unwrap_or(Seq(0));
        if indexed
            .iter()
            .any(|e| e.id == id && e.max_updated_seq == max)
        {
            report.unchanged += 1;
        } else {
            rebuild_session(&store, index).await?;
            report.rebuilt.push(id);
        }
    }
    Ok(report)
}
