//! Session reducer (design §2).
//!
//! Persisted events are folded as a join-semilattice: for every entity the
//! version with the highest `updated_seq` wins, turns only move forward, and
//! a resolution absorbs its request. Applying any multiset of events in any
//! order, with duplicates or replayed prefixes, gives the same state.
//!
//! Live text is an overlay on top of persisted messages. A delta applies only
//! at the exact end of its block; anything else is dropped and reported so
//! the caller can ask for a `LiveSnapshot`. Persisted content that catches up
//! with (or contradicts) the overlay replaces it, so text never shows twice.

use std::collections::BTreeMap;

use core_schema::event::{
    ApprovalContext, Block, BlockContent, Event, EventKey, MessageUpsert, Persisted, PromptQueued,
    Role, StateField, StateKey, StopReason,
};
use core_schema::ids::{BlockId, FenceEpoch, MessageId, RequestId, Seq, TurnId};
use core_schema::live::{LiveBlockKind, LiveBody, LiveDelta, LiveSnapshot};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    created_seq: Seq,
    updated_seq: Seq,
    event: Event,
}

/// Reduced state of one session. Build with [`Session::default`] and feed with
/// [`Session::reduce`] and [`Session::apply_live`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    entities: BTreeMap<EventKey, Entry>,
    started: Option<TurnId>,
    ended: Option<(TurnId, StopReason)>,
    /// In-flight blocks per message, ahead of what has been persisted.
    live: BTreeMap<MessageId, BTreeMap<BlockId, BlockContent>>,
}

/// What [`Session::apply_live`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveOutcome {
    Applied,
    /// The delta did not line up with the local text and was dropped; ask the
    /// host for a `LiveSnapshot` of this message.
    NeedSnapshot(MessageId),
}

impl Session {
    /// Folds one persisted event.
    #[must_use]
    pub fn reduce(mut self, persisted: Persisted) -> Self {
        let Persisted {
            created_seq,
            updated_seq,
            event,
        } = persisted;
        match event {
            Event::TurnStarted { turn } => {
                self.started = self.started.max(Some(turn));
            }
            Event::TurnEnded { turn, stop } => {
                if self.ended.is_none_or(|(ended, _)| turn > ended) {
                    self.ended = Some((turn, stop));
                }
            }
            event => {
                let key = event.key();
                let message = match &event {
                    Event::MessageUpsert(m) => Some(m.clone()),
                    _ => None,
                };
                let incoming = Entry {
                    created_seq,
                    updated_seq,
                    event,
                };
                let winner = match self.entities.remove(&key) {
                    Some(current) if current.updated_seq >= incoming.updated_seq => current,
                    Some(current) => Entry {
                        created_seq: current.created_seq.min(incoming.created_seq),
                        ..incoming
                    },
                    None => incoming,
                };
                let won = winner.updated_seq == updated_seq;
                self.entities.insert(key, winner);
                if let (true, Some(message)) = (won, message) {
                    self.settle_overlay(&message);
                }
            }
        }
        self
    }

    /// Applies one Ch1-Live frame.
    #[must_use]
    pub fn apply_live(self, body: LiveBody) -> (Self, LiveOutcome) {
        match body {
            LiveBody::Event(persisted) => (self.reduce(persisted), LiveOutcome::Applied),
            LiveBody::Snapshot(snapshot) => (self.apply_snapshot(snapshot), LiveOutcome::Applied),
            LiveBody::Delta(delta) => self.apply_delta(delta),
        }
    }

    fn persisted_message(&self, id: &MessageId) -> Option<&MessageUpsert> {
        match self
            .entities
            .get(&EventKey::Message(id.clone()))
            .map(|e| &e.event)
        {
            Some(Event::MessageUpsert(m)) => Some(m),
            _ => None,
        }
    }

    /// Drops overlay blocks that persisted content has caught up with or
    /// contradicts.
    fn settle_overlay(&mut self, message: &MessageUpsert) {
        let Some(overlay) = self.live.get_mut(&message.id) else {
            return;
        };
        for block in &message.blocks {
            if let Some(live) = overlay.get(&block.id)
                && !is_strictly_ahead(live, &block.content)
            {
                overlay.remove(&block.id);
            }
        }
        if overlay.is_empty() {
            self.live.remove(&message.id);
        }
    }

    fn apply_snapshot(mut self, snapshot: LiveSnapshot) -> Self {
        let mut overlay: BTreeMap<_, _> = snapshot
            .blocks
            .into_iter()
            .map(|b| (b.id, b.content))
            .collect();
        if let Some(message) = self.persisted_message(&snapshot.message_id) {
            for block in &message.blocks {
                if overlay
                    .get(&block.id)
                    .is_some_and(|live| !is_strictly_ahead(live, &block.content))
                {
                    overlay.remove(&block.id);
                }
            }
        }
        if overlay.is_empty() {
            self.live.remove(&snapshot.message_id);
        } else {
            self.live.insert(snapshot.message_id, overlay);
        }
        self
    }

    fn apply_delta(mut self, delta: LiveDelta) -> (Self, LiveOutcome) {
        let LiveDelta {
            message_id,
            block_id,
            kind,
            byte_offset,
            text,
        } = delta;
        let current = self
            .live
            .get(&message_id)
            .and_then(|o| o.get(&block_id))
            .or_else(|| {
                self.persisted_message(&message_id)
                    .and_then(|m| m.blocks.iter().find(|b| b.id == block_id))
                    .map(|b| &b.content)
            })
            .cloned();
        let next = match current {
            None if byte_offset == 0 => Some(match kind {
                LiveBlockKind::Thinking => BlockContent::Thinking(text),
                LiveBlockKind::Text => BlockContent::Text(text),
                LiveBlockKind::Code { language } => BlockContent::Code { language, text },
            }),
            None => None,
            Some(mut content) => {
                let lines_up = matches_kind(&content, &kind)
                    && content
                        .text()
                        .is_some_and(|t| u32::try_from(t.len()) == Ok(byte_offset));
                lines_up.then(|| {
                    push_text(&mut content, &text);
                    content
                })
            }
        };
        match next {
            Some(content) => {
                self.live
                    .entry(message_id)
                    .or_default()
                    .insert(block_id, content);
                (self, LiveOutcome::Applied)
            }
            None => (self, LiveOutcome::NeedSnapshot(message_id)),
        }
    }

    /// Builds the immutable view model.
    #[must_use]
    pub fn view(&self) -> SessionView {
        let fence = self
            .entities
            .get(&EventKey::State(StateKey::FenceEpoch))
            .and_then(|e| match &e.event {
                Event::StateUpdate(StateField::FenceEpoch(epoch)) => Some(*epoch),
                _ => None,
            });

        let mut ordered: Vec<&Entry> = self.entities.values().collect();
        ordered.sort_by_key(|e| (e.created_seq, e.updated_seq));
        let mut timeline = Vec::new();
        let mut pending_approvals = Vec::new();
        let mut queued_prompts = Vec::new();
        let mut state = BTreeMap::new();
        for entry in ordered {
            match &entry.event {
                Event::MessageUpsert(m) => timeline.push(TimelineItem::Message(self.render(
                    m.id.clone(),
                    m.role,
                    &m.blocks,
                ))),
                Event::ToolCallUpsert(_)
                | Event::PlanUpsert(_)
                | Event::SubagentUpdate(_)
                | Event::BlobRef(_)
                | Event::ApprovalResolved(_) => {
                    timeline.push(TimelineItem::Event(entry.event.clone()));
                }
                Event::ApprovalRequested(request) => {
                    let resolved = self.entities.get(&EventKey::ApprovalResolution(request.request_id)).is_some_and(
                        |e| matches!(&e.event, Event::ApprovalResolved(r) if r.fence_epoch == request.fence_epoch),
                    );
                    let superseded = fence.is_some_and(|current| request.fence_epoch < current);
                    if !resolved && !superseded {
                        pending_approvals.push(PendingApproval {
                            request_id: request.request_id,
                            fence_epoch: request.fence_epoch,
                            context: request.context.clone(),
                        });
                    }
                    timeline.push(TimelineItem::Event(entry.event.clone()));
                }
                // A prompt whose target turn has ended is consumed. Its entry
                // stays as a tombstone: dropping it would let an older version
                // of the same prompt, arriving late, come back.
                Event::PromptQueued(prompt)
                    if self
                        .ended
                        .is_none_or(|(ended, _)| prompt.turn_target > ended) =>
                {
                    queued_prompts.push(prompt.clone());
                }
                Event::PromptQueued(_) => {}
                Event::StateUpdate(field) => {
                    state.insert(field.key(), field.clone());
                }
                Event::TurnStarted { .. } | Event::TurnEnded { .. } => {
                    unreachable!("turns are not entities")
                }
            }
        }
        // Messages that exist only live so far go last, in ID order.
        for (id, overlay) in &self.live {
            if self.persisted_message(id).is_none() {
                timeline.push(TimelineItem::Message(self.render(
                    id.clone(),
                    Role::Agent,
                    &[],
                )));
                debug_assert!(!overlay.is_empty());
            }
        }
        queued_prompts.sort_by_key(|p| (p.turn_target, p.id));

        SessionView {
            timeline,
            turn: self.turn(),
            pending_approvals,
            queued_prompts,
            state,
        }
    }

    fn turn(&self) -> TurnStatus {
        match (self.started, self.ended) {
            (Some(started), ended) if ended.is_none_or(|(e, _)| started > e) => {
                TurnStatus::Running(started)
            }
            (_, last) => TurnStatus::Idle { last },
        }
    }

    fn render(&self, id: MessageId, role: Role, persisted: &[Block]) -> RenderedMessage {
        let mut blocks: BTreeMap<BlockId, BlockContent> = persisted
            .iter()
            .map(|b| (b.id, b.content.clone()))
            .collect();
        if let Some(overlay) = self.live.get(&id) {
            blocks.extend(overlay.iter().map(|(id, content)| (*id, content.clone())));
        }
        RenderedMessage {
            id,
            role,
            blocks: blocks
                .into_iter()
                .map(|(id, content)| Block { id, content })
                .collect(),
        }
    }
}

/// Live `overlay` stays only while it extends `persisted` with more text of
/// the same kind.
fn is_strictly_ahead(overlay: &BlockContent, persisted: &BlockContent) -> bool {
    match (overlay, persisted) {
        (BlockContent::Thinking(o), BlockContent::Thinking(p))
        | (BlockContent::Text(o), BlockContent::Text(p)) => {
            o.len() > p.len() && o.starts_with(p.as_str())
        }
        (
            BlockContent::Code {
                language: lo,
                text: o,
            },
            BlockContent::Code {
                language: lp,
                text: p,
            },
        ) => lo == lp && o.len() > p.len() && o.starts_with(p.as_str()),
        _ => false,
    }
}

fn matches_kind(content: &BlockContent, kind: &LiveBlockKind) -> bool {
    match (content, kind) {
        (BlockContent::Thinking(_), LiveBlockKind::Thinking)
        | (BlockContent::Text(_), LiveBlockKind::Text) => true,
        (BlockContent::Code { language, .. }, LiveBlockKind::Code { language: l }) => language == l,
        _ => false,
    }
}

fn push_text(content: &mut BlockContent, more: &str) {
    match content {
        BlockContent::Thinking(t) | BlockContent::Text(t) | BlockContent::Code { text: t, .. } => {
            t.push_str(more);
        }
        BlockContent::Image(_) => unreachable!("matches_kind excludes images"),
    }
}

/// Immutable view of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionView {
    /// Ordered by `created_seq`; live-only messages last.
    pub timeline: Vec<TimelineItem>,
    pub turn: TurnStatus,
    pub pending_approvals: Vec<PendingApproval>,
    /// Ordered by target turn.
    pub queued_prompts: Vec<PromptQueued>,
    pub state: BTreeMap<StateKey, StateField>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineItem {
    Message(RenderedMessage),
    /// Tool calls, plans, subagents, blobs and approvals as persisted.
    Event(Event),
}

/// A message with live text merged in, blocks in ID order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedMessage {
    pub id: MessageId,
    pub role: Role,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Running(TurnId),
    Idle { last: Option<(TurnId, StopReason)> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    pub request_id: RequestId,
    pub fence_epoch: FenceEpoch,
    pub context: ApprovalContext,
}
