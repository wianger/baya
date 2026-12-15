//! A stopped session's title, as its user gives it: what `acp-worker
//! retitle` writes. No agent is reached and nothing else of the session
//! changes: no fence moves, no turn or approval is settled, as they would
//! be by a worker starting. Writing the title the session has, or taking
//! back a title it never had, writes nothing.

use core_ports::{EventStore, PortError, PortResult, SessionMeta};
use core_schema::event::{Event, EventKey, StateField, StateKey};
use core_schema::ids::UnixMillis;

use crate::fold::Entities;

/// Writes `title` as the user's title of the session `store` holds;
/// whether it wrote anything.
///
/// # Errors
/// The store fails, or the session never ran (it has no bookkeeping).
pub async fn retitle<S: EventStore>(
    store: &S,
    title: Option<String>,
    now: UnixMillis,
) -> PortResult<bool> {
    let meta = store
        .meta()
        .await?
        .ok_or_else(|| PortError::Corrupt("the session never ran: it has no bookkeeping".into()))?;
    let log = store_sqlite::read_all(store).await?;
    let mut entities = Entities::load(log, meta.next_seq);
    let key = EventKey::State(StateKey::UserTitle);
    if title.is_none() && entities.current(&key).is_none() {
        return Ok(false);
    }
    if entities
        .upsert(Event::StateUpdate(StateField::UserTitle(title)))
        .is_none()
    {
        return Ok(false);
    }
    let Some(written) = entities.current(&key).cloned() else {
        return Ok(false);
    };
    let meta = SessionMeta {
        next_seq: entities.next_seq(),
        updated_at: UnixMillis(meta.updated_at.0.max(now.0)),
        ..meta
    };
    store.write(vec![written], meta).await?;
    Ok(true)
}
