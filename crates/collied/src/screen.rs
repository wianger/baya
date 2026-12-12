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

use core_ports::ScreenBackend;
use core_schema::control::Reply;
use core_schema::control::{Refusal, Refused};
use tokio::sync::{mpsc, oneshot};

/// Who holds the screen: a peer of the daemon's, by its connection.
type Holder = u64;

/// A start's hold on the screen.
type Hold = u64;

enum Call {
    Start {
        peer: Holder,
        done: oneshot::Sender<Reply>,
    },
    Pair {
        peer: Holder,
        hold: Hold,
        pin: String,
        name: String,
        addrs: Vec<String>,
        done: oneshot::Sender<Reply>,
    },
    /// Ends `peer`'s hold `hold`, or, `None`, any hold of `peer`'s.
    Stop {
        peer: Holder,
        hold: Option<Hold>,
        done: Option<oneshot::Sender<Reply>>,
    },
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
        tokio::spawn(run(backend, inbox));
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

    /// `peer`, known to the network as `name` at `addrs`, pairs with `pin`.
    pub(crate) fn pair(
        &self,
        (peer, hold): (Holder, Hold),
        pin: String,
        name: String,
        addrs: Vec<String>,
    ) -> impl Future<Output = Reply> + use<> {
        let (done, answer) = oneshot::channel();
        self.ask(
            Call::Pair {
                peer,
                hold,
                pin,
                name,
                addrs,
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

async fn run<S: ScreenBackend>(backend: S, mut calls: mpsc::UnboundedReceiver<Call>) {
    if let Err(e) = backend.stop().await {
        crate::daemon::log(&format!("clearing the remote desktop: {e}"));
    }
    let mut actor = Actor {
        backend,
        holder: None,
        holds: 0,
    };
    while let Some(call) = calls.recv().await {
        match call {
            Call::Start { peer, done } => {
                let _ = done.send(actor.start(peer).await);
            }
            Call::Pair {
                peer,
                hold,
                pin,
                name,
                addrs,
                done,
            } => {
                let reply = actor.pair((peer, hold), &pin, &name, &addrs).await;
                let _ = done.send(reply);
            }
            Call::Stop { peer, hold, done } => {
                let reply = actor.stop(peer, hold).await;
                if let Some(done) = done {
                    let _ = done.send(reply);
                }
            }
        }
    }
    if actor.holder.is_some()
        && let Err(e) = actor.backend.stop().await
    {
        crate::daemon::log(&format!("stopping the remote desktop as collied ends: {e}"));
    }
}

/// The screen as the actor holds it.
struct Actor<S> {
    backend: S,
    /// Who holds the screen, and by which start.
    holder: Option<(Holder, Hold)>,
    /// The starts so far: the last one's hold.
    holds: Hold,
}

impl<S: ScreenBackend> Actor<S> {
    async fn start(&mut self, peer: Holder) -> Reply {
        if self.holder.is_some_and(|(h, _)| h != peer) {
            return Reply::Refused(Refusal::new(
                Refused::ScreenBusy,
                "another device is using the remote desktop",
            ));
        }
        match self.backend.start().await {
            Ok(screen) => {
                self.holds += 1;
                self.holder = Some((peer, self.holds));
                Reply::Screen {
                    port: screen.port,
                    width: screen.width,
                    height: screen.height,
                    hold: self.holds,
                }
            }
            Err(e) => {
                // Whatever was up is no use to the holder now.
                if self.holder.take().is_some()
                    && let Err(e) = self.backend.stop().await
                {
                    crate::daemon::log(&format!(
                        "stopping the remote desktop after a failed start: {e}"
                    ));
                }
                Reply::Refused(Refusal::new(
                    Refused::ScreenFailed,
                    format!("the remote desktop did not start: {e}"),
                ))
            }
        }
    }

    async fn pair(&self, held: (Holder, Hold), pin: &str, name: &str, addrs: &[String]) -> Reply {
        if self.holder != Some(held) {
            return Reply::Refused(Refusal::new(
                Refused::ScreenOff,
                "start the remote desktop first",
            ));
        }
        if !valid_pin(pin) {
            return Reply::Refused(Refusal::new(
                Refused::BadPin,
                "a pairing PIN is four digits",
            ));
        }
        match self.backend.pair(pin, name, addrs).await {
            Ok(()) => Reply::Done,
            Err(e) => Reply::Refused(Refusal::new(
                Refused::PairingFailed,
                format!("pairing failed: {e}"),
            )),
        }
    }

    /// Ends `peer`'s hold `hold`, or any of its holds: done also when it
    /// holds nothing, or a later hold.
    async fn stop(&mut self, peer: Holder, hold: Option<Hold>) -> Reply {
        let theirs = self
            .holder
            .is_some_and(|(p, h)| p == peer && hold.is_none_or(|hold| hold == h));
        if !theirs {
            return Reply::Done;
        }
        self.holder = None;
        match self.backend.stop().await {
            Ok(()) => Reply::Done,
            Err(e) => {
                crate::daemon::log(&format!("stopping the remote desktop: {e}"));
                Reply::Refused(Refusal::new(
                    Refused::ScreenFailed,
                    format!("the stream did not end: {e}"),
                ))
            }
        }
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
