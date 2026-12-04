use std::sync::{Arc, Mutex};

use core_ports::{PortError, PortResult, Screen, ScreenBackend, ScreenRequest};

/// The port the fake streamer says it serves at.
pub const FAKE_SCREEN_PORT: u16 = 27_340;

/// What a [`FakeScreenBackend`] was asked, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenCall {
    Start(ScreenRequest),
    Pair {
        pin: String,
        name: String,
        addrs: Vec<String>,
    },
    Stop,
}

#[derive(Debug, Default)]
struct State {
    calls: Vec<ScreenCall>,
    up: Option<ScreenRequest>,
    /// Pairing fails: nobody asked the streamer to pair.
    unpaired: bool,
}

/// A remote desktop that only remembers: the virtual screen it would show
/// and every call made to it.
#[derive(Clone, Debug, Default)]
pub struct FakeScreenBackend(Arc<Mutex<State>>);

impl FakeScreenBackend {
    /// Every call so far.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    #[must_use]
    pub fn calls(&self) -> Vec<ScreenCall> {
        self.0.lock().unwrap().calls.clone()
    }

    /// The virtual screen that is up.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    #[must_use]
    pub fn up(&self) -> Option<ScreenRequest> {
        self.0.lock().unwrap().up
    }

    /// Pairing fails from now on, as when no client asked the streamer.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn refuse_pairing(&self) {
        self.0.lock().unwrap().unpaired = true;
    }
}

impl ScreenBackend for FakeScreenBackend {
    async fn start(&self, request: ScreenRequest) -> PortResult<Screen> {
        let mut state = self.0.lock().unwrap();
        state.calls.push(ScreenCall::Start(request));
        state.up = Some(request);
        Ok(Screen {
            port: FAKE_SCREEN_PORT,
        })
    }

    async fn pair(&self, pin: &str, name: &str, addrs: &[String]) -> PortResult<()> {
        let mut state = self.0.lock().unwrap();
        state.calls.push(ScreenCall::Pair {
            pin: pin.to_owned(),
            name: name.to_owned(),
            addrs: addrs.to_vec(),
        });
        if state.unpaired {
            return Err(PortError::Refused("no client asked to pair".to_owned()));
        }
        Ok(())
    }

    async fn stop(&self) -> PortResult<()> {
        let mut state = self.0.lock().unwrap();
        state.calls.push(ScreenCall::Stop);
        state.up = None;
        Ok(())
    }
}
