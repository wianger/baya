use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use core_ports::{PortResult, PushOutcome, PushSink, SealedPush};

#[derive(Debug, Default)]
struct State {
    sent: Vec<SealedPush>,
    /// Tokens the fake push service no longer knows.
    invalid: BTreeSet<String>,
}

/// Records every push instead of sending it.
#[derive(Clone, Debug, Default)]
pub struct MemPushSink(Arc<Mutex<State>>);

impl MemPushSink {
    /// Everything sent so far, oldest first; pushes to invalid tokens
    /// included.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    #[must_use]
    pub fn sent(&self) -> Vec<SealedPush> {
        self.0.lock().unwrap().sent.clone()
    }

    /// From now on, pushes to `token` come back as
    /// [`PushOutcome::TokenInvalidated`].
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn invalidate(&self, token: &str) {
        self.0.lock().unwrap().invalid.insert(token.to_owned());
    }
}

impl PushSink for MemPushSink {
    async fn send(&self, push: SealedPush) -> PortResult<PushOutcome> {
        let mut state = self.0.lock().unwrap();
        let outcome = if state.invalid.contains(&push.token) {
            PushOutcome::TokenInvalidated
        } else {
            PushOutcome::Delivered
        };
        state.sent.push(push);
        Ok(outcome)
    }
}
