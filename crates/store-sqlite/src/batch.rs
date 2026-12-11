use std::collections::BTreeSet;
use std::time::Duration;

use core_schema::event::EventKey;

/// Longest a streamed message update may wait before being written.
pub const MAX_BATCH_DELAY: Duration = Duration::from_millis(250);
/// Streamed bytes after which pending updates are written at once.
pub const MAX_BATCH_BYTES: usize = 4096;

/// The acp-worker's micro-batching (design §3). Streamed text reaches
/// clients live; the log only needs the message every 250 ms or 4 KiB, and
/// one row per message. Every other change (tool calls, approvals, turn
/// ends) is written at once, together with whatever is pending, so the log
/// never reorders entities.
///
/// It keeps which entities changed, not what they became: the worker's
/// entities hold that, and are read once per write rather than copied
/// with every streamed chunk.
///
/// Pure: the caller supplies the monotonic time and does the writing.
#[derive(Debug, Default)]
pub struct WriteBatcher {
    pending: BTreeSet<EventKey>,
    since: Option<Duration>,
    bytes: usize,
}

impl WriteBatcher {
    /// Notes that `key` changed, and says whether the caller must write
    /// now: `streamed` is how many bytes a streamed chunk added to it, or
    /// `None` for a change that is written at once.
    pub fn push(&mut self, key: EventKey, streamed: Option<usize>, now: Duration) -> bool {
        self.pending.insert(key);
        self.since.get_or_insert(now);
        match streamed {
            Some(bytes) => {
                self.bytes += bytes;
                self.bytes >= MAX_BATCH_BYTES || self.is_due(now)
            }
            None => true,
        }
    }

    /// When the pending changes must be written at the latest.
    #[must_use]
    pub fn deadline(&self) -> Option<Duration> {
        self.since.map(|since| since + MAX_BATCH_DELAY)
    }

    #[must_use]
    pub fn is_due(&self, now: Duration) -> bool {
        self.deadline().is_some_and(|deadline| now >= deadline)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// The entities to write, each once: the caller writes their current
    /// versions in `updated_seq` order.
    pub fn take(&mut self) -> BTreeSet<EventKey> {
        self.since = None;
        self.bytes = 0;
        std::mem::take(&mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::ids::{MessageId, TurnId};

    fn message(id: &str) -> EventKey {
        EventKey::Message(MessageId(id.to_owned()))
    }

    #[test]
    fn streamed_text_waits_for_time_or_bytes() {
        let mut batcher = WriteBatcher::default();
        let ms = Duration::from_millis;
        assert!(!batcher.push(message("m"), Some(1), ms(0)));
        assert!(!batcher.push(message("m"), Some(1), ms(100)));
        assert_eq!(batcher.deadline(), Some(ms(250)));
        assert!(batcher.push(message("m"), Some(1), ms(250)), "time is up");
        assert_eq!(batcher.take(), BTreeSet::from([message("m")]), "once");
        assert!(batcher.is_empty());
        assert_eq!(batcher.deadline(), None);

        let mut streamed = 0;
        while !batcher.push(message("m"), Some(500), ms(300)) {
            streamed += 500;
        }
        assert_eq!(streamed + 500, 4500, "flushed by streamed bytes");
    }

    #[test]
    fn other_changes_are_written_at_once_with_what_is_pending() {
        let mut batcher = WriteBatcher::default();
        assert!(!batcher.push(message("m"), Some(1), Duration::ZERO));
        assert!(batcher.push(EventKey::TurnEnded(TurnId(1)), None, Duration::ZERO));
        assert_eq!(
            batcher.take(),
            BTreeSet::from([message("m"), EventKey::TurnEnded(TurnId(1))])
        );
    }
}
