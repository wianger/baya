//! Draws the desktop. Reads the model only.

use core_reducer::{PendingApproval, TimelineItem};
use core_schema::event::{
    BlockContent, Event, PlanBody, PlanStatus, Role, Severity, StateField, StateKey, ToolContent,
    ToolStatus,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::model::{Desk, Focus, Fold, Tab, Worker};
use crate::text;

/// The session list's width, borders included.
const SESSIONS_WIDTH: u16 = 34;
/// The most rows the prompt editor grows to.
const INPUT_ROWS: usize = 8;
/// Lines of a folded terminal's output that still show.
const FOLDED_OUTPUT: usize = 3;

pub fn draw(frame: &mut Frame, desk: &Desk) {
    let [main, footer] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());
    let [list, session] =
        Layout::horizontal([Constraint::Length(SESSIONS_WIDTH), Constraint::Fill(1)]).areas(main);
    sessions(frame, desk, list);
    match desk.tab() {
        Some(tab) => self::session(frame, desk, tab, session),
        None => frame.render_widget(
            Paragraph::new("No sessions on this host yet.")
                .dim()
                .block(Block::bordered()),
            session,
        ),
    }
    self::footer(frame, desk, footer);
}

fn border(focused: bool) -> Style {
    if focused {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new().fg(Color::DarkGray)
    }
}

fn sessions(frame: &mut Frame, desk: &Desk, area: Rect) {
    let order = desk.order();
    let items: Vec<ListItem> = order
        .iter()
        .map(|id| {
            let tab = &desk.tabs[id];
            let (mark, color) = if tab.asking().is_some() {
                ("!", Color::Yellow)
            } else if tab.running().is_some() {
                ("●", Color::Green)
            } else if tab.worker == Worker::Stopped {
                ("·", Color::DarkGray)
            } else {
                ("○", Color::Gray)
            };
            let title = tab.title();
            let title = if title.is_empty() {
                "(untitled)".to_owned()
            } else {
                title
            };
            let place = std::path::Path::new(&tab.origin.workspace.path)
                .file_name()
                .map_or_else(
                    || tab.origin.workspace.path.clone(),
                    |n| n.to_string_lossy().into_owned(),
                );
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(format!("{mark} "), Style::new().fg(color).bold()),
                    Span::raw(title),
                ]),
                Line::from(format!("  {} · {place}", tab.origin.agent)).dim(),
            ])
        })
        .collect();
    let selected = desk
        .selected
        .and_then(|id| order.iter().position(|o| *o == id));
    let list = List::new(items)
        .block(
            Block::bordered()
                .title(" Sessions ")
                .border_style(border(desk.focus == Focus::Sessions)),
        )
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol(Line::from("▌").fg(Color::Cyan));
    let mut state = ListState::default().with_selected(selected);
    frame.render_stateful_widget(list, area, &mut state);
}

fn session(frame: &mut Frame, desk: &Desk, tab: &Tab, area: Rect) {
    let inner_width = area.width.saturating_sub(2).max(1);
    let input = tab.input.layout(usize::from(inner_width));
    let input_rows = input.rows.len().clamp(1, INPUT_ROWS);
    let asking = tab.asking().map(|a| approval(a, tab, inner_width));
    let asking_rows = asking.as_ref().map_or(0, |lines| lines.len() + 2);
    let [header, timeline, asking_area, input_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(u16::try_from(asking_rows).unwrap_or(u16::MAX)),
        Constraint::Length(u16::try_from(input_rows + 2).unwrap_or(u16::MAX)),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(self::header(tab, header.width)), header);
    self::timeline(frame, desk, tab, timeline);
    if let Some(lines) = asking {
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::bordered()
                    .title(" Decision needed ")
                    .border_style(Style::new().fg(Color::Yellow)),
            ),
            asking_area,
        );
    }
    // The editor shows the rows around its cursor.
    let first = (input.cursor.0 + 1).saturating_sub(input_rows);
    let rows: Vec<Line> = input
        .rows
        .iter()
        .skip(first)
        .take(input_rows)
        .map(|r| Line::raw(r.clone()))
        .collect();
    let hint = match (tab.worker, tab.running()) {
        (Worker::Stopped, _) => " No worker runs this session ",
        (_, Some(_)) => " Steer the running turn · Alt+Enter queues ",
        (_, None) => " Prompt ",
    };
    let focused = desk.focus == Focus::Input;
    frame.render_widget(
        Paragraph::new(rows).block(Block::bordered().title(hint).border_style(border(focused))),
        input_area,
    );
    if focused {
        let x = input_area.x + 1 + u16::try_from(input.cursor.1).unwrap_or(0);
        let y = input_area.y + 1 + u16::try_from(input.cursor.0 - first).unwrap_or(0);
        frame.set_cursor_position(Position::new(x, y));
    }
}

fn header(tab: &Tab, width: u16) -> Line<'static> {
    let title = tab.title();
    let mut spans = vec![Span::styled(
        if title.is_empty() {
            "(untitled)".to_owned()
        } else {
            title
        },
        Style::new().bold(),
    )];
    spans.push(match (tab.worker, tab.running()) {
        (Worker::Stopped, _) => Span::raw("  stopped").dim(),
        (Worker::Joining, _) => Span::raw("  joining…").dim(),
        (Worker::Live, Some(turn)) => Span::styled(
            format!("  running turn {}", turn.0),
            Style::new().fg(Color::Green),
        ),
        (Worker::Live, None) => Span::raw("  idle").dim(),
    });
    if let Some(StateField::Context(context)) = tab.view.state.get(&StateKey::Context)
        && context.size > 0
    {
        let percent = context.used.saturating_mul(100) / context.size;
        spans.push(Span::raw(format!("  context {percent}%")).dim());
    }
    // Where it works goes last; only the path gives way, from the left.
    let used: usize = spans.iter().map(Span::width).sum();
    let agent = format!("  {} · ", tab.origin.agent);
    let room = usize::from(width).saturating_sub(used + agent.width());
    spans.push(Span::raw(format!("{agent}{}", tail(&tab.origin.workspace.path, room))).dim());
    Line::from(spans)
}

/// The end of `text` that fits in `room` cells, marked with `…` when cut.
fn tail(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_owned();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 1;
    for g in text.graphemes(true).rev() {
        if used + g.width() > room {
            break;
        }
        used += g.width();
        kept.push(g);
    }
    if room == 0 {
        return String::new();
    }
    kept.reverse();
    format!("…{}", kept.concat())
}

fn approval(approval: &PendingApproval, tab: &Tab, width: u16) -> Vec<Line<'static>> {
    let context = &approval.context;
    let mut lines = wrap(
        vec![Span::styled(context.title.clone(), Style::new().bold())],
        width,
    );
    if let Some(command) = &context.command {
        lines.extend(wrap(
            vec![Span::styled(
                format!("$ {}", command.command),
                Style::new().fg(Color::Yellow),
            )],
            width,
        ));
        lines.push(Line::from(format!("  in {}", command.cwd)).dim());
    }
    if let Some(summary) = &context.summary {
        lines.extend(wrap(vec![Span::raw(summary.clone())], width));
    }
    let mut options: Vec<Span> = Vec::new();
    for (i, option) in context.options.iter().enumerate().take(9) {
        options.push(Span::styled(
            format!("{}", i + 1),
            Style::new().fg(Color::Black).bg(Color::Yellow),
        ));
        options.push(Span::raw(format!(" {}   ", option.label)));
    }
    let more = tab.view.pending_approvals.len().saturating_sub(1);
    if more > 0 {
        options.push(Span::raw(format!("({more} more waiting)")).dim());
    }
    lines.extend(wrap(options, width));
    lines
}

fn timeline(frame: &mut Frame, desk: &Desk, tab: &Tab, area: Rect) {
    let focused = desk.focus == Focus::Timeline;
    let block = Block::bordered().border_style(border(focused));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = inner.width.saturating_sub(2).max(1);
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor_span = None;
    let current = tab
        .cursor
        .unwrap_or(tab.view.timeline.len().saturating_sub(1));
    for (i, item) in tab.view.timeline.iter().enumerate() {
        let rendered = self::item(item, tab, width);
        if rendered.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let start = lines.len();
        let marked = focused && i == current;
        lines.extend(rendered.into_iter().map(|line| {
            let mut spans = vec![if marked {
                Span::styled("▌ ", Style::new().fg(Color::Cyan))
            } else {
                Span::raw("  ")
            }];
            spans.extend(line.spans);
            Line::from(spans).style(line.style)
        }));
        if i == current {
            cursor_span = Some((start, lines.len()));
        }
    }
    for prompt in &tab.view.queued_prompts {
        let text: String = prompt
            .content
            .iter()
            .map(|b| text::block(&b.content))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(Line::default());
        for line in wrap(vec![Span::raw(format!("queued: {text}"))], width) {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(line.spans);
            lines.push(Line::from(spans).dim());
        }
    }
    let height = usize::from(inner.height);
    let total = lines.len();
    let top = match (tab.cursor, cursor_span) {
        // Following: the newest lines.
        (None, _) | (_, None) => total.saturating_sub(height),
        // The item under the cursor, bottom-aligned when it fits.
        (Some(_), Some((start, end))) => end.saturating_sub(height).min(start),
    };
    let shown: Vec<Line> = lines.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(shown), inner);
}

fn item(item: &TimelineItem, tab: &Tab, width: u16) -> Vec<Line<'static>> {
    match item {
        TimelineItem::Message(message) => {
            let mut lines = Vec::new();
            let user = message.role == Role::User;
            for block in &message.blocks {
                match &block.content {
                    BlockContent::Thinking(thought) => {
                        if tab.is_unfolded(&Fold::Thinking(message.id.clone())) {
                            for line in thought.lines() {
                                lines.extend(wrap(
                                    vec![Span::styled(
                                        line.to_owned(),
                                        Style::new().dim().italic(),
                                    )],
                                    width,
                                ));
                            }
                        } else {
                            lines.push(
                                Line::from(format!(
                                    "✻ Thought for {} lines",
                                    thought.lines().count()
                                ))
                                .dim()
                                .italic(),
                            );
                        }
                    }
                    content => {
                        let text = text::block(content);
                        for (n, line) in text.lines().enumerate() {
                            let spans = if user && n == 0 && lines.is_empty() {
                                vec![
                                    Span::styled("› ", Style::new().fg(Color::Cyan).bold()),
                                    Span::styled(line.to_owned(), Style::new().bold()),
                                ]
                            } else if user {
                                vec![
                                    Span::raw("  "),
                                    Span::styled(line.to_owned(), Style::new().bold()),
                                ]
                            } else {
                                vec![Span::raw(line.to_owned())]
                            };
                            lines.extend(wrap(spans, width));
                        }
                    }
                }
            }
            lines
        }
        TimelineItem::Event(event) => self::event(event, tab, width),
    }
}

fn status_color(status: &ToolStatus) -> Color {
    match status {
        ToolStatus::Completed => Color::Green,
        ToolStatus::Failed => Color::Red,
        ToolStatus::Cancelled => Color::DarkGray,
        ToolStatus::InProgress => Color::Cyan,
        ToolStatus::Pending | ToolStatus::Paused | ToolStatus::Other(_) => Color::Yellow,
    }
}

fn event(event: &Event, tab: &Tab, width: u16) -> Vec<Line<'static>> {
    match event {
        Event::ToolCallUpsert(call) => tool_call(call, tab, width),
        Event::TerminalUpsert(term) => terminal(term, tab, width),
        Event::PlanUpsert(plan) => match &plan.body {
            PlanBody::Items(entries) => entries
                .iter()
                .flat_map(|entry| {
                    let (mark, style) = match entry.status {
                        PlanStatus::Completed => {
                            ("☒ ", Style::new().fg(Color::Green).crossed_out())
                        }
                        PlanStatus::InProgress => ("◐ ", Style::new().fg(Color::Cyan)),
                        PlanStatus::Cancelled => ("☐ ", Style::new().dim().crossed_out()),
                        PlanStatus::Pending | PlanStatus::Other(_) => ("☐ ", Style::new()),
                    };
                    wrap(
                        vec![Span::styled(format!("{mark}{}", entry.content), style)],
                        width,
                    )
                })
                .collect(),
            PlanBody::Markdown { text, .. } => text
                .lines()
                .flat_map(|line| wrap(vec![Span::raw(line.to_owned())], width))
                .collect(),
            PlanBody::Removed => Vec::new(),
        },
        Event::ApprovalRequested(request) => wrap(
            vec![
                Span::styled("? ", Style::new().fg(Color::Yellow).bold()),
                Span::raw(request.context.title.clone()),
            ],
            width,
        ),
        Event::ApprovalResolved(resolved) => {
            let what = match &resolved.decision {
                core_schema::event::Decision::Selected(option) => {
                    option_label(tab, resolved.request_id, option)
                }
                core_schema::event::Decision::Cancelled => "Cancelled".to_owned(),
            };
            let by = resolved
                .by_device
                .map_or_else(String::new, |d| format!(" by {d}"));
            vec![Line::from(format!("  ⎿ {what}{by}")).dim()]
        }
        Event::Notice(notice) => {
            let color = match notice.severity {
                Severity::Error => Color::Red,
                Severity::Warning => Color::Yellow,
                _ => Color::Gray,
            };
            wrap(
                vec![Span::styled(
                    text::copy(&TimelineItem::Event(event.clone())),
                    Style::new().fg(color),
                )],
                width,
            )
        }
        Event::CompactionUpsert(_) => vec![Line::from("⋯ the conversation was compacted").dim()],
        Event::SubagentUpdate(sub) => wrap(
            vec![Span::raw(format!("↳ {}", sub.title.as_deref().unwrap_or("subagent"))).dim()],
            width,
        ),
        Event::BlobRef(blob) => {
            vec![Line::from(format!("▣ {} ({} bytes)", blob.mime, blob.size)).dim()]
        }
        Event::MessageUpsert(_)
        | Event::StateUpdate(_)
        | Event::TurnStarted { .. }
        | Event::TurnEnded { .. }
        | Event::PromptQueued(_) => Vec::new(),
    }
}

fn tool_call(
    call: &core_schema::event::ToolCallUpsert,
    tab: &Tab,
    width: u16,
) -> Vec<Line<'static>> {
    let color = status_color(&call.status);
    let mut lines = wrap(
        vec![
            Span::styled("⏺ ", Style::new().fg(color)),
            Span::styled(call.title.clone(), Style::new().bold()),
            Span::raw(format!("  {}", text::status(&call.status))).fg(color),
        ],
        width,
    );
    if !tab.is_unfolded(&Fold::Tool(call.id.clone())) {
        let more = call.content.len() + usize::from(call.raw_output.is_some());
        if more > 0 {
            lines.push(Line::from("  ⎿ Enter shows it all").dim());
        }
        return lines;
    }
    if let Some(input) = &call.raw_input {
        for line in input.lines() {
            lines.extend(wrap(vec![Span::raw(format!("  {line}")).dim()], width));
        }
    }
    for content in &call.content {
        match content {
            ToolContent::Diff(diff) => {
                if let Some(patch) = &diff.patch {
                    lines.extend(self::patch(&patch.text, width));
                } else {
                    for change in &diff.changes {
                        lines.push(Line::from(format!("  {:?} {}", change.op, change.path)));
                    }
                }
            }
            ToolContent::Content(content) => {
                for line in text::block(content).lines() {
                    lines.extend(wrap(vec![Span::raw(format!("  {line}"))], width));
                }
            }
            ToolContent::Terminal(_) | ToolContent::Session(_) => {}
        }
    }
    if let Some(output) = &call.raw_output {
        for line in output.lines() {
            lines.extend(wrap(vec![Span::raw(format!("  {line}")).dim()], width));
        }
    }
    lines
}

fn terminal(
    term: &core_schema::event::TerminalUpsert,
    tab: &Tab,
    width: u16,
) -> Vec<Line<'static>> {
    let mut lines = wrap(
        vec![Span::styled(
            format!("$ {}", term.command.as_deref().unwrap_or("terminal")),
            Style::new().fg(Color::Yellow),
        )],
        width,
    );
    let output: Vec<&str> = term.output.lines().collect();
    let unfolded = tab.is_unfolded(&Fold::Terminal(term.id.clone()));
    let skip = if unfolded {
        0
    } else {
        output.len().saturating_sub(FOLDED_OUTPUT)
    };
    if skip > 0 {
        lines.push(Line::from(format!("  … {skip} lines above")).dim());
    }
    for line in &output[skip..] {
        lines.extend(wrap(vec![Span::raw(format!("  {line}"))], width));
    }
    if let Some(exit) = &term.exit {
        let (text, color) = match (exit.code, &exit.signal) {
            (Some(0), _) => ("exit 0".to_owned(), Color::Green),
            (Some(code), _) => (format!("exit {code}"), Color::Red),
            (None, Some(signal)) => (format!("killed by {signal}"), Color::Red),
            (None, None) => ("ended".to_owned(), Color::DarkGray),
        };
        lines.push(Line::from(Span::styled(
            format!("  {text}"),
            Style::new().fg(color),
        )));
    }
    lines
}

/// The label of the option a decision chose, as the request offered it.
fn option_label(tab: &Tab, request: core_schema::ids::RequestId, option: &str) -> String {
    tab.view
        .timeline
        .iter()
        .find_map(|item| match item {
            TimelineItem::Event(Event::ApprovalRequested(asked)) if asked.request_id == request => {
                asked
                    .context
                    .options
                    .iter()
                    .find(|o| o.id == option)
                    .map(|o| o.label.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| option.to_owned())
}

/// A unified patch, coloured by line.
fn patch(text: &str, width: u16) -> Vec<Line<'static>> {
    text.lines()
        .flat_map(|line| {
            let style = if line.starts_with("+++") || line.starts_with("---") {
                Style::new().bold()
            } else if line.starts_with('+') {
                Style::new().fg(Color::Green)
            } else if line.starts_with('-') {
                Style::new().fg(Color::Red)
            } else if line.starts_with("@@") {
                Style::new().fg(Color::Cyan)
            } else {
                Style::new().dim()
            };
            wrap(vec![Span::styled(format!("  {line}"), style)], width)
        })
        .collect()
}

fn footer(frame: &mut Frame, desk: &Desk, area: Rect) {
    if let Some(trouble) = desk.troubles.last() {
        frame.render_widget(
            Paragraph::new(Line::from(trouble.clone()).fg(Color::Red)),
            area,
        );
        return;
    }
    let hints = match desk.focus {
        Focus::Sessions => "↑↓ choose · Enter write · Tab timeline",
        Focus::Timeline => "↑↓ move · Enter fold/unfold · y copy · Esc newest",
        Focus::Input => "Enter send · Shift+Enter or Ctrl+J new line · Esc timeline",
    };
    let mut spans = vec![Span::raw(hints)];
    if desk.tab().and_then(Tab::asking).is_some() {
        spans.push(Span::raw(" · Alt+1–9 decide").fg(Color::Yellow));
    }
    if desk.tab().and_then(Tab::running).is_some() {
        spans.push(Span::raw(" · Ctrl+C stop"));
    }
    spans.push(Span::raw(" · Ctrl+Q quit"));
    frame.render_widget(Paragraph::new(Line::from(spans).dim()), area);
}

/// Word-wraps styled `spans` to `width` cells. Words longer than a row are
/// broken between graphemes; spaces at a break are dropped.
#[must_use]
pub fn wrap(spans: Vec<Span<'static>>, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut line: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for span in spans {
        let style = span.style;
        for word in span.content.split_word_bounds() {
            let w = word.width();
            if used + w > width && used > 0 {
                lines.push(Line::from(std::mem::take(&mut line)));
                used = 0;
                if word.chars().all(char::is_whitespace) {
                    continue;
                }
            }
            if w <= width {
                line.push(Span::styled(word.to_owned(), style));
                used += w;
                continue;
            }
            for g in word.graphemes(true) {
                let gw = g.width();
                if used + gw > width && used > 0 {
                    lines.push(Line::from(std::mem::take(&mut line)));
                    used = 0;
                }
                line.push(Span::styled(g.to_owned(), style));
                used += gw;
            }
        }
    }
    lines.push(Line::from(line));
    lines
}
