//! The remote desktop (design §8), one stream per host, held by the client
//! that started it.
//!
//! An actor owns the [`ScreenBackend`] and runs its calls one at a time;
//! the daemon reaches it only through [`Screens`]. Another client is
//! refused while one holds the screen. The holder's link dropping, or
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

enum Call {
    Start {
        peer: Holder,
        done: oneshot::Sender<Reply>,
    },
    Pair {
        peer: Holder,
        pin: String,
        name: String,
        addrs: Vec<String>,
        done: oneshot::Sender<Reply>,
    },
    Stop {
        peer: Holder,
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
        peer: Holder,
        pin: String,
        name: String,
        addrs: Vec<String>,
    ) -> impl Future<Output = Reply> + use<> {
        let (done, answer) = oneshot::channel();
        self.ask(
            Call::Pair {
                peer,
                pin,
                name,
                addrs,
                done,
            },
            answer,
        )
    }

    pub(crate) fn stop(&self, peer: Holder) -> impl Future<Output = Reply> + use<> {
        let (done, answer) = oneshot::channel();
        self.ask(
            Call::Stop {
                peer,
                done: Some(done),
            },
            answer,
        )
    }

    /// `peer`'s link is gone, or no longer direct: a screen it holds goes.
    pub(crate) fn gone(&self, peer: Holder) {
        let _ = self.calls.send(Call::Stop { peer, done: None });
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
    let mut holder: Option<Holder> = None;
    while let Some(call) = calls.recv().await {
        match call {
            Call::Start { peer, done } => {
                let reply = if holder.is_some_and(|h| h != peer) {
                    Reply::Refused(Refusal::new(
                        Refused::ScreenBusy,
                        "another device is using the remote desktop",
                    ))
                } else {
                    match backend.start().await {
                        Ok(screen) => {
                            holder = Some(peer);
                            Reply::Screen {
                                port: screen.port,
                                width: screen.width,
                                height: screen.height,
                            }
                        }
                        Err(e) => {
                            // Whatever was up is no use to the holder now.
                            if holder.take().is_some() {
                                let _ = backend.stop().await;
                            }
                            Reply::Refused(Refusal::new(
                                Refused::ScreenFailed,
                                format!("the remote desktop did not start: {e}"),
                            ))
                        }
                    }
                };
                let _ = done.send(reply);
            }
            Call::Pair {
                peer,
                pin,
                name,
                addrs,
                done,
            } => {
                let reply = if holder != Some(peer) {
                    Reply::Refused(Refusal::new(
                        Refused::ScreenOff,
                        "start the remote desktop first",
                    ))
                } else if !valid_pin(&pin) {
                    Reply::Refused(Refusal::new(
                        Refused::BadPin,
                        "a pairing PIN is four digits",
                    ))
                } else {
                    match backend.pair(&pin, &name, &addrs).await {
                        Ok(()) => Reply::Done,
                        Err(e) => Reply::Refused(Refusal::new(
                            Refused::PairingFailed,
                            format!("pairing failed: {e}"),
                        )),
                    }
                };
                let _ = done.send(reply);
            }
            Call::Stop { peer, done } => {
                let reply = if holder == Some(peer) {
                    holder = None;
                    match backend.stop().await {
                        Ok(()) => Reply::Done,
                        Err(e) => {
                            crate::daemon::log(&format!("stopping the remote desktop: {e}"));
                            Reply::Refused(Refusal::new(
                                Refused::ScreenFailed,
                                format!("the stream did not end: {e}"),
                            ))
                        }
                    }
                } else {
                    Reply::Done
                };
                if let Some(done) = done {
                    let _ = done.send(reply);
                }
            }
        }
    }
    if holder.is_some() {
        let _ = backend.stop().await;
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
