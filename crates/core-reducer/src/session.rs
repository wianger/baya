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
use core_schema::ids::{BlockId, FenceEpoch, MessageId, PromptId, RequestId, Seq, TurnId};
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
    ended: Option<(TurnId, Option<StopReason>)>,
    /// In-flight blocks per message, ahead of what has been persisted.
    live: BTreeMap<MessageId, BTreeMap<BlockId, BlockContent>>,
    revs: Revs,
}

/// When each timeline item, and the timeline's order, last changed: what
/// [`Session::changes_since`] reads. Not part of the state: two sessions
/// that reduced the same events in another order are equal.
#[derive(Clone, Debug)]
struct Revs {
    /// From 1: revision 0 is a client told nothing yet.
    now: u64,
    items: BTreeMap<EventKey, u64>,
    order: u64,
}

impl Default for Revs {
    fn default() -> Self {
        Self {
            now: 1,
            items: BTreeMap::new(),
            order: 1,
        }
    }
}

impl PartialEq for Revs {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Revs {}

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
            Event::TurnStarted { turn, .. } => {
                self.started = self.started.max(Some(turn));
            }
            event => {
                // A turn's end also stays in the timeline, where it closes
                // the turn and says when, and how long it ran.
                if let Event::TurnEnded { turn, stop, .. } = &event
                    && self.ended.as_ref().is_none_or(|(ended, _)| turn > ended)
                {
                    self.ended = Some((*turn, stop.clone()));
                }
                let key = event.key();
                let shown = in_timeline(&event);
                let approval = match &event {
                    Event::ApprovalRequested(r) => Some(r.request_id),
                    _ => None,
                };
                let incoming = Entry {
                    created_seq,
                    updated_seq,
                    event,
                };
                let (winner, moved) = match self.entities.remove(&key) {
                    Some(current) if current.updated_seq >= incoming.updated_seq => {
                        self.entities.insert(key, current);
                        return self;
                    }
                    Some(current) => {
                        let created_seq = current.created_seq.min(incoming.created_seq);
                        let moved = created_seq != current.created_seq;
                        (
                            Entry {
                                created_seq,
                                ..incoming
                            },
                            moved,
                        )
                    }
                    // New to the timeline, or a live-only message now in
                    // its place.
                    None => (incoming, true),
                };
                if let Event::MessageUpsert(message) = &winner.event {
                    let message = message.clone();
                    self.entities.insert(key.clone(), winner);
                    self.settle_overlay(&message);
                } else {
                    self.entities.insert(key.clone(), winner);
                }
                if shown {
                    self.changed(key, moved);
                }
                // A resolution shows the options its request offered.
                if let Some(request) = approval {
                    let resolution = EventKey::ApprovalResolution(request);
                    if self.entities.contains_key(&resolution) {
                        self.changed(resolution, false);
                    }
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

    /// Notes that the item `key` changed, and the timeline's order too if
    /// `moved`.
    fn changed(&mut self, key: EventKey, moved: bool) {
        self.revs.now += 1;
        self.revs.items.insert(key, self.revs.now);
        if moved {
            self.revs.order = self.revs.now;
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
    /// contradicts, and those it replaced: a replacement takes fresh block
    /// IDs, so a live block below the highest stored one, and not stored,
    /// is gone (one above is still being streamed).
    /// Forgets every live overlay: what the next watch brings, a fresh
    /// snapshot of the message in flight, stands for them.
    #[must_use]
    pub fn without_live(mut self) -> Self {
        for id in std::mem::take(&mut self.live).into_keys() {
            // A message that was only live leaves the timeline.
            let moved = self.persisted_message(&id).is_none();
            self.changed(EventKey::Message(id), moved);
        }
        self
    }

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
        if let Some(highest) = message.blocks.iter().map(|b| b.id).max() {
            overlay.retain(|id, _| *id > highest || message.blocks.iter().any(|b| b.id == *id));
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
        let id = snapshot.message_id;
        let persisted = self.persisted_message(&id).is_some();
        let was_live = if overlay.is_empty() {
            self.live.remove(&id).is_some()
        } else {
            self.live.insert(id.clone(), overlay).is_some()
        };
        // A message only live comes or goes with its overlay.
        let moved = !persisted && was_live != self.live.contains_key(&id);
        self.changed(EventKey::Message(id), moved);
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
        let lines_up = |content: &BlockContent| {
            matches_kind(content, &kind)
                && content
                    .text()
                    .is_some_and(|t| u32::try_from(t.len()) == Ok(byte_offset))
        };
        // The overlay grows where it is: a delta costs its own length.
        if let Some(content) = self
            .live
            .get_mut(&message_id)
            .and_then(|o| o.get_mut(&block_id))
        {
            if !lines_up(content) {
                return (self, LiveOutcome::NeedSnapshot(message_id));
            }
            push_text(content, &text);
            self.changed(EventKey::Message(message_id), false);
            return (self, LiveOutcome::Applied);
        }
        let persisted = self.persisted_message(&message_id);
        let next = match persisted.and_then(|m| m.blocks.iter().find(|b| b.id == block_id)) {
            None if byte_offset == 0 => Some(match kind {
                LiveBlockKind::Thinking => BlockContent::Thinking(text),
                LiveBlockKind::Text => BlockContent::Text(text),
            }),
            None => None,
            Some(block) => lines_up(&block.content).then(|| {
                let mut content = block.content.clone();
                push_text(&mut content, &text);
                content
            }),
        };
        let Some(content) = next else {
            return (self, LiveOutcome::NeedSnapshot(message_id));
        };
        // A message seen first live joins the timeline's end.
        let moved = persisted.is_none() && !self.live.contains_key(&message_id);
        self.live
            .entry(message_id.clone())
            .or_default()
            .insert(block_id, content);
        self.changed(EventKey::Message(message_id), moved);
        (self, LiveOutcome::Applied)
    }

    /// Builds the immutable view model.
    #[must_use]
    pub fn view(&self) -> SessionView {
        let timeline = self
            .order()
            .iter()
            .filter_map(|key| self.item(key))
            .collect();
        let (pending_approvals, queued_prompts, state) = self.standing();
        SessionView {
            timeline,
            turn: self.turn(),
            pending_approvals,
            queued_prompts,
            state,
        }
    }

    /// What changed in the view since revision `since` (0, which no change
    /// set carries: everything):
    /// what a client that was told `since` needs to show the view now.
    #[must_use]
    pub fn changes_since(&self, since: u64) -> ViewChanges {
        let items = self
            .revs
            .items
            .iter()
            .filter(|(_, rev)| **rev > since)
            .filter_map(|(key, _)| self.item(key))
            .collect();
        let (pending_approvals, queued_prompts, state) = self.standing();
        ViewChanges {
            rev: self.revs.now,
            full: since == 0,
            items,
            order: (self.revs.order > since || since == 0).then(|| self.order()),
            turn: self.turn(),
            pending_approvals,
            queued_prompts,
            state,
        }
    }

    /// The timeline's items: entities by `created_seq`, then messages that
    /// exist only live so far, in ID order.
    fn order(&self) -> Vec<EventKey> {
        let mut ordered: Vec<(&EventKey, &Entry)> = self
            .entities
            .iter()
            .filter(|(_, e)| in_timeline(&e.event))
            .collect();
        ordered.sort_by_key(|(_, e)| (e.created_seq, e.updated_seq));
        let mut keys: Vec<EventKey> = ordered.into_iter().map(|(k, _)| k.clone()).collect();
        keys.extend(
            self.live
                .keys()
                .filter(|id| self.persisted_message(id).is_none())
                .map(|id| EventKey::Message(id.clone())),
        );
        keys
    }

    /// The timeline item `key` names, if it is one.
    fn item(&self, key: &EventKey) -> Option<TimelineItem> {
        match self.entities.get(key).map(|e| &e.event) {
            Some(Event::MessageUpsert(m)) => Some(TimelineItem::Message(self.render(
                m.id.clone(),
                m.role.clone(),
                &m.blocks,
            ))),
            Some(event) if in_timeline(event) => Some(TimelineItem::Event(event.clone())),
            Some(_) => None,
            None => match key {
                EventKey::Message(id) if self.live.contains_key(id) => Some(TimelineItem::Message(
                    self.render(id.clone(), Role::Agent, &[]),
                )),
                _ => None,
            },
        }
    }

    /// What stands beside the timeline: approvals waiting, prompts queued,
    /// the session's state.
    fn standing(
        &self,
    ) -> (
        Vec<PendingApproval>,
        Vec<PromptQueued>,
        BTreeMap<StateKey, StateField>,
    ) {
        let fence = self
            .entities
            .get(&EventKey::State(StateKey::FenceEpoch))
            .and_then(|e| match &e.event {
                Event::StateUpdate(StateField::FenceEpoch(epoch)) => Some(*epoch),
                _ => None,
            });
        let mut pending: Vec<(&Entry, PendingApproval)> = Vec::new();
        let mut queued_prompts: Vec<(Seq, PromptQueued)> = Vec::new();
        let mut state = BTreeMap::new();
        for entry in self.entities.values() {
            match &entry.event {
                Event::ApprovalRequested(request) => {
                    let resolved = self.entities.get(&EventKey::ApprovalResolution(request.request_id)).is_some_and(
                        |e| matches!(&e.event, Event::ApprovalResolved(r) if r.fence_epoch == request.fence_epoch),
                    );
                    let superseded = fence.is_some_and(|current| request.fence_epoch < current);
                    if !resolved && !superseded {
                        pending.push((
                            entry,
                            PendingApproval {
                                request_id: request.request_id,
                                fence_epoch: request.fence_epoch,
                                context: request.context.clone(),
                            },
                        ));
                    }
                }
                // A prompt is delivered when its target turn starts (or, seen
                // out of order, ends). Its entry stays as a tombstone:
                // dropping it would let an older version of the same prompt,
                // arriving late, come back.
                Event::PromptQueued(prompt)
                    if self
                        .latest_turn()
                        .is_none_or(|latest| prompt.turn_target > latest) =>
                {
                    queued_prompts.push((entry.created_seq, prompt.clone()));
                }
                Event::StateUpdate(field) => {
                    state.insert(field.key(), field.clone());
                }
                _ => {}
            }
        }
        pending.sort_by_key(|(e, _)| (e.created_seq, e.updated_seq));
        // As they were sent: by the turn they wait for, then by when they came.
        queued_prompts.sort_by_key(|(created, p)| (p.turn_target, *created));
        let queued_prompts = queued_prompts.into_iter().map(|(_, p)| p).collect();
        (
            pending.into_iter().map(|(_, p)| p).collect(),
            queued_prompts,
            state,
        )
    }

    /// The newest turn known to have started or ended.
    /// What the log says of prompt `id`: taken (`true`: queued, or its
    /// turn began), dropped by an abort (`false`), or nothing yet.
    #[must_use]
    pub fn prompt(&self, id: PromptId) -> Option<bool> {
        match &self.entities.get(&EventKey::Prompt(id))?.event {
            Event::PromptQueued(_) => Some(true),
            Event::PromptDropped(_) => Some(false),
            _ => None,
        }
    }

    fn latest_turn(&self) -> Option<TurnId> {
        self.started.max(self.ended.as_ref().map(|(turn, _)| *turn))
    }

    fn turn(&self) -> TurnStatus {
        match (self.started, &self.ended) {
            (Some(started), ended) if ended.as_ref().is_none_or(|(e, _)| started > *e) => {
                TurnStatus::Running(started)
            }
            (_, last) => TurnStatus::Idle { last: last.clone() },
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

/// Whether `event`'s entity is shown in the timeline.
fn in_timeline(event: &Event) -> bool {
    match event {
        Event::MessageUpsert(_)
        | Event::ToolCallUpsert(_)
        | Event::PlanUpsert(_)
        | Event::TerminalUpsert(_)
        | Event::CompactionUpsert(_)
        | Event::Notice(_)
        | Event::SubagentUpdate(_)
        | Event::BlobRef(_)
        | Event::ApprovalRequested(_)
        | Event::ApprovalResolved(_)
        | Event::TurnEnded { .. } => true,
        Event::PromptQueued(_)
        | Event::PromptDropped(_)
        | Event::StateUpdate(_)
        | Event::TurnStarted { .. } => false,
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
        _ => false,
    }
}

fn matches_kind(content: &BlockContent, kind: &LiveBlockKind) -> bool {
    matches!(
        (content, kind),
        (BlockContent::Thinking(_), LiveBlockKind::Thinking)
            | (BlockContent::Text(_), LiveBlockKind::Text)
    )
}

fn push_text(content: &mut BlockContent, more: &str) {
    match content {
        BlockContent::Thinking(t) | BlockContent::Text(t) => t.push_str(more),
        _ => unreachable!("matches_kind admits only text blocks"),
    }
}

/// What changed in a session's view since a revision: the items that did,
/// the order if it did, and the small rest whole. See
/// [`Session::changes_since`] and [`SessionView::apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewChanges {
    /// The revision this brings a client to.
    pub rev: u64,
    /// Everything is here: whatever the client held goes.
    pub full: bool,
    pub items: Vec<TimelineItem>,
    /// The timeline's items in order, when that changed.
    pub order: Option<Vec<EventKey>>,
    pub turn: TurnStatus,
    pub pending_approvals: Vec<PendingApproval>,
    pub queued_prompts: Vec<PromptQueued>,
    pub state: BTreeMap<StateKey, StateField>,
}

impl TimelineItem {
    /// The key that names it in [`ViewChanges::order`].
    #[must_use]
    pub fn key(&self) -> EventKey {
        match self {
            Self::Message(m) => EventKey::Message(m.id.clone()),
            Self::Event(e) => e.key(),
        }
    }
}

impl Default for SessionView {
    /// A session with nothing in it: what a client holds before it is told.
    fn default() -> Self {
        Self {
            timeline: Vec::new(),
            turn: TurnStatus::Idle { last: None },
            pending_approvals: Vec::new(),
            queued_prompts: Vec::new(),
            state: BTreeMap::new(),
        }
    }
}

impl SessionView {
    /// Brings this view up to date with `changes`.
    pub fn apply(&mut self, changes: ViewChanges) {
        if !changes.full && changes.order.is_none() {
            // Only items changed where they stand: replaced in place, from
            // the newest, where what streams is; the rest is not touched.
            let mut fresh: BTreeMap<EventKey, TimelineItem> =
                changes.items.into_iter().map(|i| (i.key(), i)).collect();
            for slot in self.timeline.iter_mut().rev() {
                if fresh.is_empty() {
                    break;
                }
                if let Some(item) = fresh.remove(&slot.key()) {
                    *slot = item;
                }
            }
            self.turn = changes.turn;
            self.pending_approvals = changes.pending_approvals;
            self.queued_prompts = changes.queued_prompts;
            self.state = changes.state;
            return;
        }
        let held = std::mem::take(&mut self.timeline);
        let order = changes
            .order
            .unwrap_or_else(|| held.iter().map(TimelineItem::key).collect());
        let mut items: BTreeMap<EventKey, TimelineItem> = if changes.full {
            BTreeMap::new()
        } else {
            held.into_iter().map(|i| (i.key(), i)).collect()
        };
        for item in changes.items {
            items.insert(item.key(), item);
        }
        self.timeline = order.iter().filter_map(|k| items.remove(k)).collect();
        self.turn = changes.turn;
        self.pending_approvals = changes.pending_approvals;
        self.queued_prompts = changes.queued_prompts;
        self.state = changes.state;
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
    /// The last turn that ended and why, if the agent said.
    Idle {
        last: Option<(TurnId, Option<StopReason>)>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    pub request_id: RequestId,
    pub fence_epoch: FenceEpoch,
    pub context: ApprovalContext,
}
