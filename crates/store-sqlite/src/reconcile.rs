use core_ports::{EventStore, IndexStore, PortError, PortResult, SessionEntry};
use core_reducer::{Session, SessionView, TimelineItem};
use std::collections::BTreeMap;

use core_schema::event::{Block, Event, StateField, StateKey};
use core_schema::ids::{MessageId, Seq, SessionId};

use crate::events::{Access, SqliteEventStore, read_after, read_all};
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
    agent_session: Option<String>,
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
        run: store_origin.run,
        agent_session,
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
            TimelineItem::Message(m) => Some((m.id.clone(), searchable(&m.blocks))),
            TimelineItem::Event(_) => None,
        })
        .collect()
}

/// A message's text blocks, one per line, in block order as the view
/// shows them.
fn searchable(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(|b| (b.id, &b.content))
        .collect::<BTreeMap<_, _>>()
        .values()
        .filter_map(|content| content.text())
        .collect::<Vec<_>>()
        .join("\n")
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
    let meta = store.meta().await?;
    let updated_at = meta.as_ref().map_or(origin.created_at, |m| m.updated_at);
    let bound = meta.and_then(|m| m.agent_session);
    match index.remove_session(origin.session).await {
        Ok(()) | Err(PortError::NotFound) => {}
        Err(e) => return Err(e),
    }
    // The text needs an entry to hang on, and an entry that says it is up
    // to date must be: first one at the log's start, which the next
    // reconcile rebuilds should this stop before the end.
    index
        .upsert_session(index_entry(
            origin,
            &view,
            bound.clone(),
            Seq(0),
            updated_at,
        ))
        .await?;
    index
        .index_text(origin.session, indexed_texts(&view))
        .await?;
    index
        .upsert_session(index_entry(
            origin,
            &view,
            bound,
            max_updated_seq,
            updated_at,
        ))
        .await
}

/// Brings a session's index entry and text up to its log, reading only
/// what the log gained since the entry: every persisted event is its
/// entity's whole latest version. Without an entry, or with one ahead of
/// the log, the session is indexed from its whole log. Concurrent calls
/// for one session must not overlap.
///
/// # Errors
/// Reading the log or writing the index failed.
pub async fn update_session<S: EventStore, I: IndexStore>(store: &S, index: &I) -> PortResult<()> {
    let Some(mut entry) = index.session(store.origin().session).await? else {
        return rebuild_session(store, index).await;
    };
    let events = read_after(store, entry.max_updated_seq).await?;
    let meta = store.meta().await?;
    let bound = meta.as_ref().and_then(|m| m.agent_session.clone());
    let Some(last) = events.last().map(|p| p.updated_seq) else {
        let max = store.max_updated_seq().await?.unwrap_or(Seq(0));
        return if max < entry.max_updated_seq {
            rebuild_session(store, index).await
        } else if entry.agent_session != bound {
            // A binding written with no event of its own.
            entry.agent_session = bound;
            index.upsert_session(entry).await
        } else {
            Ok(())
        };
    };
    let mut texts = Vec::new();
    for persisted in events {
        match persisted.event {
            Event::MessageUpsert(m) => texts.push((m.id, searchable(&m.blocks))),
            Event::StateUpdate(StateField::Title(title)) => entry.title = title,
            _ => {}
        }
    }
    // The text first: an entry that says it is up to date is.
    index.index_text(entry.id, texts).await?;
    entry.max_updated_seq = last;
    entry.agent_session = bound;
    if let Some(meta) = meta {
        entry.updated_at = meta.updated_at;
    }
    index.upsert_session(entry).await
}

/// Brings the index in line with the session logs: collied runs it at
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
        let bound = store.meta().await?.and_then(|m| m.agent_session);
        if indexed
            .iter()
            .any(|e| e.id == id && e.max_updated_seq == max && e.agent_session == bound)
        {
            report.unchanged += 1;
        } else {
            rebuild_session(&store, index).await?;
            report.rebuilt.push(id);
        }
    }
    Ok(report)
}
