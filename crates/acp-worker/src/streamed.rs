//! What streams to live subscribers, gathered for a moment: an agent can
//! say 200 chunks a second, more than any screen shows. Deltas that
//! continue each other merge into one; they go out at most
//! [`STREAM_DELAY`] after the first, and always before anything else the
//! subscribers are sent, so their order is kept.

use std::time::Duration;

use core_schema::live::LiveDelta;

/// How long a delta may wait for the ones after it: one 60 Hz frame,
/// half of the phone's.
pub(crate) const STREAM_DELAY: Duration = Duration::from_millis(16);

/// How much text one merged delta carries at most.
const MERGED_MAX: usize = 64 << 10;

#[derive(Debug, Default)]
pub(crate) struct Streamed {
    pending: Vec<LiveDelta>,
    since: Option<Duration>,
}

impl Streamed {
    /// Adds `delta`, seen at `now`; whether the pending deltas must go
    /// out now, as they hold enough text.
    pub(crate) fn push(&mut self, delta: LiveDelta, now: Duration) -> bool {
        self.since.get_or_insert(now);
        match self.pending.last_mut() {
            Some(last)
                if last.message_id == delta.message_id
                    && last.block_id == delta.block_id
                    && last.kind == delta.kind
                    && u64::from(last.byte_offset) + last.text.len() as u64
                        == u64::from(delta.byte_offset) =>
            {
                last.text.push_str(&delta.text);
            }
            _ => self.pending.push(delta),
        }
        self.pending
            .last()
            .is_some_and(|d| d.text.len() >= MERGED_MAX)
    }

    /// When the pending deltas must go out.
    pub(crate) fn deadline(&self) -> Option<Duration> {
        self.since.map(|since| since + STREAM_DELAY)
    }

    pub(crate) fn is_due(&self, now: Duration) -> bool {
        self.deadline().is_some_and(|at| now >= at)
    }

    /// The pending deltas, in order; none are left.
    pub(crate) fn take(&mut self) -> Vec<LiveDelta> {
        self.since = None;
        std::mem::take(&mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use core_schema::ids::{BlockId, MessageId};
    use core_schema::live::LiveBlockKind;

    use super::*;

    fn delta(message: &str, block: u32, at: u32, text: &str) -> LiveDelta {
        LiveDelta {
            message_id: MessageId(message.to_owned()),
            block_id: BlockId(block),
            kind: LiveBlockKind::Text,
            byte_offset: at,
            text: text.to_owned(),
        }
    }

    #[test]
    fn deltas_that_continue_each_other_merge() {
        let mut s = Streamed::default();
        let ms = Duration::from_millis;
        assert_eq!(s.deadline(), None);
        assert!(!s.push(delta("m", 0, 0, "ab"), ms(100)));
        assert!(!s.push(delta("m", 0, 2, "cd"), ms(105)));
        // Another block, then back: three, in order.
        s.push(delta("m", 1, 0, "x"), ms(106));
        s.push(delta("m", 0, 4, "ef"), ms(107));
        // A gap is never closed by merging.
        s.push(delta("m", 0, 9, "z"), ms(108));
        assert_eq!(s.deadline(), Some(ms(116)));
        assert!(!s.is_due(ms(115)) && s.is_due(ms(116)));
        assert_eq!(
            s.take(),
            [
                delta("m", 0, 0, "abcd"),
                delta("m", 1, 0, "x"),
                delta("m", 0, 4, "ef"),
                delta("m", 0, 9, "z"),
            ]
        );
        assert_eq!((s.deadline(), s.take()), (None, Vec::new()));
    }

    #[test]
    fn another_kind_or_message_is_not_merged() {
        let mut s = Streamed::default();
        s.push(delta("m", 0, 0, "a"), Duration::ZERO);
        let mut thinking = delta("m", 0, 1, "b");
        thinking.kind = LiveBlockKind::Thinking;
        s.push(thinking, Duration::ZERO);
        s.push(delta("n", 0, 2, "c"), Duration::ZERO);
        assert_eq!(s.take().len(), 3);
    }

    #[test]
    fn much_text_goes_out_at_once() {
        let mut s = Streamed::default();
        let chunk = "x".repeat(MERGED_MAX / 2);
        assert!(!s.push(delta("m", 0, 0, &chunk), Duration::ZERO));
        assert!(s.push(
            delta("m", 0, u32::try_from(chunk.len()).unwrap(), &chunk),
            Duration::ZERO
        ));
    }
}
