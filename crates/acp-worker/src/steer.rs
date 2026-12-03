//! The v1 adapter's steering state machine (design §6):
//! `Idle → Running(turn) → Cancelling → Draining(5 s) → Idle → Running(turn+1)`.
//!
//! v1 has one blocking `session/prompt` per turn and no steering, so the
//! adapter keeps at most one in flight. To take new input mid-turn the
//! core queues it and cancels the running turn; the next prompt waits until
//! the cancelled one has returned. An agent that does not return within
//! [`DRAIN_TIMEOUT`] of the cancellation is killed and its session loaded
//! again. v2 agents steer natively and never pass through here.
//!
//! Pure: the adapter feeds it what happened and does what it says.

use std::time::Duration;

use core_schema::ids::TurnId;

/// How long a cancelled `session/prompt` may take to return.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Running(TurnId),
    /// The turn is to be cancelled; `session/cancel` is being sent.
    Cancelling(TurnId),
    /// `session/cancel` was sent; waiting for the prompt to return.
    Draining {
        turn: TurnId,
        deadline: Duration,
    },
    /// The agent is being replaced after failing to drain.
    Restarting,
}

/// What the adapter must do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action<P> {
    SendPrompt {
        turn: TurnId,
        prompt: P,
    },
    SendCancel,
    /// Kill the agent, start it again and load the session.
    Restart,
}

/// `P` is whatever the adapter sends as a prompt.
#[derive(Debug)]
pub struct Steering<P> {
    state: State,
    /// A prompt that arrived while one was in flight.
    pending: Option<(TurnId, P)>,
}

impl<P> Default for Steering<P> {
    fn default() -> Self {
        Self {
            state: State::Idle,
            pending: None,
        }
    }
}

impl<P> Steering<P> {
    #[must_use]
    pub fn state(&self) -> State {
        self.state
    }

    /// The core starts `turn`. Sent at once when idle; otherwise held until
    /// the prompt in flight has returned.
    pub fn prompt(&mut self, turn: TurnId, prompt: P) -> Vec<Action<P>> {
        if self.state == State::Idle {
            self.state = State::Running(turn);
            vec![Action::SendPrompt { turn, prompt }]
        } else {
            self.pending = Some((turn, prompt));
            Vec::new()
        }
    }

    /// The core cancels `turn`. Nothing to do unless it is the one running.
    pub fn cancel(&mut self, turn: TurnId) -> Vec<Action<P>> {
        match self.state {
            State::Running(running) if running == turn => {
                self.state = State::Cancelling(turn);
                vec![Action::SendCancel]
            }
            _ => Vec::new(),
        }
    }

    /// `session/cancel` went out at `now` (monotonic).
    pub fn cancel_sent(&mut self, now: Duration) {
        if let State::Cancelling(turn) = self.state {
            self.state = State::Draining {
                turn,
                deadline: now + DRAIN_TIMEOUT,
            };
        }
    }

    /// When [`Self::tick`] must run next, if ever.
    #[must_use]
    pub fn deadline(&self) -> Option<Duration> {
        match self.state {
            State::Draining { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    /// The draining deadline is checked.
    pub fn tick(&mut self, now: Duration) -> Vec<Action<P>> {
        match self.state {
            State::Draining { deadline, .. } if now >= deadline => {
                self.state = State::Restarting;
                vec![Action::Restart]
            }
            _ => Vec::new(),
        }
    }

    /// The prompt in flight returned, however it ended.
    pub fn returned(&mut self) -> Vec<Action<P>> {
        match self.state {
            State::Running(_) | State::Cancelling(_) | State::Draining { .. } => self.idle(),
            State::Idle | State::Restarting => Vec::new(),
        }
    }

    /// The replacement agent has the session loaded.
    pub fn restarted(&mut self) -> Vec<Action<P>> {
        if self.state == State::Restarting {
            self.idle()
        } else {
            Vec::new()
        }
    }

    /// Which turn the prompt in flight belongs to.
    #[must_use]
    pub fn in_flight(&self) -> Option<TurnId> {
        match self.state {
            State::Running(turn) | State::Cancelling(turn) | State::Draining { turn, .. } => {
                Some(turn)
            }
            State::Idle | State::Restarting => None,
        }
    }

    fn idle(&mut self) -> Vec<Action<P>> {
        self.state = State::Idle;
        match self.pending.take() {
            Some((turn, prompt)) => self.prompt(turn, prompt),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: TurnId = TurnId(1);
    const T2: TurnId = TurnId(2);

    #[test]
    fn one_prompt_in_flight_at_a_time() {
        let mut s = Steering::default();
        assert_eq!(
            s.prompt(T1, "a"),
            vec![Action::SendPrompt {
                turn: T1,
                prompt: "a"
            }]
        );
        assert_eq!(s.prompt(T2, "b"), Vec::new(), "held while a is in flight");
        assert_eq!(
            s.returned(),
            vec![Action::SendPrompt {
                turn: T2,
                prompt: "b"
            }]
        );
        assert_eq!(s.state(), State::Running(T2));
    }

    #[test]
    fn cancelling_drains_before_the_next_prompt() {
        let mut s = Steering::default();
        s.prompt(T1, "a");
        assert_eq!(s.cancel(T2), Vec::new(), "not the running turn");
        assert_eq!(s.cancel(T1), vec![Action::SendCancel]);
        assert_eq!(s.cancel(T1), Vec::new(), "cancelled once");
        s.cancel_sent(Duration::from_secs(10));
        assert_eq!(s.deadline(), Some(Duration::from_secs(15)));
        assert_eq!(
            s.prompt(T2, "b"),
            Vec::new(),
            "never sent before the return"
        );
        assert_eq!(s.tick(Duration::from_secs(14)), Vec::new());
        assert_eq!(
            s.returned(),
            vec![Action::SendPrompt {
                turn: T2,
                prompt: "b"
            }]
        );
    }

    #[test]
    fn an_agent_that_does_not_drain_is_restarted() {
        let mut s = Steering::default();
        s.prompt(T1, "a");
        s.cancel(T1);
        s.cancel_sent(Duration::ZERO);
        s.prompt(T2, "b");
        assert_eq!(s.tick(DRAIN_TIMEOUT), vec![Action::Restart]);
        assert_eq!(s.in_flight(), None);
        // The killed agent's prompt never returns; a late return changes nothing.
        assert_eq!(s.returned(), Vec::new());
        assert_eq!(
            s.restarted(),
            vec![Action::SendPrompt {
                turn: T2,
                prompt: "b"
            }]
        );
    }
}
