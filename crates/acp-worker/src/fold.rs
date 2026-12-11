//! The session's materialized entities (design §6, "持久化边界"): patches
//! fold into whole entities here, each write gets the next `updated_seq`,
//! and a patch that changes nothing writes nothing.

use std::collections::BTreeMap;

use core_schema::event::{
    Block, BlockContent, CompactionStatus, CompactionUpsert, Event, EventKey, MessageUpsert,
    Persisted, PlanUpsert, Role, SubagentUpdate, TERMINAL_OUTPUT_TAIL, TerminalUpsert,
    ToolCallUpsert, ToolContent, ToolKind, ToolStatus,
};
use core_schema::ids::{AgentTermId, BlockId, MessageId, Seq};
use core_schema::live::{LiveBlockKind, LiveBody, LiveDelta, LiveSnapshot};

use crate::patch::{CompactionPatch, MessagePart, SubagentPatch, TerminalPatch, ToolCallPatch};

/// What one fold produced: the entity it changed, if any, and what live
/// subscribers see ahead of it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Folded {
    pub changed: Option<Changed>,
    pub live: Option<LiveBody>,
}

/// An entity with a new version, to be written: its current version is in
/// [`Entities`], copied out only when it is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub key: EventKey,
    /// The bytes a streamed chunk added to it, which may wait to be
    /// written; `None` for a change written at once.
    pub streamed: Option<usize>,
}

#[derive(Debug)]
pub struct Entities {
    map: BTreeMap<EventKey, Persisted>,
    next_seq: Seq,
    /// Raw output tails of agent terminals: chunks may split a character.
    terminals: BTreeMap<AgentTermId, Vec<u8>>,
}

impl Entities {
    /// Starts from a stored log; `next_seq` is above everything in it.
    #[must_use]
    pub fn load(events: Vec<Persisted>, next_seq: Seq) -> Self {
        let mut terminals = BTreeMap::new();
        let map = events
            .into_iter()
            .map(|p| {
                if let Event::TerminalUpsert(t) = &p.event {
                    terminals.insert(t.id.clone(), t.output.clone().into_bytes());
                }
                (p.event.key(), p)
            })
            .collect();
        Self {
            map,
            next_seq,
            terminals,
        }
    }

    #[must_use]
    pub fn next_seq(&self) -> Seq {
        self.next_seq
    }

    #[must_use]
    pub fn get(&self, key: &EventKey) -> Option<&Event> {
        self.map.get(key).map(|p| &p.event)
    }

    /// Every entity written after `after`, in write order.
    #[must_use]
    pub fn since(&self, after: Seq) -> Vec<Persisted> {
        let mut out: Vec<Persisted> = self
            .map
            .values()
            .filter(|p| p.updated_seq > after)
            .cloned()
            .collect();
        out.sort_by_key(|p| p.updated_seq);
        out
    }

    /// Every entity, unordered.
    pub fn iter(&self) -> impl Iterator<Item = &Persisted> {
        self.map.values()
    }

    /// The current version of the entity `key` names.
    #[must_use]
    pub fn current(&self, key: &EventKey) -> Option<&Persisted> {
        self.map.get(key)
    }

    /// Writes `event` as its entity's newest version, unless that is what
    /// it already is.
    pub fn upsert(&mut self, event: Event) -> Option<Changed> {
        let key = event.key();
        let created_seq = match self.map.get(&key) {
            Some(current) if current.event == event => return None,
            Some(current) => current.created_seq,
            None => self.next_seq,
        };
        let persisted = Persisted {
            created_seq,
            updated_seq: self.next_seq,
            event,
        };
        self.next_seq = Seq(self.next_seq.0 + 1);
        self.map.insert(key.clone(), persisted);
        Some(Changed {
            key,
            streamed: None,
        })
    }

    // ------------------------------------------------------------ messages

    fn message(&self, id: &MessageId) -> Option<&MessageUpsert> {
        match self.get(&EventKey::Message(id.clone())) {
            Some(Event::MessageUpsert(m)) => Some(m),
            _ => None,
        }
    }

    /// Appends one streamed piece: text joins the last block when that is
    /// text of the same kind, anything else starts a block. The message
    /// grows where it is: a piece costs its own length, not the message's.
    pub fn message_chunk(&mut self, id: MessageId, role: Role, content: BlockContent) -> Folded {
        let key = EventKey::Message(id.clone());
        let seq = self.next_seq;
        let entry = self.map.entry(key.clone()).or_insert_with(|| Persisted {
            created_seq: seq,
            updated_seq: seq,
            event: Event::MessageUpsert(MessageUpsert {
                id: id.clone(),
                role,
                blocks: Vec::new(),
            }),
        });
        let Event::MessageUpsert(message) = &mut entry.event else {
            unreachable!("a message's key names a message");
        };
        let live_kind = live_kind(&content);
        // Only text streams; anything else is shown once it is written,
        // so it is written at once.
        let streamed = content.text().map(str::len);
        let delta = match (message.blocks.last_mut(), &content) {
            (Some(last), BlockContent::Text(more) | BlockContent::Thinking(more))
                if same_text_kind(&last.content, &content) =>
            {
                let (BlockContent::Text(text) | BlockContent::Thinking(text)) = &mut last.content
                else {
                    unreachable!("same_text_kind matched text blocks");
                };
                if more.is_empty() {
                    return Folded::default();
                }
                let offset = text.len();
                text.push_str(more);
                Some((last.id, offset, more.clone()))
            }
            _ => {
                let block_id = next_block_id(&message.blocks);
                let text = content.text().map(str::to_owned);
                message.blocks.push(Block {
                    id: block_id,
                    content,
                });
                text.map(|t| (block_id, 0, t))
            }
        };
        entry.updated_seq = seq;
        self.next_seq = Seq(seq.0 + 1);
        let live = delta
            .zip(live_kind)
            .map(|((block_id, offset, text), kind)| {
                LiveBody::Delta(LiveDelta {
                    message_id: id,
                    block_id,
                    kind,
                    // Blocks are far below 4 GiB; a message that is not would be
                    // refused by every reader anyway.
                    byte_offset: u32::try_from(offset).unwrap_or(u32::MAX),
                    text,
                })
            });
        Folded {
            changed: Some(Changed { key, streamed }),
            live,
        }
    }

    /// Replaces one part of a message: its thinking or the rest. Live
    /// subscribers get a snapshot, so text they streamed that the
    /// replacement dropped does not linger.
    pub fn message_content(
        &mut self,
        id: MessageId,
        role: Role,
        part: MessagePart,
        blocks: Option<Vec<BlockContent>>,
    ) -> Folded {
        // What a whole message says of its sessions is kept, though its
        // chunks streamed in without it.
        let told = self.message(&id).and_then(|m| merged_role(&m.role, &role));
        let Some(blocks) = blocks else {
            if let Some(message) = self.message(&id) {
                return self.retold(message.clone(), told);
            }
            return Folded {
                changed: self.upsert(Event::MessageUpsert(MessageUpsert {
                    id,
                    role,
                    blocks: Vec::new(),
                })),
                live: None,
            };
        };
        let mut message = self.message(&id).cloned().unwrap_or(MessageUpsert {
            id: id.clone(),
            role,
            blocks: Vec::new(),
        });
        if let Some(role) = told.clone() {
            message.role = role;
        }
        let mut next = next_block_id(&message.blocks).0;
        let in_part = |b: &Block| {
            matches!(b.content, BlockContent::Thinking(_)) == (part == MessagePart::Thought)
        };
        // Thinking stays ahead of what it led to.
        let (mut kept, replaced): (Vec<Block>, Vec<Block>) =
            message.blocks.drain(..).partition(|b| !in_part(b));
        let unchanged = replaced.len() == blocks.len()
            && replaced.iter().zip(&blocks).all(|(b, c)| b.content == *c);
        if unchanged && let Some(stored) = self.message(&id) {
            return self.retold(stored.clone(), told);
        }
        let fresh: Vec<Block> = blocks
            .into_iter()
            .map(|content| {
                let block = Block {
                    id: BlockId(next),
                    content,
                };
                next += 1;
                block
            })
            .collect();
        message.blocks = match part {
            MessagePart::Thought => {
                let mut all = fresh;
                all.append(&mut kept);
                all
            }
            MessagePart::Message => {
                kept.extend(fresh);
                kept
            }
        };
        let snapshot = LiveSnapshot {
            message_id: id,
            blocks: message.blocks.clone(),
            as_of_seq: self.next_seq,
        };
        Folded {
            changed: self.upsert(Event::MessageUpsert(message)),
            live: Some(LiveBody::Snapshot(snapshot)),
        }
    }

    /// `message` as it is, under the role `told`, if a role was told.
    fn retold(&mut self, mut message: MessageUpsert, told: Option<Role>) -> Folded {
        let Some(role) = told else {
            return Folded::default();
        };
        message.role = role;
        Folded {
            changed: self.upsert(Event::MessageUpsert(message)),
            live: None,
        }
    }

    // ------------------------------------------------------------ tool calls

    fn tool_call(&self, id: &core_schema::ids::ToolCallId) -> Option<&ToolCallUpsert> {
        match self.get(&EventKey::ToolCall(id.clone())) {
            Some(Event::ToolCallUpsert(t)) => Some(t),
            _ => None,
        }
    }

    pub fn tool_call_patch(&mut self, patch: ToolCallPatch) -> Option<Changed> {
        let mut tool = self
            .tool_call(&patch.id)
            .cloned()
            .unwrap_or(ToolCallUpsert {
                id: patch.id.clone(),
                name: None,
                title: String::new(),
                kind: ToolKind::Other,
                status: ToolStatus::Pending,
                locations: Vec::new(),
                content: Vec::new(),
                raw_input: None,
                raw_output: None,
            });
        let ToolCallPatch {
            id: _,
            name,
            title,
            kind,
            status,
            locations,
            content,
            raw_input,
            raw_output,
        } = patch;
        set(&mut tool.name, name);
        set(&mut tool.title, title);
        set(&mut tool.kind, kind);
        set(&mut tool.status, status);
        set(&mut tool.locations, locations);
        set(&mut tool.content, content);
        set(&mut tool.raw_input, raw_input);
        set(&mut tool.raw_output, raw_output);
        self.upsert(Event::ToolCallUpsert(tool))
    }

    pub fn tool_content_chunk(
        &mut self,
        id: core_schema::ids::ToolCallId,
        content: ToolContent,
    ) -> Option<Changed> {
        let mut all = self
            .tool_call(&id)
            .map_or_else(Vec::new, |t| t.content.clone());
        all.push(content);
        let mut patch = ToolCallPatch::new(id);
        patch.content = Some(all);
        self.tool_call_patch(patch)
    }

    // ------------------------------------------------------------ terminals

    fn terminal(&self, id: &AgentTermId) -> Option<&TerminalUpsert> {
        match self.get(&EventKey::Terminal(id.clone())) {
            Some(Event::TerminalUpsert(t)) => Some(t),
            _ => None,
        }
    }

    pub fn terminal_patch(&mut self, patch: TerminalPatch) -> Option<Changed> {
        let mut terminal = self.terminal(&patch.id).cloned().unwrap_or(TerminalUpsert {
            id: patch.id.clone(),
            term: None,
            command: None,
            cwd: None,
            output: String::new(),
            truncated: false,
            exit: None,
        });
        let TerminalPatch {
            id,
            term,
            command,
            cwd,
            output,
            exit,
        } = patch;
        set(&mut terminal.term, term);
        set(&mut terminal.command, command);
        set(&mut terminal.cwd, cwd);
        set(&mut terminal.exit, exit);
        if let Some(output) = output {
            let tail = self.terminals.entry(id).or_default();
            tail.clear();
            terminal.truncated = push_tail(tail, &output);
            terminal.output = render_tail(tail);
        }
        self.upsert(Event::TerminalUpsert(terminal))
    }

    pub fn terminal_output(&mut self, id: AgentTermId, data: &[u8]) -> Option<Changed> {
        let mut terminal = self.terminal(&id).cloned().unwrap_or(TerminalUpsert {
            id: id.clone(),
            term: None,
            command: None,
            cwd: None,
            output: String::new(),
            truncated: false,
            exit: None,
        });
        let tail = self.terminals.entry(id).or_default();
        if push_tail(tail, data) {
            terminal.truncated = true;
        }
        terminal.output = render_tail(tail);
        self.upsert(Event::TerminalUpsert(terminal))
    }

    // ------------------------------------------------------------ the rest

    pub fn plan(&mut self, plan: PlanUpsert) -> Option<Changed> {
        self.upsert(Event::PlanUpsert(plan))
    }

    fn compaction(&self, id: &core_schema::ids::CompactionId) -> Option<&CompactionUpsert> {
        match self.get(&EventKey::Compaction(id.clone())) {
            Some(Event::CompactionUpsert(c)) => Some(c),
            _ => None,
        }
    }

    pub fn compaction_patch(&mut self, patch: CompactionPatch) -> Option<Changed> {
        let mut compaction = self
            .compaction(&patch.id)
            .cloned()
            .unwrap_or(CompactionUpsert {
                id: patch.id.clone(),
                status: CompactionStatus::InProgress,
                summary: Vec::new(),
                error: None,
            });
        set(&mut compaction.status, patch.status);
        set(&mut compaction.error, patch.error);
        if let Some(summary) = patch.summary {
            compaction.summary = number(summary);
        }
        self.upsert(Event::CompactionUpsert(compaction))
    }

    /// Appends to a compaction's summary as [`Self::message_chunk`] does to
    /// a message.
    pub fn compaction_chunk(
        &mut self,
        id: core_schema::ids::CompactionId,
        content: BlockContent,
    ) -> Option<Changed> {
        let mut compaction = self.compaction(&id).cloned().unwrap_or(CompactionUpsert {
            id,
            status: CompactionStatus::InProgress,
            summary: Vec::new(),
            error: None,
        });
        match (compaction.summary.last_mut(), &content) {
            (Some(last), BlockContent::Text(more) | BlockContent::Thinking(more))
                if same_text_kind(&last.content, &content) =>
            {
                if let BlockContent::Text(text) | BlockContent::Thinking(text) = &mut last.content {
                    text.push_str(more);
                }
            }
            _ => {
                let id = next_block_id(&compaction.summary);
                compaction.summary.push(Block { id, content });
            }
        }
        self.upsert(Event::CompactionUpsert(compaction))
    }

    pub fn subagent_patch(&mut self, patch: SubagentPatch) -> Option<Changed> {
        let key = EventKey::Subagent(patch.id.clone());
        let mut subagent = match self.get(&key) {
            Some(Event::SubagentUpdate(s)) => s.clone(),
            _ => SubagentUpdate {
                id: patch.id.clone(),
                title: None,
                description: None,
                activity: None,
                cwd: None,
            },
        };
        set(&mut subagent.title, patch.title);
        set(&mut subagent.description, patch.description);
        set(&mut subagent.activity, patch.activity);
        set(&mut subagent.cwd, patch.cwd);
        self.upsert(Event::SubagentUpdate(subagent))
    }
}

fn set<T>(field: &mut T, patch: Option<T>) {
    if let Some(value) = patch {
        *field = value;
    }
}

fn next_block_id(blocks: &[Block]) -> BlockId {
    BlockId(blocks.iter().map(|b| b.id.0 + 1).max().unwrap_or(0))
}

fn number(contents: Vec<BlockContent>) -> Vec<Block> {
    (0..)
        .zip(contents)
        .map(|(id, content)| Block {
            id: BlockId(id),
            content,
        })
        .collect()
}

fn same_text_kind(a: &BlockContent, b: &BlockContent) -> bool {
    matches!(
        (a, b),
        (BlockContent::Text(_), BlockContent::Text(_))
            | (BlockContent::Thinking(_), BlockContent::Thinking(_))
    )
}

fn live_kind(content: &BlockContent) -> Option<LiveBlockKind> {
    match content {
        BlockContent::Text(_) => Some(LiveBlockKind::Text),
        BlockContent::Thinking(_) => Some(LiveBlockKind::Thinking),
        _ => None,
    }
}

/// Appends `data` and keeps the last [`TERMINAL_OUTPUT_TAIL`] bytes; says
/// whether anything was cut.
fn push_tail(tail: &mut Vec<u8>, data: &[u8]) -> bool {
    tail.extend_from_slice(data);
    let excess = tail.len().saturating_sub(TERMINAL_OUTPUT_TAIL);
    tail.drain(..excess);
    excess > 0
}

/// The tail as text: a character cut at the front is dropped, one not yet
/// complete at the end waits for the next chunk.
fn render_tail(tail: &[u8]) -> String {
    let start = tail
        .iter()
        .position(|b| b.cast_signed() >= -0x40)
        .unwrap_or(tail.len());
    let body = &tail[start..];
    let end = match std::str::from_utf8(body) {
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        _ => body.len(),
    };
    String::from_utf8_lossy(&body[..end]).into_owned()
}

/// `old` with what `new` adds to it, when `new` adds anything: who sent a
/// session's message and to whom, once said, are not taken back.
fn merged_role(old: &Role, new: &Role) -> Option<Role> {
    let (
        Role::Session { from, to },
        Role::Session {
            from: new_from,
            to: new_to,
        },
    ) = (old, new)
    else {
        return None;
    };
    let merged = Role::Session {
        from: new_from.clone().or_else(|| from.clone()),
        to: new_to.clone().or_else(|| to.clone()),
    };
    (merged != *old).then_some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_schema::ids::ToolCallId;

    fn text(s: &str) -> BlockContent {
        BlockContent::Text(s.to_owned())
    }

    fn mid(s: &str) -> MessageId {
        MessageId(s.to_owned())
    }

    /// The version `changed` wrote.
    fn written<'a>(entities: &'a Entities, changed: Option<&Changed>) -> &'a Persisted {
        entities.current(&changed.unwrap().key).unwrap()
    }

    fn blocks(entities: &Entities, id: &str) -> Vec<BlockContent> {
        entities
            .message(&mid(id))
            .unwrap()
            .blocks
            .iter()
            .map(|b| b.content.clone())
            .collect()
    }

    #[test]
    fn a_session_message_keeps_who_sent_it_though_its_chunks_did_not_say() {
        let anyone = Role::Session {
            from: None,
            to: None,
        };
        let from = |s: &str| Role::Session {
            from: Some(s.to_owned()),
            to: None,
        };
        let role = |e: &Entities| e.message(&mid("m")).unwrap().role.clone();
        for whole in [None, Some(vec![text("hi")])] {
            let mut e = Entities::load(Vec::new(), Seq(1));
            e.message_chunk(mid("m"), anyone.clone(), text("hi"));
            let told = e.message_content(mid("m"), from("s2"), MessagePart::Message, whole.clone());
            assert!(told.changed.is_some(), "{whole:?}");
            assert_eq!(role(&e), from("s2"));
            // Said again without it: kept.
            let again = e.message_content(mid("m"), anyone.clone(), MessagePart::Message, whole);
            assert!(again.changed.is_none());
            assert_eq!(role(&e), from("s2"));
        }
    }

    #[test]
    fn chunks_stream_into_blocks_with_live_deltas() {
        let mut e = Entities::load(Vec::new(), Seq(1));
        let thought = e.message_chunk(mid("m"), Role::Agent, BlockContent::Thinking("hm".into()));
        assert_eq!(
            thought.changed,
            Some(Changed {
                key: EventKey::Message(mid("m")),
                streamed: Some(2)
            })
        );
        assert_eq!(written(&e, thought.changed.as_ref()).created_seq, Seq(1));
        let first = e.message_chunk(mid("m"), Role::Agent, text("hel"));
        let second = e.message_chunk(mid("m"), Role::Agent, text("lo"));
        assert_eq!(
            second.live,
            Some(LiveBody::Delta(LiveDelta {
                message_id: mid("m"),
                block_id: BlockId(1),
                kind: LiveBlockKind::Text,
                byte_offset: 3,
                text: "lo".into(),
            }))
        );
        let p = written(&e, second.changed.as_ref());
        assert_eq!((p.created_seq, p.updated_seq), (Seq(1), Seq(3)));
        assert!(first.live.is_some());
        assert_eq!(
            blocks(&e, "m"),
            vec![BlockContent::Thinking("hm".into()), text("hello")]
        );
        // An empty chunk changes nothing and writes nothing.
        assert_eq!(
            e.message_chunk(mid("m"), Role::Agent, text("")),
            Folded::default()
        );
        assert_eq!(e.next_seq(), Seq(4));
    }

    #[test]
    fn replacing_one_part_keeps_the_other() {
        let mut e = Entities::load(Vec::new(), Seq(1));
        e.message_chunk(mid("m"), Role::Agent, BlockContent::Thinking("a".into()));
        e.message_chunk(mid("m"), Role::Agent, text("draft"));
        let replaced = e.message_content(
            mid("m"),
            Role::Agent,
            MessagePart::Message,
            Some(vec![text("final")]),
        );
        assert!(matches!(replaced.live, Some(LiveBody::Snapshot(_))));
        assert_eq!(
            blocks(&e, "m"),
            vec![BlockContent::Thinking("a".into()), text("final")]
        );
        e.message_content(
            mid("m"),
            Role::Agent,
            MessagePart::Thought,
            Some(vec![BlockContent::Thinking("b".into())]),
        );
        assert_eq!(
            blocks(&e, "m"),
            vec![BlockContent::Thinking("b".into()), text("final")]
        );
        // The same content again is not a write.
        let again = e.message_content(
            mid("m"),
            Role::Agent,
            MessagePart::Message,
            Some(vec![text("final")]),
        );
        assert_eq!(again, Folded::default());
    }

    #[test]
    fn tool_patches_change_only_what_they_name() {
        let mut e = Entities::load(Vec::new(), Seq(1));
        let mut p = ToolCallPatch::new(ToolCallId("t".into()));
        p.title = Some("Read a.rs".into());
        p.kind = Some(ToolKind::Read);
        e.tool_call_patch(p);
        let mut p = ToolCallPatch::new(ToolCallId("t".into()));
        p.status = Some(ToolStatus::Completed);
        let done = e.tool_call_patch(p);
        let done = written(&e, done.as_ref()).clone();
        let Event::ToolCallUpsert(t) = done.event else {
            panic!()
        };
        assert_eq!(
            (t.title.as_str(), t.kind, t.status),
            ("Read a.rs", ToolKind::Read, ToolStatus::Completed)
        );
        assert_eq!(done.created_seq, Seq(1));
        e.tool_content_chunk(ToolCallId("t".into()), ToolContent::Content(text("x")));
        e.tool_content_chunk(ToolCallId("t".into()), ToolContent::Content(text("y")));
        let Some(Event::ToolCallUpsert(t)) = e.get(&EventKey::ToolCall(ToolCallId("t".into())))
        else {
            panic!()
        };
        assert_eq!(t.content.len(), 2);
        // Clearing an optional field is a change; repeating it is not.
        let mut p = ToolCallPatch::new(ToolCallId("t".into()));
        p.raw_input = Some(None);
        assert!(e.tool_call_patch(p.clone()).is_none());
        p.raw_input = Some(Some("{}".into()));
        assert!(e.tool_call_patch(p.clone()).is_some());
        assert!(e.tool_call_patch(p).is_none());
    }

    #[test]
    fn terminal_output_keeps_a_character_safe_tail() {
        let mut e = Entities::load(Vec::new(), Seq(1));
        let id = AgentTermId("term".into());
        let euro = "€".as_bytes();
        e.terminal_output(id.clone(), &euro[..2]);
        let Some(Event::TerminalUpsert(t)) = e.get(&EventKey::Terminal(id.clone())) else {
            panic!()
        };
        assert_eq!(t.output, "", "an incomplete character waits");
        e.terminal_output(id.clone(), &euro[2..]);
        let big = vec![b'x'; TERMINAL_OUTPUT_TAIL];
        e.terminal_output(id.clone(), &big);
        let Some(Event::TerminalUpsert(t)) = e.get(&EventKey::Terminal(id.clone())) else {
            panic!()
        };
        assert!(t.truncated);
        assert_eq!(t.output.len(), TERMINAL_OUTPUT_TAIL);
        // Cutting through the middle of a character drops what is left of it.
        let mut tail = Vec::new();
        push_tail(&mut tail, "€abc".as_bytes());
        assert_eq!(render_tail(&tail[1..]), "abc");
    }

    #[test]
    fn load_continues_where_the_log_stopped() {
        let mut e = Entities::load(Vec::new(), Seq(1));
        e.message_chunk(mid("m"), Role::User, text("hi"));
        let log = e.since(Seq(0));
        let mut reloaded = Entities::load(log, e.next_seq());
        let more = reloaded.message_chunk(mid("m"), Role::User, text("!"));
        let p = written(&reloaded, more.changed.as_ref());
        assert_eq!((p.created_seq, p.updated_seq), (Seq(1), Seq(2)));
        assert_eq!(blocks(&reloaded, "m"), vec![text("hi!")]);
    }
}
