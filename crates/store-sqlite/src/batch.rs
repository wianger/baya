use std::collections::BTreeMap;
use std::time::Duration;

use core_schema::codec;
use core_schema::event::{Event, EventKey, Persisted};

/// Longest a streamed message update may wait before being written.
pub const MAX_BATCH_DELAY: Duration = Duration::from_millis(250);
/// Streamed bytes after which pending updates are written at once.
pub const MAX_BATCH_BYTES: usize = 4096;

/// The acp-worker's micro-batching (design §3). Streamed text reaches
/// clients live; the log only needs the message every 250 ms or 4 KiB, and
/// one row per message, so pending upserts of the same message collapse
/// into the newest. Every other event (tool calls, approvals, turn ends) is
/// written at once, together with whatever is pending, so the log never
/// reorders entities.
///
/// Pure: the caller supplies the monotonic time and does the writing.
#[derive(Debug, Default)]
pub struct WriteBatcher {
    pending: BTreeMap<EventKey, Persisted>,
    since: Option<Duration>,
    bytes: usize,
    /// Encoded size of the last version seen of each streaming message.
    sizes: BTreeMap<EventKey, usize>,
}

impl WriteBatcher {
    /// Queues an event and says whether the caller must flush now.
    pub fn push(&mut self, persisted: Persisted, now: Duration) -> bool {
        let key = persisted.event.key();
        let streams = matches!(persisted.event, Event::MessageUpsert(_));
        if streams {
            let size = codec::encode(&persisted.event).len();
            let previous = self.sizes.insert(key.clone(), size).unwrap_or(0);
            self.bytes += size.saturating_sub(previous);
        } else if matches!(persisted.event, Event::TurnEnded { .. }) {
            // Messages of an ended turn stop growing.
            self.sizes.clear();
        }
        self.pending.insert(key, persisted);
        self.since.get_or_insert(now);
        !streams || self.bytes >= MAX_BATCH_BYTES || self.is_due(now)
    }

    /// When the pending events must be written at the latest.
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

    /// Everything pending, in `updated_seq` order: one write.
    pub fn take(&mut self) -> Vec<Persisted> {
        self.since = None;
        self.bytes = 0;
        let mut out: Vec<Persisted> = std::mem::take(&mut self.pending).into_values().collect();
        out.sort_by_key(|p| p.updated_seq);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::event::{Block, BlockContent, MessageUpsert, Role, StopReason};
    use core_schema::ids::{BlockId, MessageId, Seq, TurnId};

    fn message(seq: u64, text: &str) -> Persisted {
        Persisted {
            created_seq: Seq(1),
            updated_seq: Seq(seq),
            event: Event::MessageUpsert(MessageUpsert {
                id: MessageId("m".to_owned()),
                role: Role::Agent,
                blocks: vec![Block {
                    id: BlockId(0),
                    content: BlockContent::Text(text.to_owned()),
                }],
            }),
        }
    }

    #[test]
    fn streamed_text_waits_for_time_or_bytes() {
        let mut batcher = WriteBatcher::default();
        let ms = Duration::from_millis;
        assert!(!batcher.push(message(1, "a"), ms(0)));
        assert!(!batcher.push(message(2, "ab"), ms(100)));
        assert_eq!(batcher.deadline(), Some(ms(250)));
        assert!(batcher.push(message(3, "abc"), ms(250)), "time is up");
        assert_eq!(
            batcher.take(),
            vec![message(3, "abc")],
            "collapsed to the newest"
        );
        assert!(batcher.is_empty());
        assert_eq!(batcher.deadline(), None);

        let mut text = "abc".to_owned();
        let mut seq = 4;
        loop {
            text.push_str(&"x".repeat(500));
            seq += 1;
            if batcher.push(message(seq, &text), ms(300)) {
                break;
            }
        }
        assert!(
            text.len() - 3 >= MAX_BATCH_BYTES,
            "flushed by streamed bytes, not total size"
        );
        assert!(text.len() - 3 < MAX_BATCH_BYTES + 500);
    }

    #[test]
    fn other_events_flush_everything_in_seq_order() {
        let mut batcher = WriteBatcher::default();
        assert!(!batcher.push(message(1, "a"), Duration::ZERO));
        let ended = Persisted {
            created_seq: Seq(2),
            updated_seq: Seq(2),
            event: Event::TurnEnded {
                turn: TurnId(1),
                stop: Some(StopReason::EndTurn),
            },
        };
        assert!(batcher.push(ended.clone(), Duration::ZERO));
        assert_eq!(batcher.take(), vec![message(1, "a"), ended]);
    }
}
