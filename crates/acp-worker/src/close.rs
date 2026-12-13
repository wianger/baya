//! Closing a session for good (design §6, G-2): what `acp-worker close`
//! does once its work landed or its worktree was discarded. No agent is
//! reached: the log is taken over as a worker starting takes it over, the
//! prompts waiting are dropped, and the log says how the session ended.
//! Closing a closed session changes nothing.

use std::sync::Arc;

use core_ports::{Clock, EventStore, PortResult, Rng};
use core_schema::event::{Closed, Persisted};

use crate::core::{Core, Now, Steering};

/// Closes the session `store` holds.
///
/// # Errors
/// The store fails.
pub async fn close<S: EventStore, C: Clock>(
    store: &S,
    closed: Closed,
    clock: &C,
    rng: Arc<dyn Rng>,
) -> PortResult<()> {
    let log = store_sqlite::read_all(store).await?;
    let meta = store.meta().await?;
    let now = Now {
        wall: clock.now(),
        mono: clock.monotonic(),
    };
    // No agent speaks: how it would steer does not matter.
    let mut core = Core::start(log, meta, Steering::Native, rng, now);
    if core.closed().is_some() {
        return Ok(());
    }
    core.close(closed, now);
    let mut keys: Vec<_> = core
        .take_effects()
        .changed
        .into_iter()
        .map(|c| c.key)
        .collect();
    keys.sort();
    keys.dedup();
    let entities = core.entities();
    let mut events: Vec<Persisted> = keys
        .iter()
        .filter_map(|key| entities.current(key).cloned())
        .collect();
    events.sort_by_key(|p| p.updated_seq);
    store.write(events, core.meta(clock.now())).await
}
