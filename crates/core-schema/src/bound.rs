//! A bound on the size of any one stored event (J-10): so a page of a
//! log, which always holds at least one event, stays far below a frame's
//! limit. Past [`MAX_EVENT`], an event's largest texts are cut, each with
//! a note of how much was left out; nothing else of it changes.

use crate::codec;
use crate::event::{Block, BlockContent, Event, ResourceBody, ToolContent};

/// The most an event takes, encoded.
pub const MAX_EVENT: usize = 512 << 10;

/// What ends a text that was cut.
fn note(cut: usize) -> String {
    format!("\n[… {cut} bytes more, not kept]")
}

impl Event {
    /// The event within `limit` bytes encoded: its largest texts cut
    /// first, each ended by a note of what was left out. Whether anything
    /// was cut.
    pub fn bound(&mut self, limit: usize) -> bool {
        // Cheap first: the texts alone, which dominate any large event.
        let texts: usize = self.texts().iter().map(|t| t.len()).sum();
        if texts < limit / 2 {
            return false;
        }
        let mut cut = false;
        for _ in 0..64 {
            let size = codec::encode(&*self).len();
            if size <= limit {
                return cut;
            }
            let over = size - limit;
            let mut texts = self.texts();
            let Some(largest) = texts.iter_mut().max_by_key(|t| t.len()) else {
                return cut;
            };
            let note_room = 64;
            let mut keep = largest.len().saturating_sub(over + note_room);
            while !largest.is_char_boundary(keep) {
                keep -= 1;
            }
            let left = largest.len() - keep;
            largest.truncate(keep);
            largest.push_str(&note(left));
            cut = true;
        }
        cut
    }

    /// Its texts that can be long, to be cut.
    fn texts(&mut self) -> Vec<&mut String> {
        fn blocks<'a>(blocks: &'a mut [Block], out: &mut Vec<&'a mut String>) {
            for block in blocks {
                content(&mut block.content, out);
            }
        }
        fn content<'a>(content: &'a mut BlockContent, out: &mut Vec<&'a mut String>) {
            match content {
                BlockContent::Text(t) | BlockContent::Thinking(t) => out.push(t),
                BlockContent::Resource(r) => {
                    if let ResourceBody::Text(t) = &mut r.body {
                        out.push(t);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        match self {
            Self::MessageUpsert(m) => blocks(&mut m.blocks, &mut out),
            Self::PromptQueued(p) => blocks(&mut p.content, &mut out),
            Self::CompactionUpsert(c) => blocks(&mut c.summary, &mut out),
            Self::ToolCallUpsert(t) => {
                out.extend(t.raw_input.as_mut());
                out.extend(t.raw_output.as_mut());
                for c in &mut t.content {
                    match c {
                        ToolContent::Content(c) => content(c, &mut out),
                        ToolContent::Diff(d) => out.extend(d.patch.as_mut().map(|p| &mut p.text)),
                        ToolContent::Terminal(_) | ToolContent::Session(_) => {}
                    }
                }
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{MessageUpsert, Role, ToolCallUpsert, ToolKind, ToolStatus};
    use crate::ids::{BlockId, MessageId, ToolCallId};

    #[test]
    fn a_large_event_is_cut_to_its_bound_and_says_so() {
        let mut tool = Event::ToolCallUpsert(ToolCallUpsert {
            id: ToolCallId("t".to_owned()),
            name: None,
            title: "Read".to_owned(),
            kind: ToolKind::Read,
            status: ToolStatus::Completed,
            locations: Vec::new(),
            content: vec![ToolContent::Content(BlockContent::Text(
                "中".repeat(400_000),
            ))],
            raw_input: Some("{}".to_owned()),
            raw_output: Some("x".repeat(3 << 20)),
        });
        assert!(tool.bound(MAX_EVENT));
        assert!(codec::encode(&tool).len() <= MAX_EVENT);
        let Event::ToolCallUpsert(t) = &tool else {
            unreachable!()
        };
        assert_eq!(t.raw_input.as_deref(), Some("{}"));
        assert!(t.raw_output.as_ref().unwrap().ends_with("not kept]"));

        let small = Event::MessageUpsert(MessageUpsert {
            id: MessageId("m".to_owned()),
            role: Role::Agent,
            blocks: vec![Block {
                id: BlockId(0),
                content: BlockContent::Text("hello".to_owned()),
            }],
        });
        let mut same = small.clone();
        assert!(!same.bound(MAX_EVENT));
        assert_eq!(same, small);
    }
}
