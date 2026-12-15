//! Timeline items as plain text: what structured copy puts on the
//! clipboard. Each item copies as what it is: a message as its Markdown,
//! a tool call as its command, output and patch, a plan as a checklist.

use core_reducer::TimelineItem;
use core_schema::event::{
    BlockContent, Event, PlanBody, PlanStatus, ResourceBody, StopReason, ToolContent, ToolStatus,
};

/// What copying `item` gives.
#[must_use]
pub fn copy(item: &TimelineItem) -> String {
    match item {
        TimelineItem::Message(message) => {
            let texts: Vec<&str> = message
                .blocks
                .iter()
                .filter_map(|b| match &b.content {
                    BlockContent::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            if texts.is_empty() {
                // Only thoughts, or only attachments.
                message
                    .blocks
                    .iter()
                    .map(|b| block(&b.content))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            } else {
                texts.join("\n\n")
            }
        }
        TimelineItem::Event(event) => self::event(event),
    }
}

/// One block, as text.
#[must_use]
pub fn block(content: &BlockContent) -> String {
    match content {
        BlockContent::Thinking(t) | BlockContent::Text(t) | BlockContent::Skill(t) => t.clone(),
        BlockContent::Image(image) => image
            .uri
            .clone()
            .unwrap_or_else(|| format!("[image {}]", image.mime)),
        BlockContent::Audio(audio) => format!("[audio {}]", audio.mime),
        BlockContent::ResourceLink(link) => link.uri.clone(),
        BlockContent::Resource(resource) => match &resource.body {
            ResourceBody::Text(text) => text.clone(),
            ResourceBody::Blob { .. } => resource.uri.clone(),
        },
    }
}

fn event(event: &Event) -> String {
    match event {
        Event::ToolCallUpsert(call) => {
            let mut parts = vec![call.title.clone()];
            if let Some(input) = &call.raw_input {
                parts.push(input.clone());
            }
            for content in &call.content {
                match content {
                    ToolContent::Content(c) => parts.push(block(c)),
                    ToolContent::Diff(diff) => match &diff.patch {
                        Some(patch) => parts.push(patch.text.clone()),
                        None => parts.extend(diff.changes.iter().map(|c| c.path.clone())),
                    },
                    ToolContent::Terminal(term) => parts.push(format!("[terminal {}]", term.0)),
                    ToolContent::Session(session) => {
                        parts.push(format!("[subagent {}]", session.0));
                    }
                }
            }
            if let Some(output) = &call.raw_output {
                parts.push(output.clone());
            }
            parts.join("\n\n")
        }
        Event::TerminalUpsert(term) => match &term.command {
            Some(command) => format!("$ {command}\n{}", term.output),
            None => term.output.clone(),
        },
        Event::PlanUpsert(plan) => match &plan.body {
            PlanBody::Items(entries) => entries
                .iter()
                .map(|e| {
                    let mark = match e.status {
                        PlanStatus::Completed => "x",
                        PlanStatus::InProgress => "~",
                        PlanStatus::Cancelled => "-",
                        PlanStatus::Pending | PlanStatus::Other(_) => " ",
                    };
                    format!("- [{mark}] {}", e.content)
                })
                .collect::<Vec<_>>()
                .join("\n"),
            PlanBody::Markdown { text, .. } => text.clone(),
            PlanBody::Removed => String::new(),
        },
        Event::CompactionUpsert(compaction) => compaction
            .summary
            .iter()
            .map(|b| block(&b.content))
            .collect::<Vec<_>>()
            .join("\n\n"),
        Event::Notice(notice) => match &notice.description {
            Some(description) => format!("{}\n{description}", notice.title),
            None => notice.title.clone(),
        },
        Event::ApprovalRequested(request) => {
            let mut text = request.context.title.clone();
            if let Some(command) = &request.context.command {
                text.push('\n');
                text.push_str(&command.command);
            }
            text
        }
        Event::SubagentUpdate(sub) => sub.title.clone().unwrap_or_default(),
        Event::BlobRef(blob) => format!("[{} {}]", blob.mime, blob.size),
        Event::ApprovalResolved(_)
        | Event::MessageUpsert(_)
        | Event::StateUpdate(_)
        | Event::TurnStarted { .. }
        | Event::TurnEnded { .. }
        | Event::PromptQueued(_)
        | Event::PromptDropped(_) => String::new(),
    }
}

/// A tool call's status, in a word.
#[must_use]
pub fn status(status: &ToolStatus) -> &str {
    match status {
        ToolStatus::Pending => "pending",
        ToolStatus::InProgress => "running",
        ToolStatus::Paused => "paused",
        ToolStatus::Completed => "done",
        ToolStatus::Failed => "failed",
        ToolStatus::Cancelled => "cancelled",
        ToolStatus::Other(other) => other,
    }
}

/// Where `wanted` first matches in `text`, case folded: its byte range.
#[must_use]
pub fn find_folded(text: &str, wanted: &str, from: usize) -> Option<(usize, usize)> {
    let wanted: Vec<char> = wanted.chars().flat_map(char::to_lowercase).collect();
    if wanted.is_empty() {
        return None;
    }
    text[from..].char_indices().find_map(|(i, _)| {
        let start = from + i;
        let mut folded = text[start..]
            .char_indices()
            .flat_map(|(j, c)| c.to_lowercase().map(move |l| (j, c, l)));
        let mut end = start;
        for want in &wanted {
            let (j, c, l) = folded.next()?;
            if l != *want {
                return None;
            }
            end = start + j + c.len_utf8();
        }
        Some((start, end))
    })
}

/// What of a message is searched: its text, as the index has it.
#[must_use]
pub fn searched(message: &core_reducer::RenderedMessage) -> String {
    message
        .blocks
        .iter()
        .filter_map(|b| match &b.content {
            BlockContent::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `item` shows something: a cursor can be on it. A turn that ended as
/// asked, with no time to say, shows nothing; one cut short says how.
#[must_use]
pub fn shows(item: &TimelineItem) -> bool {
    match item {
        TimelineItem::Message(message) => !message.blocks.is_empty(),
        TimelineItem::Event(Event::PlanUpsert(plan)) => !matches!(plan.body, PlanBody::Removed),
        TimelineItem::Event(Event::TurnEnded {
            stop, elapsed_ms, ..
        }) => elapsed_ms.is_some() || !matches!(stop, None | Some(StopReason::EndTurn)),
        TimelineItem::Event(_) => true,
    }
}

/// `item` is the one named `key`, told without making its name.
#[must_use]
pub fn is(item: &TimelineItem, key: &core_schema::event::EventKey) -> bool {
    match (item, key) {
        (TimelineItem::Message(m), core_schema::event::EventKey::Message(id)) => m.id == *id,
        (TimelineItem::Message(_), _) => false,
        (TimelineItem::Event(e), key) => e.key() == *key,
    }
}

/// All of `item`, as it was given: a message's every block (thoughts,
/// attachments and resources too), in order; anything else as it copies.
#[must_use]
pub fn source(item: &TimelineItem) -> String {
    match item {
        TimelineItem::Message(message) => message
            .blocks
            .iter()
            .map(|b| block(&b.content))
            .collect::<Vec<_>>()
            .join("\n\n"),
        TimelineItem::Event(_) => copy(item),
    }
}
