use std::sync::{Arc, Mutex};

use core_ports::{PortError, PortResult, Screen, ScreenBackend};

/// The port the fake streamer says it serves at.
pub const FAKE_SCREEN_PORT: u16 = 27_340;

/// The size of the fake host's main screen.
pub const FAKE_SCREEN_SIZE: (u16, u16) = (2560, 1440);

/// What a [`FakeScreenBackend`] was asked, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenCall {
    Start,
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
    /// A stream is up.
    up: bool,
    /// Pairing fails: nobody asked the streamer to pair.
    unpaired: bool,
    /// Pairing never ends.
    hung: bool,
    /// The next this many stops fail, the stream left up.
    failing_stops: u32,
}

/// A remote desktop that only remembers: whether it would stream, and
/// every call made to it.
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

    /// Whether a stream is up.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    #[must_use]
    pub fn up(&self) -> bool {
        self.0.lock().unwrap().up
    }

    /// Pairing fails from now on, as when no client asked the streamer.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn refuse_pairing(&self) {
        self.0.lock().unwrap().unpaired = true;
    }

    /// Pairing never ends from now on, as when the streamer stalls.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn hang_pairing(&self) {
        self.0.lock().unwrap().hung = true;
    }

    /// The next `times` stops fail and leave the stream up.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn fail_stops(&self, times: u32) {
        self.0.lock().unwrap().failing_stops = times;
    }
}

impl ScreenBackend for FakeScreenBackend {
    async fn start(&self) -> PortResult<Screen> {
        let mut state = self.0.lock().unwrap();
        state.calls.push(ScreenCall::Start);
        state.up = true;
        Ok(Screen {
            port: FAKE_SCREEN_PORT,
            width: FAKE_SCREEN_SIZE.0,
            height: FAKE_SCREEN_SIZE.1,
        })
    }

    async fn pair(&self, pin: &str, name: &str, addrs: &[String]) -> PortResult<()> {
        let hung = {
            let mut state = self.0.lock().unwrap();
            state.calls.push(ScreenCall::Pair {
                pin: pin.to_owned(),
                name: name.to_owned(),
                addrs: addrs.to_vec(),
            });
            if state.unpaired {
                return Err(PortError::Refused("no client asked to pair".to_owned()));
            }
            state.hung
        };
        if hung {
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn stop(&self) -> PortResult<()> {
        let mut state = self.0.lock().unwrap();
        state.calls.push(ScreenCall::Stop);
        if state.failing_stops > 0 {
            state.failing_stops -= 1;
            return Err(PortError::Io("the streamer would not stop".to_owned()));
        }
        state.up = false;
        Ok(())
    }
}
