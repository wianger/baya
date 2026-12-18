//! The remote desktop (design §8), one stream per host, held by the client
//! that started it.
//!
//! An actor owns the [`ScreenBackend`] and runs its calls one at a time;
//! the daemon reaches it only through [`Screens`]. Another client is
//! refused while one holds the screen. Each start is a hold of its own,
//! which pairing and stopping name: a stop meant for an earlier start,
//! as from a view closed while the next opened, never ends a later one. The holder's link dropping, or
//! turning to a relay, ends its stream, as does the daemon starting: a
//! stream left over from a daemon that died is no one's.
//!
//! Each call reaches the actor when it is made, not when its answer is
//! awaited: the actor sees calls in the daemon's order.

use std::sync::Arc;
use std::time::Duration;

use core_ports::{ScreenBackend, ScreenPairing};
use core_schema::control::Reply;
use core_schema::control::{Refusal, Refused};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

/// Who holds the screen: a peer of the daemon's, by its connection.
type Holder = u64;

/// A start's hold on the screen: random, so none names another start's,
/// before a restart of the daemon or after.
type Hold = u64;

enum Call {
    Start {
        peer: Holder,
        done: oneshot::Sender<Reply>,
    },
    Pair {
        peer: Holder,
        hold: Hold,
        pairing: ScreenPairing,
        done: oneshot::Sender<Reply>,
    },
    /// Ends `peer`'s hold `hold`, or, `None`, any hold of `peer`'s.
    Stop {
        peer: Holder,
        hold: Option<Hold>,
        done: Option<oneshot::Sender<Reply>>,
    },
    /// The pairing job `job` is over.
    Paired { job: u64 },
    /// A failed stop is tried again, if it is still the failure `round`;
    /// the next waits twice `delay`.
    Restop { delay: Duration, round: u64 },
}

/// The daemon's way to the screen actor.
#[derive(Clone, Debug)]
pub struct Screens {
    calls: mpsc::UnboundedSender<Call>,
}

impl Screens {
    /// Starts the actor over `backend`. Its first act is to take away a
    /// screen left over from before.
    #[must_use]
    pub fn spawn<S: ScreenBackend + 'static>(backend: S) -> Self {
        let (calls, inbox) = mpsc::unbounded_channel();
        tokio::spawn(run(backend, inbox, calls.downgrade()));
        Self { calls }
    }

    /// Sends `call` now; the answer is awaited later.
    fn ask(
        &self,
        call: Call,
        answer: oneshot::Receiver<Reply>,
    ) -> impl Future<Output = Reply> + use<> {
        let sent = self.calls.send(call).is_ok();
        async move {
            if !sent {
                return Reply::Refused(off());
            }
            answer.await.unwrap_or_else(|_| Reply::Refused(off()))
        }
    }

    pub(crate) fn start(&self, peer: Holder) -> impl Future<Output = Reply> + use<> {
        let (done, answer) = oneshot::channel();
        self.ask(Call::Start { peer, done }, answer)
    }

    /// `peer` pairs with the streamer.
    pub(crate) fn pair(
        &self,
        (peer, hold): (Holder, Hold),
        pairing: ScreenPairing,
    ) -> impl Future<Output = Reply> + use<> {
        let (done, answer) = oneshot::channel();
        self.ask(
            Call::Pair {
                peer,
                hold,
                pairing,
                done,
            },
            answer,
        )
    }

    pub(crate) fn stop(&self, peer: Holder, hold: Hold) -> impl Future<Output = Reply> + use<> {
        let (done, answer) = oneshot::channel();
        self.ask(
            Call::Stop {
                peer,
                hold: Some(hold),
                done: Some(done),
            },
            answer,
        )
    }

    /// `peer`'s link is gone, or no longer direct: a screen it holds goes.
    pub(crate) fn gone(&self, peer: Holder) {
        let _ = self.calls.send(Call::Stop {
            peer,
            hold: None,
            done: None,
        });
    }
}

/// A pairing PIN as Moonlight makes them: four digits.
fn valid_pin(pin: &str) -> bool {
    pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())
}

/// How long after a failed stop it is tried again, at first and at most.
const RESTOP_FIRST: Duration = Duration::from_secs(1);
const RESTOP_MAX: Duration = Duration::from_secs(30);

async fn run<S: ScreenBackend + 'static>(
    backend: S,
    mut calls: mpsc::UnboundedReceiver<Call>,
    again: mpsc::WeakUnboundedSender<Call>,
) {
    let cleared = backend.stop().await;
    let mut actor = Actor {
        backend: Arc::new(backend),
        state: State::Off,
        pairing: None,
        jobs: 0,
        round: 0,
        again,
    };
    // What a daemon before this one left streaming ends before any start.
    if let Err(e) = cleared {
        crate::daemon::log(&format!("clearing the remote desktop: {e}"));
        actor.stopping(None);
    }
    while let Some(call) = calls.recv().await {
        match call {
            Call::Start { peer, done } => {
                let _ = done.send(actor.start(peer).await);
            }
            Call::Pair {
                peer,
                hold,
                pairing,
                done,
            } => actor.pair((peer, hold), pairing, done),
            Call::Paired { job } => {
                if actor.pairing.as_ref().is_some_and(|(j, _)| *j == job) {
                    actor.pairing = None;
                }
            }
            Call::Stop { peer, hold, done } => {
                let reply = actor.stop(peer, hold).await;
                if let Some(done) = done {
                    let _ = done.send(reply);
                }
            }
            Call::Restop { delay, round } => actor.restop(delay, round).await,
        }
    }
    actor.unpair();
    if actor.state != State::Off
        && let Err(e) = actor.backend.stop().await
    {
        crate::daemon::log(&format!("stopping the remote desktop as collied ends: {e}"));
    }
}

/// Where the screen stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Off,
    /// Streaming to `peer`, by its start `hold`.
    On {
        peer: Holder,
        hold: Hold,
    },
    /// Its stop failed: tried again until it ends, before any new start,
    /// and the hold it was, if it was one's, is kept so asking again tries
    /// again. None: what was up when the daemon began.
    Stopping {
        holder: Option<(Holder, Hold)>,
    },
}

/// The screen as the actor holds it.
struct Actor<S> {
    backend: Arc<S>,
    state: State,
    /// The pairing under way, by its job's number.
    pairing: Option<(u64, AbortHandle)>,
    /// Pairing jobs numbered so far.
    jobs: u64,
    /// Failed stops so far: a retry of an earlier one changes nothing.
    round: u64,
    /// The actor's own way back, for what it does later.
    again: mpsc::WeakUnboundedSender<Call>,
}

impl<S: ScreenBackend + 'static> Actor<S> {
    async fn start(&mut self, peer: Holder) -> Reply {
        match self.state {
            State::On { peer: p, .. } if p != peer => {
                return Reply::Refused(Refusal::new(
                    Refused::ScreenBusy,
                    "another device is using the remote desktop",
                ));
            }
            // The last stream first ends, or nothing new starts.
            State::Stopping { .. } => {
                if let Err(e) = self.backend.stop().await {
                    return Reply::Refused(Refusal::new(
                        Refused::ScreenFailed,
                        format!("the last stream has not ended yet: {e}"),
                    ));
                }
                self.state = State::Off;
            }
            State::On { .. } | State::Off => {}
        }
        self.unpair();
        match self.backend.start().await {
            Ok(screen) => {
                // Random, so a stop meant for a start before a restart of
                // the daemon never names a later one.
                let hold = u64::from_le_bytes(crate::daemon::random());
                self.state = State::On { peer, hold };
                Reply::Screen {
                    port: screen.port,
                    width: screen.width,
                    height: screen.height,
                    hold,
                }
            }
            Err(e) => {
                // Whatever was up is no use to the holder now.
                if let State::On { peer, hold } = self.state {
                    self.end((peer, hold)).await.ok();
                }
                Reply::Refused(Refusal::new(
                    Refused::ScreenFailed,
                    format!("the remote desktop did not start: {e}"),
                ))
            }
        }
    }

    /// Pairs off the actor's loop: a stop, the holder gone or a newer
    /// pairing ends it, and nothing waits behind it. What it already
    /// changed on the streamer the backend finishes, and the next pairing
    /// waits for that there.
    fn pair(&mut self, held: (Holder, Hold), pairing: ScreenPairing, done: oneshot::Sender<Reply>) {
        if self.state
            != (State::On {
                peer: held.0,
                hold: held.1,
            })
        {
            let _ = done.send(Reply::Refused(Refusal::new(
                Refused::ScreenOff,
                "start the remote desktop first",
            )));
            return;
        }
        if !valid_pin(&pairing.pin) {
            let _ = done.send(Reply::Refused(Refusal::new(
                Refused::BadPin,
                "a pairing PIN is four digits",
            )));
            return;
        }
        self.unpair();
        self.jobs += 1;
        let (backend, again, number) = (self.backend.clone(), self.again.clone(), self.jobs);
        let job = tokio::spawn(async move {
            let reply = match backend.pair(&pairing).await {
                Ok(()) => Reply::Done,
                Err(e) => Reply::Refused(Refusal::new(
                    Refused::PairingFailed,
                    format!("pairing failed: {e}"),
                )),
            };
            let _ = done.send(reply);
            if let Some(again) = again.upgrade() {
                let _ = again.send(Call::Paired { job: number });
            }
        });
        self.pairing = Some((number, job.abort_handle()));
    }

    /// Ends the pairing under way, if one is: its asker hears the screen
    /// is off.
    fn unpair(&mut self) {
        if let Some((_, job)) = self.pairing.take() {
            job.abort();
        }
    }

    /// Ends `peer`'s hold `hold`, or any of its holds: done also when it
    /// holds nothing, or a later hold. One whose stop failed is tried
    /// again, and done once it ends.
    async fn stop(&mut self, peer: Holder, hold: Option<Hold>) -> Reply {
        let theirs = match self.state {
            State::On { peer: p, hold: h }
            | State::Stopping {
                holder: Some((p, h)),
            } if p == peer && hold.is_none_or(|asked| asked == h) => (p, h),
            _ => return Reply::Done,
        };
        match self.end(theirs).await {
            Ok(()) => Reply::Done,
            Err(e) => Reply::Refused(Refusal::new(
                Refused::ScreenFailed,
                format!("the stream did not end yet: {e}; it is tried again"),
            )),
        }
    }

    /// Stops the stream `held` streams: off if it ends, else stopping,
    /// tried again before long.
    async fn end(&mut self, held: (Holder, Hold)) -> Result<(), String> {
        self.unpair();
        match self.backend.stop().await {
            Ok(()) => {
                self.state = State::Off;
                Ok(())
            }
            Err(e) => {
                crate::daemon::log(&format!("stopping the remote desktop: {e}"));
                if !matches!(self.state, State::Stopping { .. }) {
                    self.stopping(Some(held));
                }
                Err(e.to_string())
            }
        }
    }

    /// Tries a failed stop again, waiting `delay` (doubled) after another
    /// failure.
    async fn restop(&mut self, delay: Duration, round: u64) {
        if round != self.round || !matches!(self.state, State::Stopping { .. }) {
            return;
        }
        match self.backend.stop().await {
            Ok(()) => {
                self.state = State::Off;
                crate::daemon::log("the remote desktop stopped at last");
            }
            Err(e) => {
                crate::daemon::log(&format!("stopping the remote desktop again: {e}"));
                self.restop_after((delay * 2).min(RESTOP_MAX));
            }
        }
    }

    /// A stop failed: stopping, `holder`'s if it was one's, and tried
    /// again before long, as a failure of its own.
    fn stopping(&mut self, holder: Option<(Holder, Hold)>) {
        self.state = State::Stopping { holder };
        self.round += 1;
        self.restop_after(RESTOP_FIRST);
    }

    fn restop_after(&self, delay: Duration) {
        let (again, round) = (self.again.clone(), self.round);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(again) = again.upgrade() {
                let _ = again.send(Call::Restop { delay, round });
            }
        });
    }
}

fn off() -> Refusal {
    Refusal::new(Refused::ScreenOff, "the remote desktop is not running")
}

#[cfg(test)]
mod tests {
    use super::valid_pin;

    #[test]
    fn pins_are_four_digits() {
        assert!(valid_pin("0042"));
        assert!(!valid_pin("042"));
        assert!(!valid_pin("00420"));
        assert!(!valid_pin("12a4"));
        assert!(!valid_pin("١٢٣٤"));
    }
}
