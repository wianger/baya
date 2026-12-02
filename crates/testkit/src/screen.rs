use std::sync::{Arc, Mutex};

use core_ports::{PortError, PortResult, ScreenBackend, ScreenRequest, ScreenSession};

/// Hands out fake streamer sessions and tracks which are running.
#[derive(Clone, Debug, Default)]
pub struct FakeScreenBackend(Arc<Mutex<(u32, Vec<u32>)>>);

impl FakeScreenBackend {
    /// IDs of sessions started and not yet stopped.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    #[must_use]
    pub fn running(&self) -> Vec<u32> {
        self.0.lock().unwrap().1.clone()
    }
}

impl ScreenBackend for FakeScreenBackend {
    async fn start(&self, _request: ScreenRequest) -> PortResult<ScreenSession> {
        let mut state = self.0.lock().unwrap();
        state.0 += 1;
        let id = state.0;
        state.1.push(id);
        Ok(ScreenSession {
            id,
            https_port: 47_984,
            rtsp_port: 48_010,
            udp_ports: vec![47_998, 47_999, 48_000],
        })
    }

    async fn stop(&self, id: u32) -> PortResult<()> {
        let mut state = self.0.lock().unwrap();
        let before = state.1.len();
        state.1.retain(|running| *running != id);
        if state.1.len() == before {
            Err(PortError::NotFound)
        } else {
            Ok(())
        }
    }
}
