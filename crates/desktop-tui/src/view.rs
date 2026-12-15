//! Draws the desktop. Reads the model only.

use core_reducer::{PendingApproval, TimelineItem};
use core_schema::event::{
    ApprovalKind, BlockContent, Event, PlanBody, PlanStatus, Role, Severity, StateField, StateKey,
    ToolContent, ToolStatus,
};
use core_schema::ids::UnixMillis;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};
use unicode_width::UnicodeWidthStr as _;

use crate::highlight::Highlighter;
use crate::layout::PaneId;
use crate::model::{Conversation, Desk, Focus, Fold, Picker, Search, Worker};
use crate::panes::Leaf;
use crate::{diff, markdown, text};

/// The narrowest and widest the sidebar is beside the panes.
const SIDEBAR_LEAST: u16 = 24;
const SIDEBAR_MOST: u16 = 34;
/// The narrowest screen the sidebar shows beside the panes on; on a
/// narrower one it shows alone while it has the keys.
const SIDEBAR_ROOM: u16 = 72;
/// The smallest pane worth drawing beside others: smaller, only the
/// focused one shows.
const PANE_LEAST: (u16, u16) = (24, 6);
/// The smallest screen drawn at all.
const SCREEN_LEAST: (u16, u16) = (20, 5);
/// A conversation pane shorter than this drops its borders and header,
/// and its editor is one row.
const COMPACT_BELOW: u16 = 10;
/// The most rows the prompt editor grows to.
const INPUT_ROWS: usize = 8;
/// Lines of a folded terminal's output that still show.
const FOLDED_OUTPUT: usize = 3;

/// What drawing keeps between frames: each item's lines, laid out for a
/// width, and the highlighter's trees. An item is laid out again only when
/// it, the width or its folding changed.
#[derive(Debug, Default)]
pub struct Painter {
    pub(crate) highlighter: Highlighter,
    items: std::collections::HashMap<String, Laid>,
    /// The items drawn this frame; the rest are forgotten after it.
    drawn: std::collections::HashSet<String>,
    /// The cells each terminal's pane had at the last frame.
    pub shell_sizes: std::collections::BTreeMap<core_schema::ids::TermId, (u16, u16)>,
    /// The pane being drawn is the focused one.
    here: bool,
    /// The conversation being drawn is too short for borders.
    compact: bool,
    /// How the timeline's cursor item lay at the last frame.
    pub shown: Option<crate::model::Shown>,
    /// The decision drawn whole at the last frame.
    pub offered: Option<crate::model::Offered>,
    /// How each session's patch lay at the last frame.
    pub patches: std::collections::BTreeMap<core_schema::ids::SessionId, crate::changes::PatchLaid>,
}

#[derive(Debug)]
struct Laid {
    item: TimelineItem,
    width: u16,
    unfolded: bool,
    lines: Vec<Line<'static>>,
}

/// An item's name, unique on the host.
fn item_key(session: core_schema::ids::SessionId, item: &TimelineItem) -> String {
    let session = core_schema::hex::hex(&session.0);
    match item {
        TimelineItem::Message(m) => format!("{session}/m/{}", m.id.0),
        TimelineItem::Event(e) => format!("{session}/{:?}", e.key()),
    }
}

impl Painter {
    fn item(&mut self, tab: &Conversation, item: &TimelineItem, width: u16) -> &[Line<'static>] {
        let key = item_key(tab.origin.session, item);
        let unfolded = fold_of(item).is_some_and(|f| tab.is_unfolded(&f));
        let fresh = self
            .items
            .get(&key)
            .is_some_and(|l| l.width == width && l.unfolded == unfolded && l.item == *item);
        if !fresh {
            let lines = self::item(item, tab, width, &mut self.highlighter, &key);
            self.items.insert(
                key.clone(),
                Laid {
                    item: item.clone(),
                    width,
                    unfolded,
                    lines,
                },
            );
        }
        self.drawn.insert(key.clone());
        &self.items[&key].lines
    }

    /// Forgets what this frame did not draw.
    fn sweep(&mut self) {
        let drawn = std::mem::take(&mut self.drawn);
        self.items.retain(|key, _| drawn.contains(key));
        self.highlighter
            .retain(|block| drawn.iter().any(|key| block.starts_with(key.as_str())));
    }
}

/// What folding an item depends on, if anything.
fn fold_of(item: &TimelineItem) -> Option<Fold> {
    match item {
        TimelineItem::Event(Event::ToolCallUpsert(call)) => Some(Fold::Tool(call.id.clone())),
        TimelineItem::Event(Event::TerminalUpsert(term)) => Some(Fold::Terminal(term.id.clone())),
        TimelineItem::Message(m) => Some(Fold::Thinking(m.id.clone())),
        TimelineItem::Event(_) => None,
    }
}

pub fn draw(frame: &mut Frame, desk: &Desk, painter: &mut Painter) {
    painter.shell_sizes.clear();
    painter.shown = None;
    painter.offered = None;
    painter.patches.clear();
    let area = frame.area();
    if area.width < SCREEN_LEAST.0 || area.height < SCREEN_LEAST.1 {
        frame.render_widget(
            Paragraph::new(format!(
                "Too small to show anything. {} q quits.",
                desk.prefix_label()
            ))
            .wrap(ratatui::widgets::Wrap { trim: true }),
            area,
        );
        painter.sweep();
        return;
    }
    let strip = desk.strip();
    let [body, strip_area, footer] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(u16::from(strip.is_some())),
        Constraint::Length(1),
    ])
    .areas(area);
    let beside = (desk.sidebar && body.width >= SIDEBAR_ROOM)
        .then(|| (body.width / 4).clamp(SIDEBAR_LEAST, SIDEBAR_MOST));
    match beside {
        Some(width) => {
            let [side, panes] =
                Layout::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(body);
            crate::sidebar::draw(frame, desk, side);
            self::panes(frame, desk, panes, painter);
        }
        // No room for both: the sidebar alone while it has the keys.
        None if desk.focus == Focus::Sidebar => crate::sidebar::draw(frame, desk, body),
        None => panes(frame, desk, body, painter),
    }
    if let Some(trouble) = strip {
        let mut text = trouble.text.clone();
        if trouble.count > 1 {
            text = format!("{text} (×{})", trouble.count);
        }
        let tail = format!("  {} . dismiss · e all", desk.prefix_label());
        let room = usize::from(strip_area.width).saturating_sub(tail.chars().count());
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(crate::wrap::head(&text, room)).fg(Color::Red),
                Span::raw(tail).dim(),
            ])),
            strip_area,
        );
    }
    self::footer(frame, desk, footer);
    painter.sweep();
}

/// The panes of the active tab in `area`, or the sheet over them.
fn panes(frame: &mut Frame, desk: &Desk, area: Rect, painter: &mut Painter) {
    match desk.focus {
        Focus::Search => {
            if let Some(search) = &desk.search {
                self::search(frame, desk, search, area);
                return;
            }
        }
        Focus::Commands => {
            if let Some(commands) = &desk.commands {
                crate::commands::draw(frame, desk, commands, area);
                return;
            }
        }
        Focus::Troubles => {
            crate::troubles::draw(frame, desk, area);
            return;
        }
        _ => {}
    }
    let tab = desk.panes.tab();
    let focused = tab.focused;
    let laid = |area: Rect| {
        if tab.zoomed {
            vec![(focused, area)]
        } else {
            tab.tree.rects(area)
        }
    };
    // Several panes, one too small: only the focused one shows.
    let crowded = |rects: &[(PaneId, Rect)]| {
        rects.len() > 1
            && rects
                .iter()
                .any(|(_, r)| r.width < PANE_LEAST.0 || r.height < PANE_LEAST.1)
    };
    let mut rects = laid(area);
    let bar = desk.panes.tabs.len() > 1 || tab.zoomed || crowded(&rects);
    let area = if bar {
        let [bar_area, rest] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        rects = laid(rest);
        let alone = crowded(&rects);
        tabs_bar(frame, desk, bar_area, alone);
        if alone {
            rects = vec![(focused, rest)];
        }
        rest
    } else {
        area
    };
    let _ = area;
    for (pane, rect) in rects {
        painter.here = pane == focused;
        let leaf = desk.panes.leaves.get(&pane).copied().unwrap_or(Leaf::Empty);
        self::leaf(frame, desk, pane, leaf, rect, painter);
    }
    painter.here = false;
}

/// What a tab is called: what its focused pane shows.
fn tab_name(desk: &Desk, tab: &crate::panes::Tab) -> String {
    match desk.panes.leaves.get(&tab.focused) {
        Some(Leaf::Conversation(id)) => desk
            .sessions
            .get(id)
            .map_or_else(|| "gone".to_owned(), Conversation::title),
        Some(Leaf::Terminal(term)) => desk
            .terms
            .iter()
            .find(|t| t.id == *term)
            .map_or_else(|| "terminal".to_owned(), crate::sidebar::term_name),
        Some(Leaf::Changes(_)) => "changes".to_owned(),
        Some(Leaf::Empty) | None => "empty".to_owned(),
    }
}

/// The tabs, and how the active one shows: zoomed, or one pane at a time
/// because the screen is too small for its panes.
fn tabs_bar(frame: &mut Frame, desk: &Desk, area: Rect, alone: bool) {
    let room = usize::from(area.width) / desk.panes.tabs.len().max(1);
    let mut spans = Vec::new();
    for (at, tab) in desk.panes.tabs.iter().enumerate() {
        let name = crate::wrap::head(&tab_name(desk, tab), room.saturating_sub(5).max(1));
        let label = format!(" {} {name} ", at + 1);
        spans.push(if at == desk.panes.active {
            Span::raw(label).reversed()
        } else {
            Span::raw(label).dim()
        });
    }
    let tab = desk.panes.tab();
    let count = tab.tree.panes().len();
    if count > 1 && (tab.zoomed || alone) {
        let at = tab
            .tree
            .panes()
            .iter()
            .position(|p| *p == tab.focused)
            .map_or(1, |i| i + 1);
        let why = if tab.zoomed {
            "zoomed"
        } else {
            "too small for all"
        };
        spans.push(Span::raw(format!(" pane {at} of {count} · {why} ")).fg(Color::Yellow));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// One pane, showing `leaf`.
fn leaf(
    frame: &mut Frame,
    desk: &Desk,
    pane: PaneId,
    leaf: Leaf,
    area: Rect,
    painter: &mut Painter,
) {
    let keys_here = painter.here && !desk.focus.is_sheet() && desk.focus != Focus::Sidebar;
    let note = |frame: &mut Frame, text: String| {
        frame.render_widget(
            Paragraph::new(text)
                .dim()
                .wrap(ratatui::widgets::Wrap { trim: true })
                .block(Block::bordered().border_style(border(keys_here))),
            area,
        );
    };
    match leaf {
        Leaf::Conversation(id) => match desk.sessions.get(&id) {
            Some(conversation) => session(frame, desk, conversation, area, painter),
            None => note(
                frame,
                format!(
                    "This session is no longer on this host. {} x closes the pane.",
                    desk.prefix_label()
                ),
            ),
        },
        Leaf::Terminal(term) => {
            if let Some(size) = crate::terminal::pane(frame, desk, term, area, keys_here) {
                painter.shell_sizes.insert(term, size);
            }
        }
        Leaf::Changes(id) => match desk.changes.get(&id) {
            Some(changes) => {
                if let Some(laid) =
                    crate::changes::draw(frame, changes, area, &mut painter.highlighter, keys_here)
                {
                    painter.patches.insert(id, laid);
                }
            }
            None => note(frame, "These changes are no longer read.".to_owned()),
        },
        Leaf::Empty => {
            let text = if desk.starting == Some(pane) {
                "Starting a shell…".to_owned()
            } else if !desk.scanned {
                "Reading sessions…".to_owned()
            } else {
                format!(
                    "Nothing here yet. Choose a session or shell in the sidebar ({p} s), \
                     or start a shell here ({p} t). {p} ? lists every command.",
                    p = desk.prefix_label()
                )
            };
            note(frame, text);
        }
    }
}

pub(crate) fn border(focused: bool) -> Style {
    if focused {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new().fg(Color::DarkGray)
    }
}

fn search(frame: &mut Frame, desk: &Desk, search: &Search, area: Rect) {
    let focused = desk.focus == Focus::Search;
    let [query_area, hits_area] =
        Layout::vertical([Constraint::Length(3), Constraint::Fill(1)]).areas(area);
    let width = usize::from(query_area.width.saturating_sub(2).max(1));
    let query = search.query.layout(width);
    // One row: the one the cursor is on.
    let row = query.rows.get(query.cursor.0).cloned().unwrap_or_default();
    frame.render_widget(
        Paragraph::new(row).block(
            Block::bordered()
                .title(" Search ")
                .border_style(border(focused)),
        ),
        query_area,
    );
    if focused {
        let x = query_area.x + 1 + u16::try_from(query.cursor.1).unwrap_or(0);
        frame.set_cursor_position(Position::new(x, query_area.y + 1));
    }
    let wanted = search.query.text().trim();
    // Hits of a query no longer typed show dimmed until the answer comes.
    let waiting = search.answered != search.asked;
    let block = Block::bordered().border_style(border(false));
    let block = match &search.note {
        Some(note) => block.title_bottom(Line::from(format!(" {note} ")).fg(Color::Yellow)),
        None => block,
    };
    if waiting && search.hits.is_empty() {
        frame.render_widget(Paragraph::new("Searching…").dim().block(block), hits_area);
        return;
    }
    if let Some(why) = &search.unavailable {
        frame.render_widget(Paragraph::new(why.as_str()).dim().block(block), hits_area);
        return;
    }
    if search.hits.is_empty() {
        let text = if wanted.is_empty() {
            ""
        } else {
            "Nothing found."
        };
        frame.render_widget(Paragraph::new(text).dim().block(block), hits_area);
        return;
    }
    let room = usize::from(hits_area.width.saturating_sub(5));
    let items: Vec<ListItem> = search
        .hits
        .iter()
        .map(|hit| {
            let title = desk.sessions.get(&hit.session).map_or_else(
                || "(no longer on this host)".to_owned(),
                |tab| {
                    let title = tab.title();
                    if title.is_empty() {
                        "(untitled)".to_owned()
                    } else {
                        title
                    }
                },
            );
            let snippet: String = hit.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
            let item = ListItem::new(vec![
                Line::from(crate::wrap::tail(&title, room)).bold(),
                Line::from(marked(&around(&snippet, wanted, room), wanted)),
            ]);
            if waiting { item.dim() } else { item }
        })
        .collect();
    let title = if waiting {
        " Searching… ".to_owned()
    } else {
        format!(" {} found ", search.hits.len())
    };
    let list = List::new(items)
        .block(block.title(title))
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol(Line::from("▌").fg(Color::Cyan));
    let mut state = ListState::default().with_selected(Some(search.cursor));
    frame.render_stateful_widget(list, hits_area, &mut state);
}

/// Where `wanted` first matches in `text`, case folded: its byte range.
fn find_folded(text: &str, wanted: &str, from: usize) -> Option<(usize, usize)> {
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

/// `text` in `room` cells, around its first match of `wanted`, so the
/// match shows; from its start when there is none.
fn around(text: &str, wanted: &str, room: usize) -> String {
    use unicode_width::UnicodeWidthStr as _;
    if text.width() <= room {
        return text.to_owned();
    }
    let Some((start, _)) = find_folded(text, wanted, 0) else {
        return crate::wrap::head(text, room);
    };
    // A third of the room before the match, the rest after.
    let before = &text[..start];
    let lead = crate::wrap::tail(before, room / 3);
    let shown = format!("{lead}{}", &text[start..]);
    crate::wrap::head(&shown, room)
}

/// `text` with each match of `wanted` (case folded) picked out.
fn marked(text: &str, wanted: &str) -> Vec<Span<'static>> {
    let mark = Style::new().fg(Color::Black).bg(Color::Yellow);
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some((start, end)) = find_folded(text, wanted, at) {
        spans.push(Span::raw(text[at..start].to_owned()));
        spans.push(Span::styled(text[start..end].to_owned(), mark));
        at = end;
    }
    spans.push(Span::raw(text[at..].to_owned()));
    spans
}

fn session(frame: &mut Frame, desk: &Desk, tab: &Conversation, area: Rect, painter: &mut Painter) {
    let compact = area.height < COMPACT_BELOW;
    painter.compact = compact;
    // The editor's own cells: inside its borders, or after its marker.
    let inner_width = area.width.saturating_sub(2).max(1);
    let input = tab.input.layout(usize::from(inner_width));
    let input_rows = if compact {
        1
    } else {
        input.rows.len().clamp(1, INPUT_ROWS)
    };
    let asking = tab.asking().map(|a| approval(a, desk.now, inner_width));
    // The decision takes what it needs, up to three fifths of the pane;
    // past that it scrolls.
    let most = usize::from(area.height) * 3 / 5;
    let asking_rows = asking
        .as_ref()
        .map_or(0, |a| (a.lines.len() + 2).min(most.max(3)));
    let edges = if compact { 0 } else { 2 };
    let [header, timeline, asking_area, input_area] = Layout::vertical([
        Constraint::Length(u16::from(!compact)),
        Constraint::Fill(1),
        Constraint::Length(u16::try_from(asking_rows).unwrap_or(u16::MAX)),
        Constraint::Length(u16::try_from(input_rows + edges).unwrap_or(u16::MAX)),
    ])
    .areas(area);
    // A cell kept at its end, so a pane's header never runs into the next.
    let header = Rect {
        width: header.width.saturating_sub(1),
        ..header
    };
    frame.render_widget(Paragraph::new(self::header(tab, header.width)), header);
    self::timeline(frame, desk, tab, timeline, painter);
    if let Some(asked) = asking {
        decision(frame, desk, tab, asked, asking_area, painter);
    }
    // The editor shows the rows around its cursor.
    let first = (input.cursor.0 + 1).saturating_sub(input_rows);
    let rows: Vec<Line> = input
        .rows
        .iter()
        .zip(&input.marks)
        .skip(first)
        .take(input_rows)
        .map(|(row, marks)| marked_row(row, marks))
        .collect();
    let hint = match (tab.gone, tab.worker, tab.running()) {
        (true, ..) => " Deleted elsewhere · Enter copies this text ".to_owned(),
        (false, Worker::Stopped, _) if tab.interrupted() => {
            " No worker runs this session; its last turn was interrupted ".to_owned()
        }
        (false, Worker::Stopped, _) => " No worker runs this session ".to_owned(),
        (false, _, Some(_)) => " Steer the running turn · Alt+Enter queues ".to_owned(),
        (false, _, None) => " Prompt ".to_owned(),
    };
    let hint = match tab.sending() {
        0 => hint,
        1 => format!("{hint}· sending… "),
        n => format!("{hint}· sending {n}… "),
    };
    let focused = desk.focus == Focus::Input && painter.here;
    if compact {
        // One row after a marker, in the editor's colour when it has the
        // keys.
        let mut row = vec![Span::styled("› ", border(focused))];
        if let Some(first) = rows.into_iter().next() {
            row.extend(first.spans);
        }
        frame.render_widget(Paragraph::new(Line::from(row)), input_area);
    } else {
        frame.render_widget(
            Paragraph::new(rows).block(Block::bordered().title(hint).border_style(border(focused))),
            input_area,
        );
    }
    if focused {
        // At the end of a full row the cursor sits on its last cell.
        let column = input.cursor.1.min(usize::from(inner_width) - 1);
        // Past the border, or past the marker.
        let x = input_area.x + if compact { 2 } else { 1 } + u16::try_from(column).unwrap_or(0);
        let y =
            input_area.y + u16::from(!compact) + u16::try_from(input.cursor.0 - first).unwrap_or(0);
        frame.set_cursor_position(Position::new(x, y));
        if let Some(picker) = desk
            .picker
            .as_ref()
            .filter(|p| p.session == tab.origin.session)
        {
            self::picker(frame, picker, Position::new(x, y), area);
        }
    }
}

/// A row of the editor, its mentions marked.
fn marked_row(row: &str, marks: &[std::ops::Range<usize>]) -> Line<'static> {
    let mut spans = Vec::new();
    let mut at = 0;
    for m in marks {
        if m.start > at {
            spans.push(Span::raw(row[at..m.start].to_owned()));
        }
        spans.push(Span::styled(row[m.clone()].to_owned(), MENTION));
        at = m.end;
    }
    spans.push(Span::raw(row[at..].to_owned()));
    Line::from(spans)
}

/// How a mention shows in the editor.
const MENTION: Style = Style::new()
    .fg(Color::Cyan)
    .add_modifier(Modifier::UNDERLINED);

/// The most rows of files the picker shows at once.
const PICKER_ROWS: usize = 8;

/// The `@` picker: a bordered popup just above the cursor (below it when
/// there is no room above), within `bounds`.
fn picker(frame: &mut Frame, picker: &Picker, cursor: Position, bounds: Rect) {
    let waiting = picker.answered.as_deref() != Some(picker.query.as_str());
    let mut lines: Vec<Line> = Vec::new();
    let first = (picker.cursor + 1).saturating_sub(PICKER_ROWS);
    for (i, hit) in picker.hits.iter().enumerate().skip(first).take(PICKER_ROWS) {
        let chosen = i == picker.cursor;
        let mut line = file_line(hit, picker, !waiting);
        if chosen {
            line = line.patch_style(Style::new().add_modifier(Modifier::REVERSED));
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(
            Line::from(if waiting {
                "Looking…"
            } else {
                "No matching files"
            })
            .dim(),
        );
    }
    if !picker.complete {
        lines.push(Line::from("Not every folder listed yet: type more of the path").dim());
    }
    let width = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .clamp(24, 72);
    let width = u16::try_from(width + 2)
        .unwrap_or(u16::MAX)
        .min(bounds.width);
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let above = cursor.y.saturating_sub(bounds.y) >= height;
    let y = if above {
        cursor.y - height
    } else {
        (cursor.y + 1).min(bounds.bottom().saturating_sub(height))
    };
    let x = cursor
        .x
        .saturating_sub(1)
        .min(bounds.right().saturating_sub(width))
        .max(bounds.x);
    let area = Rect::new(x, y, width, height.min(bounds.height));
    let title = if waiting { " Files … " } else { " Files " };
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(title)
                .title_bottom(" ↑↓ · Conversation picks · Esc ")
                .border_style(Style::new().fg(Color::Cyan)),
        ),
        area,
    );
}

/// A file found: its name with the matched letters bold, then its folder
/// dimmed. Letters are marked only for the query they were found for.
fn file_line(hit: &host_files::Hit, picker: &Picker, marked: bool) -> Line<'static> {
    let path = hit.path.trim_end_matches('/');
    let cut = path.rfind('/').map_or(0, |i| i + 1);
    let matched: std::collections::BTreeSet<usize> = if marked {
        hit.positions.iter().copied().collect()
    } else {
        std::collections::BTreeSet::new()
    };
    let mut spans = Vec::new();
    for (i, c) in path.chars().enumerate().skip(path[..cut].chars().count()) {
        let style = if matched.contains(&i) {
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        spans.push(Span::styled(c.to_string(), style));
    }
    if hit.dir {
        spans.push(Span::raw("/"));
    }
    let mut folder = path[..cut].trim_end_matches('/').to_owned();
    if hit.root > 0
        && let Some(label) = picker.roots.get(hit.root)
    {
        folder = if folder.is_empty() {
            label.clone()
        } else {
            format!("{label}/{folder}")
        };
    }
    if !folder.is_empty() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(folder, Style::new().dim()));
    }
    Line::from(spans)
}

fn header(tab: &Conversation, width: u16) -> Line<'static> {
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
    spans.push(
        Span::raw(format!(
            "{agent}{}",
            crate::wrap::tail(&tab.origin.workspace.path, room)
        ))
        .dim(),
    );
    Line::from(spans)
}

/// The decision shown in `tab`, laid out as `asked`, in `area`: whole when
/// it fits, else a window that follows the cursor.
fn decision(
    frame: &mut Frame,
    desk: &Desk,
    tab: &Conversation,
    asked: Asked,
    area: Rect,
    painter: &mut Painter,
) {
    let Some(approval) = tab.asking() else {
        return;
    };
    let rows = usize::from(area.height.saturating_sub(2));
    let whole = asked.lines.len() <= rows;
    // The option under the cursor always shows: the window follows it.
    let cursor = asked.options.get(tab.choosing.option).copied().unwrap_or(0);
    let top = if whole {
        0
    } else {
        (cursor + 1).saturating_sub(rows)
    };
    if rows > 0 {
        painter.offered = painter.here.then_some(crate::model::Offered {
            session: tab.origin.session,
            request: approval.request_id,
            fence: approval.fence_epoch,
            whole,
        });
    }
    let focused = desk.focus == Focus::Decision && painter.here;
    let title = match tab.asking_place() {
        Some((at, count)) if count > 1 => format!(" Decision {at} of {count} · ←→ "),
        _ => " Decision needed ".to_owned(),
    };
    let lines: Vec<Line> = asked
        .lines
        .into_iter()
        .enumerate()
        .skip(top)
        .take(rows)
        .map(|(i, line)| {
            if focused && i == cursor {
                line.patch_style(Style::new().add_modifier(Modifier::REVERSED))
            } else {
                line
            }
        })
        .collect();
    let mut block = Block::bordered()
        .title(title)
        .border_style(Style::new().fg(Color::Yellow));
    if !whole {
        block = block.title_bottom(Line::from(" ↑↓ more ").right_aligned());
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// A decision laid out: its lines, and which line each option is on.
struct Asked {
    lines: Vec<Line<'static>>,
    options: Vec<usize>,
}

/// What an option does, in a few words.
fn kind(kind: &ApprovalKind) -> String {
    match kind {
        ApprovalKind::AllowOnce => "allow, this once".to_owned(),
        ApprovalKind::AllowAlways => "allow from now on".to_owned(),
        ApprovalKind::RejectOnce => "refuse, this once".to_owned(),
        ApprovalKind::RejectAlways => "refuse from now on".to_owned(),
        ApprovalKind::Other(other) => other.clone(),
    }
}

/// How long until `until`, as of `now`, in words.
pub(crate) fn left(now: UnixMillis, until: UnixMillis) -> Option<String> {
    let ms = until.0.checked_sub(now.0)?;
    Some(match ms / 1000 {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s => format!("{} h", s / 3600),
    })
}

fn approval(approval: &PendingApproval, now: UnixMillis, width: u16) -> Asked {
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
        lines.extend(wrap(
            vec![Span::raw(format!("in {}", command.cwd)).dim()],
            width,
        ));
    }
    if let Some(summary) = &context.summary {
        lines.extend(wrap(vec![Span::raw(summary.clone())], width));
    }
    if context.expires_at.0 != u64::MAX {
        let when = left(now, context.expires_at).map_or_else(
            || "past its time".to_owned(),
            |l| format!("answer within {l}"),
        );
        lines.push(Line::from(when).dim());
    }
    let mut options = Vec::new();
    for (i, option) in context.options.iter().enumerate() {
        options.push(lines.len());
        let number = if i < 9 {
            format!(" {} ", i + 1)
        } else {
            "   ".to_owned()
        };
        lines.push(Line::from(vec![
            Span::styled(number, Style::new().fg(Color::Black).bg(Color::Yellow)),
            Span::raw(format!(" {}", option.label)),
            Span::raw(format!("  {}", kind(&option.kind))).dim(),
        ]));
    }
    Asked { lines, options }
}

fn timeline(frame: &mut Frame, desk: &Desk, tab: &Conversation, area: Rect, painter: &mut Painter) {
    let focused = desk.focus == Focus::Timeline && painter.here;
    let compact = painter.compact;
    let mut block = if compact {
        Block::new()
    } else {
        Block::bordered().border_style(border(focused))
    };
    let inner = block.inner(area);
    let width = inner.width.saturating_sub(2).max(1);
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor_span = None;
    let current = tab
        .cursor
        .unwrap_or(tab.view.timeline.len().saturating_sub(1));
    for (i, item) in tab.view.timeline.iter().enumerate() {
        let rendered = painter.item(tab, item, width);
        if rendered.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let start = lines.len();
        let marked = focused && i == current;
        lines.extend(rendered.iter().map(|line| {
            let mut spans = vec![if marked {
                Span::styled("▌ ", Style::new().fg(Color::Cyan))
            } else {
                Span::raw("  ")
            }];
            spans.extend(line.spans.iter().cloned());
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
        // A tall item, scrolled inside: never past its end.
        (Some(_), Some((start, end))) if end - start > height => {
            start + tab.within.min(end - start - height)
        }
        // The item under the cursor, bottom-aligned when it fits.
        (Some(_), Some((start, end))) => end.saturating_sub(height).min(start),
    };
    painter.shown = cursor_span
        .filter(|_| painter.here)
        .map(|(start, end)| crate::model::Shown {
            item: current,
            lines: end - start,
            height,
        });
    // What of the cursor's item is out of sight, on the border, so no line
    // is hidden for it.
    if let Some((start, end)) = cursor_span.filter(|_| !compact) {
        let above = top.saturating_sub(start).min(end - start);
        let below = end.saturating_sub(top + height).min(end - start);
        if above > 0 {
            block = block.title_top(Line::from(format!(" ↑ {above} ")).right_aligned().dim());
        }
        if below > 0 {
            block = block.title_bottom(
                Line::from(format!(" ↓ {below} more "))
                    .right_aligned()
                    .dim(),
            );
        }
    }
    frame.render_widget(block, area);
    let shown: Vec<Line> = lines.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(shown), inner);
}

fn item(
    item: &TimelineItem,
    tab: &Conversation,
    width: u16,
    highlighter: &mut Highlighter,
    key: &str,
) -> Vec<Line<'static>> {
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
                    BlockContent::Text(text) if !user => {
                        lines.extend(markdown::render(
                            text,
                            width,
                            highlighter,
                            &format!("{key}/{}", block.id.0),
                        ));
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
        TimelineItem::Event(event) => self::event(event, tab, width, highlighter),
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

fn event(
    event: &Event,
    tab: &Conversation,
    width: u16,
    highlighter: &mut Highlighter,
) -> Vec<Line<'static>> {
    match event {
        Event::ToolCallUpsert(call) => tool_call(call, tab, width, highlighter),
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
        | Event::PromptQueued(_)
        | Event::PromptDropped(_) => Vec::new(),
    }
}

fn tool_call(
    call: &core_schema::event::ToolCallUpsert,
    tab: &Conversation,
    width: u16,
    highlighter: &mut Highlighter,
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
                    lines.extend(indent(diff::render(
                        &patch.text,
                        width.saturating_sub(2),
                        highlighter,
                    )));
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
    tab: &Conversation,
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
fn option_label(tab: &Conversation, request: core_schema::ids::RequestId, option: &str) -> String {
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

/// `lines` moved two cells right.
fn indent(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

fn footer(frame: &mut Frame, desk: &Desk, area: Rect) {
    let prefix = desk.prefix_label();
    // After the prefix: what the next key does.
    if desk.prefixed {
        let mut hints: Vec<(String, String)> = desk.prefix_hints();
        hints.insert(0, (prefix.clone(), "then".to_owned()));
        fit(frame, area, &hints, Style::new().fg(Color::Cyan));
        return;
    }
    let pair = |keys: &str, what: &str| (keys.to_owned(), what.to_owned());
    let mut hints: Vec<(String, String)> = match desk.focus {
        Focus::Sidebar => vec![
            pair("↑↓", "choose"),
            pair("Enter", "open"),
            pair("→", "show"),
            pair("←", "fold"),
            pair("Esc", "pane"),
        ],
        Focus::Timeline => vec![
            pair("↑↓", "move"),
            pair("PgUp/PgDn", "scroll"),
            pair("Enter", "fold"),
            pair("y", "copy"),
            pair("Tab", "editor"),
        ],
        Focus::Input => vec![
            pair("Enter", "send"),
            pair("Ctrl+J", "new line"),
            pair("Esc", "timeline"),
        ],
        Focus::Decision => vec![
            pair("↑↓", "option"),
            pair("Enter", "decide"),
            pair("←→", "other decisions"),
            pair("Esc", "timeline"),
        ],
        Focus::Shell => vec![pair("keys", "go to the terminal")],
        Focus::Changes => vec![
            pair("↑↓", "file"),
            pair("PgUp/PgDn", "scroll"),
            pair("J/K", "row"),
            pair("g/G", "top/end"),
            pair("r", "list again"),
            pair("Esc", "close"),
        ],
        Focus::Blank => vec![
            pair("Enter", "sidebar"),
            pair(&format!("{prefix} t"), "shell"),
        ],
        Focus::Search => vec![
            pair("type", "search every session"),
            pair("Enter", "open"),
            pair("Esc", "close"),
        ],
        Focus::Commands => vec![
            pair("type", "find"),
            pair("Enter", "run"),
            pair("Esc", "close"),
        ],
        Focus::Troubles => vec![pair("Enter", "copy"), pair("Esc", "close")],
    };
    let in_pane = matches!(desk.focus, Focus::Timeline | Focus::Input | Focus::Decision);
    if in_pane
        && desk
            .conversation()
            .and_then(Conversation::running)
            .is_some()
    {
        hints.push(pair("Ctrl+C", "stop"));
    }
    if desk.waiting() > 0 && desk.focus != Focus::Decision && !desk.focus.is_sheet() {
        hints.push(pair("Ctrl+O", &format!("{} waiting", desk.waiting())));
    }
    let unseen = desk.unseen();
    if unseen > 0 && desk.strip().is_none() {
        hints.push(pair(&format!("{prefix} e"), &format!("{unseen} troubles")));
    }
    // Always last, always shown: where every command is.
    hints.push(pair(&format!("{prefix} ?"), "commands"));
    fit(frame, area, &hints, Style::new());
}

/// `hints` as `keys what · keys what`, as many as fit in `area`; the last
/// is always kept.
fn fit(frame: &mut Frame, area: Rect, hints: &[(String, String)], keys: Style) {
    let width = |h: &(String, String)| h.0.chars().count() + h.1.chars().count() + 4;
    let Some((last, rest)) = hints.split_last() else {
        return;
    };
    let mut room = usize::from(area.width).saturating_sub(width(last));
    let mut shown: Vec<&(String, String)> = Vec::new();
    for hint in rest {
        if width(hint) > room {
            break;
        }
        room -= width(hint);
        shown.push(hint);
    }
    shown.push(last);
    let mut spans = Vec::new();
    for (at, (k, what)) in shown.into_iter().enumerate() {
        if at > 0 {
            spans.push(Span::raw(" · ").dim());
        }
        spans.push(Span::styled(k.clone(), keys.add_modifier(Modifier::BOLD)));
        spans.push(Span::raw(format!(" {what}")).dim());
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Word-wraps styled `spans` to `width` cells.
#[must_use]
pub fn wrap(spans: Vec<Span<'static>>, width: u16) -> Vec<Line<'static>> {
    crate::wrap::words(spans, usize::from(width))
        .into_iter()
        .map(Line::from)
        .collect()
}
