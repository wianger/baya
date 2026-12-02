use std::sync::{Arc, Mutex};

use core_ports::{PortResult, PushSink, SealedPush};

/// Records every push instead of sending it.
#[derive(Clone, Debug, Default)]
pub struct MemPushSink(Arc<Mutex<Vec<SealedPush>>>);

impl MemPushSink {
    /// Everything sent so far, oldest first.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    #[must_use]
    pub fn sent(&self) -> Vec<SealedPush> {
        self.0.lock().unwrap().clone()
    }
}

impl PushSink for MemPushSink {
    async fn send(&self, push: SealedPush) -> PortResult<()> {
        self.0.lock().unwrap().push(push);
        Ok(())
    }
}
