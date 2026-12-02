use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use core_ports::Clock;
use core_schema::ids::UnixMillis;

#[derive(Debug)]
struct State {
    wall_ms: u64,
    monotonic: Duration,
    sleepers: Vec<(Duration, Waker)>,
}

/// A clock that only moves when told to.
#[derive(Clone, Debug)]
pub struct ManualClock(Arc<Mutex<State>>);

impl ManualClock {
    #[must_use]
    pub fn new(wall: UnixMillis) -> Self {
        Self(Arc::new(Mutex::new(State {
            wall_ms: wall.0,
            monotonic: Duration::ZERO,
            sleepers: Vec::new(),
        })))
    }

    /// Moves both clocks forward and wakes every sleeper whose deadline passed.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn advance(&self, by: Duration) {
        let due: Vec<Waker> = {
            let mut s = self.0.lock().unwrap();
            s.monotonic += by;
            s.wall_ms += u64::try_from(by.as_millis()).expect("test durations fit in u64");
            let now = s.monotonic;
            let (due, waiting) = s
                .sleepers
                .drain(..)
                .partition(|(deadline, _)| *deadline <= now);
            s.sleepers = waiting;
            due.into_iter().map(|(_, w)| w).collect()
        };
        due.into_iter().for_each(Waker::wake);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> UnixMillis {
        UnixMillis(self.0.lock().unwrap().wall_ms)
    }

    fn monotonic(&self) -> Duration {
        self.0.lock().unwrap().monotonic
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        Sleep {
            clock: self.clone(),
            deadline: self.monotonic() + duration,
        }
    }
}

struct Sleep {
    clock: ManualClock,
    deadline: Duration,
}

impl Future for Sleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut s = self.clock.0.lock().unwrap();
        if s.monotonic >= self.deadline {
            Poll::Ready(())
        } else {
            s.sleepers.push((self.deadline, cx.waker().clone()));
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt as _;

    #[test]
    fn sleep_completes_only_after_advance() {
        let clock = ManualClock::new(UnixMillis(1_000));
        let mut sleep = Box::pin(clock.sleep(Duration::from_secs(5)));
        assert!(sleep.as_mut().now_or_never().is_none());
        clock.advance(Duration::from_secs(4));
        assert!(sleep.as_mut().now_or_never().is_none());
        clock.advance(Duration::from_secs(1));
        assert!(sleep.as_mut().now_or_never().is_some());
        assert_eq!(clock.now(), UnixMillis(6_000));
        assert_eq!(clock.monotonic(), Duration::from_secs(5));
    }
}
