//! Draws the desktop. Reads the model only.

use core_reducer::{PendingApproval, TimelineItem};
use core_schema::event::{
    ApprovalKind, BlockContent, Event, EventKey, PlanBody, PlanStatus, Role, Severity, StateField,
    StateKey, StopReason, ToolContent, ToolStatus,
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
    /// Where each conversation shown is read from, as this frame settled
    /// it.
    pub readings: std::collections::BTreeMap<core_schema::ids::SessionId, crate::reading::Reading>,
    /// The focused pane's decision as the last frame drew it.
    pub offered: Option<crate::model::Offered>,
    /// What this frame painted.
    pub painted: crate::model::Painted,
    /// Each decision's box as the last frame left it.
    pub decisions:
        std::collections::BTreeMap<core_schema::ids::SessionId, crate::model::DecisionBox>,
    /// How each session's patch lay at the last frame.
    pub patches: std::collections::BTreeMap<core_schema::ids::SessionId, crate::changes::PatchLaid>,
    /// Where the panes lay at the last frame they were drawn in.
    pub panes_area: Option<Rect>,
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

/// Where a frame of `area` puts what it shows.
struct Regions {
    /// The sidebar, when it shows.
    side: Option<Rect>,
    /// The panes (or the sheet over them), when they show.
    panes: Option<Rect>,
    strip: Rect,
    footer: Rect,
}

/// How a frame of `area` is laid out, if it is large enough to show
/// anything.
fn regions(desk: &Desk, area: Rect) -> Option<Regions> {
    if area.width < SCREEN_LEAST.0 || area.height < SCREEN_LEAST.1 {
        return None;
    }
    let [body, strip, footer] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(u16::from(desk.strip().is_some())),
        Constraint::Length(1),
    ])
    .areas(area);
    let beside = (desk.sidebar && body.width >= SIDEBAR_ROOM)
        .then(|| (body.width / 4).clamp(SIDEBAR_LEAST, SIDEBAR_MOST));
    let (side, panes) = match beside {
        Some(width) => {
            let [side, panes] =
                Layout::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(body);
            (Some(side), Some(panes))
        }
        // No room for both: the sidebar alone while it has the keys.
        None if desk.focus == Focus::Sidebar => (Some(body), None),
        None => (None, Some(body)),
    };
    Some(Regions {
        side,
        panes,
        strip,
        footer,
    })
}

/// Where a frame of `area` puts the panes, as the desk is now: what the
/// next frame paints is known before it is drawn.
#[must_use]
pub fn panes_area(desk: &Desk, area: Rect) -> Option<Rect> {
    regions(desk, area)?.panes
}

pub fn draw(frame: &mut Frame, desk: &Desk, painter: &mut Painter) {
    painter.shell_sizes.clear();
    painter.readings.clear();
    painter.offered = None;
    painter.decisions.clear();
    painter.painted = crate::model::Painted::default();
    painter.panes_area = None;
    painter.patches.clear();
    let area = frame.area();
    let Some(regions) = regions(desk, area) else {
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
    };
    if let Some(side) = regions.side {
        crate::sidebar::draw(frame, desk, side);
    }
    if let Some(panes) = regions.panes {
        self::panes(frame, desk, panes, painter);
    }
    let strip_area = regions.strip;
    if let Some(trouble) = desk.strip() {
        let mut text = trouble.text.clone();
        if trouble.count > 1 {
            text = format!("{text} (×{})", trouble.count);
        }
        let tail = format!("  {} . dismiss · e all", desk.prefix_label());
        let room = usize::from(strip_area.width).saturating_sub(tail.chars().count());
        let shown = crate::wrap::head(&text, room);
        if shown == text && strip_area.height > 0 {
            painter.painted.strip = Some(trouble.text.clone());
        }
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(shown).fg(Color::Red),
                Span::raw(tail).dim(),
            ])),
            strip_area,
        );
    }
    footer(frame, desk, regions.footer);
    painter.sweep();
}

/// The panes of the active tab in `area`, or the sheet over them.
fn panes(frame: &mut Frame, desk: &Desk, area: Rect, painter: &mut Painter) {
    painter.panes_area = Some(area);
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
        Focus::Lifecycle => {
            crate::lifecycle::draw(frame, desk, area, &mut painter.painted);
            return;
        }
        _ => {}
    }
    let focused = desk.panes.tab().focused;
    let arranged = arrange(&desk.panes, area);
    if let Some((bar_area, alone)) = arranged.bar {
        tabs_bar(frame, desk, bar_area, alone);
    }
    for (pane, rect) in arranged.rects {
        painter.here = pane == focused;
        let leaf = desk.panes.leaves.get(&pane).copied().unwrap_or(Leaf::Empty);
        self::leaf(frame, desk, pane, leaf, rect, painter);
    }
    painter.here = false;
}

/// Where the active tab's panes lie in `area`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arranged {
    /// The tabs' bar, if it shows; `true`: the focused pane shows alone,
    /// the others too small.
    pub bar: Option<(Rect, bool)>,
    pub rects: Vec<(PaneId, Rect)>,
}

/// How the active tab of `panes` lies in `area`: what is drawn, and what a
/// layout not yet made would give each pane.
#[must_use]
pub fn arrange(panes: &crate::panes::Panes, area: Rect) -> Arranged {
    let tab = panes.tab();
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
    let rects = laid(area);
    if panes.tabs.len() <= 1 && !tab.zoomed && !crowded(&rects) {
        return Arranged { bar: None, rects };
    }
    let [bar_area, rest] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    let rects = laid(rest);
    let alone = crowded(&rects);
    Arranged {
        bar: Some((bar_area, alone)),
        rects: if alone { vec![(focused, rest)] } else { rects },
    }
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
/// Each tab's label in the bar, `width` wide, in order.
fn tab_labels(desk: &Desk, width: u16) -> Vec<String> {
    let room = usize::from(width) / desk.panes.tabs.len().max(1);
    desk.panes
        .tabs
        .iter()
        .enumerate()
        .map(|(at, tab)| {
            let name = crate::wrap::head(&tab_name(desk, tab), room.saturating_sub(5).max(1));
            format!(" {} {name} ", at + 1)
        })
        .collect()
}

/// The tab whose label in the bar at `bar` covers column `x`.
#[must_use]
pub fn tab_at(desk: &Desk, bar: Rect, x: u16) -> Option<usize> {
    let mut from = bar.x;
    for (at, label) in tab_labels(desk, bar.width).iter().enumerate() {
        let to = from.saturating_add(
            u16::try_from(unicode_width::UnicodeWidthStr::width(label.as_str()))
                .unwrap_or(u16::MAX),
        );
        if (from..to).contains(&x) {
            return Some(at);
        }
        from = to;
    }
    None
}

fn tabs_bar(frame: &mut Frame, desk: &Desk, area: Rect, alone: bool) {
    let mut spans = Vec::new();
    for (at, label) in tab_labels(desk, area.width).into_iter().enumerate() {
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
            None => match desk.lifecycle.coming.get(&id) {
                Some(coming) => note(
                    frame,
                    coming.failed.clone().unwrap_or_else(|| {
                        let doing = if coming.importing {
                            "Importing"
                        } else {
                            "Starting"
                        };
                        format!("{doing} {}…", coming.label)
                    }),
                ),
                None => note(
                    frame,
                    format!(
                        "This session is no longer on this host. {} x closes the pane.",
                        desk.prefix_label()
                    ),
                ),
            },
        },
        Leaf::Terminal(term) => {
            if let Some(size) = crate::terminal::pane(frame, desk, term, area, keys_here) {
                painter.shell_sizes.insert(term, size);
                // Shown, in copy mode too: what is said beside it is seen.
                painter.painted.shown.insert(term);
                // Its program's screen, not the copy mode's view of it, and
                // this attachment's: an earlier one's, shown while it comes
                // back, takes no keys.
                if let Some(shell) = desk.screens.get(&term).filter(|s| {
                    s.screen.is_some()
                        && s.drawn
                        && desk.copying.as_ref().is_none_or(|c| c.term != term)
                }) {
                    painter.painted.terms.insert(term, shell.attach);
                }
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
            } else if desk.sessions.is_empty() {
                let p = desk.prefix_label();
                let host = match desk.cannot_start() {
                    Some(why) => format!(" Sessions cannot be started now: {why}."),
                    None => String::new(),
                };
                format!(
                    "No sessions yet. {p} a starts one: an agent in a folder. {p} i imports one \
                     an agent keeps itself. {p} t starts a shell here.{host}"
                )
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
    let hits = search.hits();
    let block = Block::bordered().border_style(border(false));
    // What was searched, and why the hit chosen did not open.
    let footnote = match (&search.note, &search.unavailable) {
        (Some(note), _) => Some((note.clone(), Color::Yellow)),
        (None, Some(why)) if !wanted.is_empty() => Some((
            format!("Only what this desk has read: {why}"),
            Color::DarkGray,
        )),
        _ => None,
    };
    let block = match footnote {
        Some((text, colour)) => block.title_bottom(Line::from(format!(" {text} ")).fg(colour)),
        None => block,
    };
    if hits.is_empty() {
        let text = match (wanted.is_empty(), search.waiting()) {
            (true, _) => "",
            (false, true) => "Searching…",
            (false, false) => "Nothing found.",
        };
        frame.render_widget(Paragraph::new(text).dim().block(block), hits_area);
        return;
    }
    let room = usize::from(hits_area.width.saturating_sub(5));
    let items: Vec<ListItem> = hits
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
            ListItem::new(vec![
                Line::from(crate::wrap::tail(&title, room)).bold(),
                Line::from(marked(&around(&snippet, wanted, room), wanted)),
            ])
        })
        .collect();
    let title = if search.waiting() {
        format!(" {} found · searching the index… ", hits.len())
    } else {
        format!(" {} found ", hits.len())
    };
    let list = List::new(items)
        .block(block.title(title))
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol(Line::from("▌").fg(Color::Cyan));
    let mut state = ListState::default().with_selected(Some(search.cursor));
    frame.render_stateful_widget(list, hits_area, &mut state);
}

/// `text` in `room` cells, around its first match of `wanted`, so the
/// match shows; from its start when there is none.
fn around(text: &str, wanted: &str, room: usize) -> String {
    use unicode_width::UnicodeWidthStr as _;
    if text.width() <= room {
        return text.to_owned();
    }
    let Some((start, _)) = text::find_folded(text, wanted, 0) else {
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
    while let Some((start, end)) = text::find_folded(text, wanted, at) {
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
    // What may not have arrived waits apart, with its keys, and what it
    // risks, which shows whatever else is cut: first in the editor's
    // title; compact, before its marker, in at most half the row.
    let uncertain = uncertain_shown(tab, area.width, compact, painter);
    // Compact, what may not have arrived comes before the marker.
    let before = match (&uncertain, compact) {
        (Some((said, _)), true) => said.width() + 1,
        _ => 0,
    };
    // The editor's own cells: inside its borders, or after its marker.
    let inner_width = area
        .width
        .saturating_sub(2 + u16::try_from(before).unwrap_or(u16::MAX))
        .max(1);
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
    // What the decision showed is settled once nothing more is drawn over
    // it.
    let shown = asking.and_then(|asked| decision(frame, desk, tab, asked, asking_area, painter));
    let mut over = None;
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
    let hint = input_hint(tab);
    let keeping = tab
        .committing_since()
        .is_some_and(|since| desk.now.0 >= since.0 + crate::model::COMMIT_QUIET);
    let hint = match tab.sending() {
        _ if keeping => format!("{hint}· keeping a copy… Esc takes it back "),
        0 => hint,
        1 => format!("{hint}· sending… "),
        n => format!("{hint}· sending {n}… "),
    };
    let hint = match &uncertain {
        Some((said, _)) => format!(" {said} ·{hint}"),
        None => hint,
    };
    let focused = desk.focus == Focus::Input && painter.here;
    if compact {
        // One row after a marker, in the editor's colour when it has the
        // keys.
        let mut row = vec![Span::styled("› ", border(focused))];
        // No title to say it in: what may not have arrived comes first.
        if let Some((said, _)) = &uncertain {
            row.insert(
                0,
                Span::styled(format!("{said} "), Style::new().fg(Color::Yellow)),
            );
        }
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
    if input_area.height > 0 && input_area.width > 0 {
        painter.painted.editors.insert(tab.origin.session);
    }
    if focused {
        // At the end of a full row the cursor sits on its last cell.
        let column = input.cursor.1.min(usize::from(inner_width) - 1);
        // Past the border, or past the marker.
        let x = input_area.x
            + if compact { 2 } else { 1 }
            + u16::try_from(before + column).unwrap_or(0);
        let y =
            input_area.y + u16::from(!compact) + u16::try_from(input.cursor.0 - first).unwrap_or(0);
        over = cursor_and_picker(frame, desk, tab, Position::new(x, y), area, painter);
    }
    if let Some(shown) = shown {
        settle_decision(shown, over, painter);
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

/// The editor's cursor at `at`, and the picker above it, if it is for
/// `tab`: where it was drawn.
fn cursor_and_picker(
    frame: &mut Frame,
    desk: &Desk,
    tab: &Conversation,
    at: Position,
    area: Rect,
    painter: &mut Painter,
) -> Option<Rect> {
    frame.set_cursor_position(at);
    let picker = desk
        .picker
        .as_ref()
        .filter(|p| p.session == tab.origin.session)?;
    let (pick, drawn) = self::picker(frame, picker, at, area);
    painter.painted.pick = pick;
    Some(drawn)
}

/// The most rows of files the picker shows at once.
const PICKER_ROWS: usize = 8;

/// The `@` picker: a bordered popup just above the cursor (below it when
/// there is no room above), within `bounds`. The file under the cursor,
/// if it answers what is typed and showed on its row.
fn picker(
    frame: &mut Frame,
    picker: &Picker,
    cursor: Position,
    bounds: Rect,
) -> (Option<crate::model::PickPainted>, Rect) {
    let waiting = picker.answered != Some(picker.asked);
    // The rows it has inside its borders, and of them those for files: it
    // scrolls by what shows, so the file under the cursor does. The note
    // that not every folder is listed takes a row only if one is left.
    let inner = usize::from(bounds.height.saturating_sub(2));
    let rows = PICKER_ROWS
        .min(inner.saturating_sub(usize::from(!picker.complete)))
        .max(inner.min(1));
    let mut lines: Vec<Line> = Vec::new();
    let first = (picker.cursor + 1).saturating_sub(rows);
    for (i, hit) in picker.hits.iter().enumerate().skip(first).take(rows) {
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
    if !picker.complete && lines.len() < inner {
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
    // Clamped before it is placed, so it is placed as it shows.
    let height = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(bounds.height);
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
    let area = Rect::new(x, y, width, height);
    let row = picker.cursor - first;
    let shows = (!waiting && row < usize::from(area.height.saturating_sub(2)))
        .then(|| picker.hits.get(picker.cursor))
        .flatten()
        .map(|hit| crate::model::PickPainted {
            session: picker.session,
            asked: picker.asked,
            root: hit.root,
            path: hit.path.clone(),
        });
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
    (shows, area)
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
/// it fits, else a box that scrolls on its own and follows the cursor when
/// it moves. Only the focused pane offers it to the keys.
fn decision(
    frame: &mut Frame,
    desk: &Desk,
    tab: &Conversation,
    asked: Asked,
    area: Rect,
    painter: &mut Painter,
) -> Option<DecisionShown> {
    let approval = tab.asking()?;
    let rows = usize::from(area.height.saturating_sub(2));
    let count = asked.lines.len();
    let (start, end) = asked
        .options
        .get(tab.choosing.option)
        .copied()
        .unwrap_or((count, count));
    let mut laid = if tab.choosing.view.laid == asked.laid {
        tab.choosing.view
    } else {
        crate::model::DecisionBox {
            laid: asked.laid,
            ..crate::model::DecisionBox::default()
        }
    };
    laid.rows = rows;
    if tab.choosing.moved {
        // The option under the cursor comes into view, from its first line
        // when it is taller than the box.
        if start < laid.top || end - start > rows {
            laid.top = start;
        } else if end > laid.top + rows {
            laid.top = end - rows;
        }
    }
    laid.top = laid.top.min(count.saturating_sub(rows));
    let head = asked.options.first().map_or(count, |(first, _)| *first);
    let tall = end - start > rows;
    let showing = start < laid.top + rows && end > laid.top;
    let whole = count <= rows;
    // Every line drawn whole in the box: one cut short is not read.
    let room = usize::from(area.width.saturating_sub(2));
    let fits = asked.lines.iter().all(|line| line.width() <= room);
    let mut shown = DecisionShown {
        fits,
        scoped: false,
        session: tab.origin.session,
        offered: painter.here.then(|| crate::model::Offered {
            session: tab.origin.session,
            request: approval.request_id,
            fence: approval.fence_epoch,
            whole,
            option: approval
                .context
                .options
                .get(tab.choosing.option)
                .map(|o| o.id.clone()),
            seen: false,
        }),
        laid,
        count,
        head,
        option: (start, end),
        area,
    };
    let focused = desk.focus == Focus::Decision && painter.here;
    let title = match tab.asking_place() {
        Some((at, count)) if count > 1 => format!(" Decision {at} of {count} · ←→ "),
        _ => " Decision needed ".to_owned(),
    };
    let lines: Vec<Line> = asked
        .lines
        .into_iter()
        .enumerate()
        .skip(laid.top)
        .take(rows)
        .map(|(i, line)| {
            if focused && (start..end).contains(&i) {
                line.patch_style(Style::new().add_modifier(Modifier::REVERSED))
            } else {
                line
            }
        })
        .collect();
    // A tall option, which never shows whole: what it does takes the
    // title, its number and scope first, so a narrow box keeps them, its
    // first line showing or not (its scope may wrap out of sight).
    let pinned = approval
        .context
        .options
        .get(tab.choosing.option)
        .filter(|_| tall && showing)
        .map(|option| pinned_scope(tab.choosing.option, option, room));
    shown.scoped = pinned.as_ref().is_some_and(|(whole, _)| *whole);
    let pinned = pinned.map(|(_, line)| line);
    let mut block = Block::bordered()
        .title(pinned.unwrap_or_else(|| Line::from(title)))
        .border_style(Style::new().fg(Color::Yellow));
    if !whole {
        let below = count.saturating_sub(laid.top + rows);
        let more = match (laid.top > 0, below > 0) {
            (true, true) => " ↑ more ↓ · PgUp PgDn ",
            (false, true) => " more ↓ · PgDn ",
            (true, false) => " ↑ more · PgUp ",
            (false, false) => "",
        };
        block = block.title_bottom(Line::from(more).right_aligned());
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
    (rows > 0).then_some(shown)
}

/// The title of tall option `at`, in `room` cells: its number, scope and
/// words; and whether its number and scope show whole.
fn pinned_scope(
    at: usize,
    option: &core_schema::event::ApprovalOption,
    room: usize,
) -> (bool, Line<'static>) {
    let scope = format!(" ▸ {} · {} ", at + 1, kind(&option.kind));
    let text = format!("{scope}· {} ", option.label);
    (
        scope.width() <= room,
        Line::from(crate::wrap::head(&text, room)).reversed(),
    )
}

/// A decision as drawn, before what is drawn over it is known.
struct DecisionShown {
    session: core_schema::ids::SessionId,
    /// Every line fits the box: none is cut short.
    fits: bool,
    /// The option under the cursor, tall, has its number and scope whole
    /// in the title.
    scoped: bool,
    /// What the focused pane offers the keys, its `seen` not yet settled.
    offered: Option<crate::model::Offered>,
    laid: crate::model::DecisionBox,
    /// Its lines, and those before its first option.
    count: usize,
    head: usize,
    /// The lines of the option under the cursor.
    option: (usize, usize),
    /// Its box, borders included.
    area: Rect,
}

/// A decision drawn, with `over` drawn on it since: only what is left to
/// see counts. Lines are read without a gap from the first, never across
/// a covered row; the option under the cursor is seen only with every row
/// of it shown uncovered (its first line, or, taller than the box, read
/// to its last and showing still, its number and scope pinned in the
/// title); its numbers decide only with nothing of it covered.
fn settle_decision(shown: DecisionShown, over: Option<Rect>, painter: &mut Painter) {
    let DecisionShown {
        fits,
        scoped,
        session,
        offered,
        mut laid,
        count,
        head,
        option: (start, end),
        area,
    } = shown;
    let (top, rows) = (laid.top, laid.rows);
    // The box's row `y` has a cell covered.
    let covered_row = |y: u16| {
        over.is_some_and(|o| {
            let row = Rect::new(area.x, y, area.width, 1);
            !o.intersection(row).is_empty()
        })
    };
    // Line `i` shows, uncovered.
    let clear = |i: usize| {
        i >= top
            && i < top + rows
            && !covered_row(area.y + 1 + u16::try_from(i - top).unwrap_or(u16::MAX))
    };
    if top <= laid.covered {
        let upto = (top..(top + rows).min(count))
            .find(|i| !clear(*i))
            .unwrap_or((top + rows).min(count));
        laid.covered = laid.covered.max(upto);
    }
    let on_screen = start >= top && end <= top + rows && (start..end).all(clear);
    let tall = end - start > rows;
    let part_clear = (start.max(top)..end.min(top + rows)).all(clear);
    let pinned = scoped && !covered_row(area.y);
    let showing = start < top + rows && end > top;
    let seen = fits
        && laid.covered >= head
        && (on_screen || (tall && showing && part_clear && pinned && laid.covered >= end));
    painter.decisions.insert(session, laid);
    // Only the focused pane's offers; another leaves it as it is.
    if let Some(o) = offered {
        painter.offered = Some(crate::model::Offered {
            seen,
            whole: o.whole && fits && over.is_none_or(|o| o.intersection(area).is_empty()),
            ..o
        });
    }
}

/// A decision laid out: its lines, the lines of each option (from, to),
/// and what it was laid out from.
struct Asked {
    lines: Vec<Line<'static>>,
    options: Vec<(usize, usize)>,
    /// What it asks and the width, but not its countdown: the same while
    /// only the time left changes.
    laid: u64,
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
        &[Span::styled(context.title.clone(), Style::new().bold())],
        width,
    );
    if let Some(command) = &context.command {
        lines.extend(wrap(
            &[Span::styled(
                format!("$ {}", command.command),
                Style::new().fg(Color::Yellow),
            )],
            width,
        ));
        lines.extend(wrap(
            &[Span::raw(format!("in {}", command.cwd)).dim()],
            width,
        ));
    }
    if let Some(summary) = &context.summary {
        lines.extend(wrap(&[Span::raw(summary.clone())], width));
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
        let from = lines.len();
        let number = if i < 9 {
            format!(" {} ", i + 1)
        } else {
            "   ".to_owned()
        };
        // Wrapped whole: what it allows is never cut off.
        lines.extend(wrap(
            &[
                Span::styled(number, Style::new().fg(Color::Black).bg(Color::Yellow)),
                Span::raw(format!(" {}", option.label)),
                Span::raw(format!("  {}", kind(&option.kind))).dim(),
            ],
            width,
        ));
        options.push((from, lines.len()));
    }
    let laid = {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::hash::DefaultHasher::new();
        (approval.request_id, approval.fence_epoch, width).hash(&mut hasher);
        (&context.title, &context.summary).hash(&mut hasher);
        if let Some(command) = &context.command {
            (&command.command, &command.cwd).hash(&mut hasher);
        }
        for option in &context.options {
            (&option.id, &option.label, kind(&option.kind)).hash(&mut hasher);
        }
        hasher.finish()
    };
    Asked {
        lines,
        options,
        laid,
    }
}

/// A conversation's pieces as the view lays them out: its items that
/// show, then the prompts queued.
struct Pieces<'a> {
    painter: &'a mut Painter,
    tab: &'a Conversation,
    width: u16,
    /// The timeline's index of each item that shows.
    items: Vec<usize>,
    queued: Vec<Line<'static>>,
}

impl Pieces<'_> {
    fn gap(&self, i: usize) -> usize {
        usize::from(i + 1 < crate::reading::Pieces::count(self))
    }

    /// Piece `i`'s lines, never none, the gap after it left out.
    fn lines(&mut self, i: usize) -> Vec<Line<'static>> {
        match self.items.get(i) {
            Some(&at) => {
                let item = &self.tab.view.timeline[at];
                let lines = self.painter.item(self.tab, item, self.width);
                if lines.is_empty() {
                    vec![Line::from("·").dim()]
                } else {
                    lines.to_vec()
                }
            }
            None => self.queued.clone(),
        }
    }
}

impl crate::reading::Pieces for Pieces<'_> {
    fn count(&self) -> usize {
        self.items.len() + usize::from(!self.queued.is_empty())
    }

    fn key(&self, i: usize) -> Option<EventKey> {
        self.items
            .get(i)
            .map(|&at| self.tab.view.timeline[at].key())
    }

    fn is(&self, i: usize, key: &EventKey) -> bool {
        self.items
            .get(i)
            .is_some_and(|&at| text::is(&self.tab.view.timeline[at], key))
    }

    fn rows(&mut self, i: usize) -> usize {
        let lines = match self.items.get(i) {
            Some(&at) => {
                let item = &self.tab.view.timeline[at];
                self.painter.item(self.tab, item, self.width).len().max(1)
            }
            None => self.queued.len(),
        };
        lines + self.gap(i)
    }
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
    let height = usize::from(inner.height);
    let mut queued = Vec::new();
    for prompt in &tab.view.queued_prompts {
        let text: String = prompt
            .content
            .iter()
            .map(|b| text::block(&b.content))
            .collect::<Vec<_>>()
            .join(" ");
        for line in wrap(&[Span::raw(format!("queued: {text}"))], width) {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(line.spans);
            queued.push(Line::from(spans).dim());
        }
    }
    let items: Vec<usize> = (0..tab.view.timeline.len())
        .filter(|&i| text::shows(&tab.view.timeline[i]))
        .collect();
    let mut pieces = Pieces {
        painter,
        tab,
        width,
        items,
        queued,
    };
    let mut settled = crate::reading::settle(&tab.reading, &mut pieces, height);
    if tab.reading.following() && !settled.reading.following() {
        // Counted from now: items, not what is queued.
        settled.reading.seen = pieces.items.len();
    }
    // The cursor's piece: the item named, else the newest.
    let current = settled
        .reading
        .cursor
        .as_ref()
        .and_then(|key| {
            (0..pieces.items.len())
                .rev()
                .find(|&i| crate::reading::Pieces::is(&pieces, i, key))
        })
        .or_else(|| pieces.items.len().checked_sub(1));
    // Only the rows shown, from the top settled.
    let mut shown: Vec<Line> = Vec::with_capacity(height);
    let (first, skip) = settled.at;
    let total = crate::reading::Pieces::count(&pieces);
    for i in first..total {
        if shown.len() >= height {
            break;
        }
        let marked = focused && Some(i) == current;
        let mut lines: Vec<Line> = pieces
            .lines(i)
            .into_iter()
            .map(|line| {
                let mut spans = vec![if marked {
                    Span::styled("▌ ", Style::new().fg(Color::Cyan))
                } else {
                    Span::raw("  ")
                }];
                spans.extend(line.spans.iter().cloned());
                Line::from(spans).style(line.style)
            })
            .collect();
        if pieces.gap(i) == 1 {
            lines.push(Line::default());
        }
        let from = if i == first { skip } else { 0 };
        shown.extend(lines.into_iter().skip(from).take(height - shown.len()));
    }
    let unread = pieces.items.len().saturating_sub(settled.reading.seen);
    if !settled.reading.following() && !compact {
        let note = if unread > 0 {
            format!(" {unread} new · End to follow ")
        } else {
            " End to follow ".to_owned()
        };
        block = block.title_bottom(Line::from(note).right_aligned().dim());
    }
    // Keys here review: they move, fold and copy, and type nothing.
    if focused && !compact {
        let next = if tab.asking().is_some() {
            "decision"
        } else {
            "editor"
        };
        block = block.title(Line::from(vec![
            Span::styled(" Review ", Style::new().fg(Color::Black).bg(Color::Cyan)),
            Span::raw(format!(" Tab to the {next} ")).dim(),
        ]));
    }
    painter.readings.insert(tab.origin.session, settled.reading);
    frame.render_widget(block, area);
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
                                    &[Span::styled(line.to_owned(), Style::new().dim().italic())],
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
                            lines.extend(wrap(&spans, width));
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
                        &[Span::styled(format!("{mark}{}", entry.content), style)],
                        width,
                    )
                })
                .collect(),
            PlanBody::Markdown { text, .. } => text
                .lines()
                .flat_map(|line| wrap(&[Span::raw(line.to_owned())], width))
                .collect(),
            PlanBody::Removed => Vec::new(),
        },
        Event::ApprovalRequested(request) => wrap(
            &[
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
                &[Span::styled(
                    text::copy(&TimelineItem::Event(event.clone())),
                    Style::new().fg(color),
                )],
                width,
            )
        }
        Event::CompactionUpsert(_) => vec![Line::from("⋯ the conversation was compacted").dim()],
        Event::SubagentUpdate(sub) => wrap(
            &[Span::raw(format!("↳ {}", sub.title.as_deref().unwrap_or("subagent"))).dim()],
            width,
        ),
        Event::BlobRef(blob) => {
            vec![Line::from(format!("▣ {} ({} bytes)", blob.mime, blob.size)).dim()]
        }
        Event::TurnEnded {
            stop, elapsed_ms, ..
        } => turn_ended(stop.as_ref(), *elapsed_ms, width),
        Event::MessageUpsert(_)
        | Event::StateUpdate(_)
        | Event::TurnStarted { .. }
        | Event::PromptQueued(_)
        | Event::PromptDropped(_) => Vec::new(),
    }
}

/// How a turn ended, and how long it took when that is known: nothing
/// for one that ended as asked with no time to say.
fn turn_ended(
    stop: Option<&StopReason>,
    elapsed_ms: Option<u64>,
    width: u16,
) -> Vec<Line<'static>> {
    let took = elapsed_ms.map(|ms| {
        let s = ms / 1000;
        if s >= 60 {
            format!("{}m {}s", s / 60, s % 60)
        } else {
            format!("{}.{}s", s, (ms % 1000) / 100)
        }
    });
    let (said, colour) = match stop {
        None | Some(StopReason::EndTurn) => (None, Color::DarkGray),
        Some(StopReason::Cancelled) => (Some("stopped".to_owned()), Color::Yellow),
        Some(StopReason::MaxTokens) => {
            (Some("cut off at the token limit".to_owned()), Color::Yellow)
        }
        Some(StopReason::MaxTurnRequests) => (
            Some("cut off at the request limit".to_owned()),
            Color::Yellow,
        ),
        Some(StopReason::Refusal) => (Some("refused".to_owned()), Color::Yellow),
        Some(StopReason::Error(why)) => (
            Some(
                why.as_deref()
                    .map_or_else(|| "failed".to_owned(), |w| format!("failed: {w}")),
            ),
            Color::Red,
        ),
        Some(StopReason::Other(why)) => (Some(format!("ended: {why}")), Color::Yellow),
    };
    let text = match (said, took) {
        (None, None) => return Vec::new(),
        (None, Some(took)) => format!("─ done in {took}"),
        (Some(said), None) => format!("─ {said}"),
        (Some(said), Some(took)) => format!("─ {said} after {took}"),
    };
    wrap(&[Span::styled(text, Style::new().fg(colour))], width)
}

fn tool_call(
    call: &core_schema::event::ToolCallUpsert,
    tab: &Conversation,
    width: u16,
    highlighter: &mut Highlighter,
) -> Vec<Line<'static>> {
    let color = status_color(&call.status);
    let mut lines = wrap(
        &[
            Span::styled("⏺ ", Style::new().fg(color)),
            Span::styled(call.title.clone(), Style::new().bold()),
            Span::raw(format!("  {}", text::status(&call.status))).fg(color),
        ],
        width,
    );
    if !tab.is_unfolded(&Fold::Tool(call.id.clone())) {
        let more = call.content.len()
            + usize::from(call.raw_output.is_some())
            + usize::from(call.raw_input.is_some());
        if more > 0 {
            lines.push(Line::from("  ⎿ Enter shows it all").dim());
        }
        return lines;
    }
    if let Some(input) = &call.raw_input {
        for line in input.lines() {
            lines.extend(wrap(&[Span::raw(format!("  {line}")).dim()], width));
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
                    lines.extend(wrap(&[Span::raw(format!("  {line}"))], width));
                }
            }
            ToolContent::Terminal(term) => {
                lines.push(Line::from(format!("  ⎿ terminal {}", term.0)).dim());
            }
            ToolContent::Session(session) => {
                lines.push(Line::from(format!("  ⎿ subagent {}", session.0)).dim());
            }
        }
    }
    if let Some(output) = &call.raw_output {
        for line in output.lines() {
            lines.extend(wrap(&[Span::raw(format!("  {line}")).dim()], width));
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
        &[Span::styled(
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
        lines.extend(wrap(&[Span::raw(format!("  {line}"))], width));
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

/// The note as `room` cells show it: a saved file's path cut in its
/// middle, what comes around it kept as room allows; any other cut at the
/// end.
fn note_text(desk: &Desk, note: &str, room: usize) -> String {
    match desk.note_path.as_ref().filter(|(said, _)| said == note) {
        Some((_, at)) if note.width() > room => {
            let (before, path, after) = (&note[..at.start], &note[at.clone()], &note[at.end..]);
            let around = before.width() + after.width();
            if around + 12 <= room {
                format!(
                    "{before}{}{after}",
                    crate::wrap::middle(path, room - around)
                )
            } else {
                crate::wrap::middle(&format!("{before}{path}"), room)
            }
        }
        _ => crate::wrap::head(note, room),
    }
}

fn footer(frame: &mut Frame, desk: &Desk, area: Rect) {
    let prefix = desk.prefix_label();
    // What the last key did, until the next.
    if let Some(note) = &desk.note
        && !desk.prefixed
    {
        let text = note_text(desk, note, usize::from(area.width));
        frame.render_widget(Paragraph::new(text).fg(Color::Cyan), area);
        return;
    }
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
            pair("End", "newest"),
            pair("Enter", "fold"),
            pair("y", "copy"),
            pair("Y", "copy all"),
            pair("w", "save"),
            pair(
                "Tab",
                if desk.conversation().and_then(Conversation::asking).is_some() {
                    "decision"
                } else {
                    "editor"
                },
            ),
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
        Focus::Copy => vec![
            pair("hjkl wbe", "move"),
            pair("^U/^D", "scroll"),
            pair("v/V/^V", "select"),
            pair("/ ? n N", "find"),
            pair("o/Y", "open/copy link"),
            pair("y", "copy"),
            pair("Enter", "copy and leave"),
            pair("q", "back to live"),
        ],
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
        Focus::Lifecycle => crate::lifecycle::hints(desk),
    };
    more_hints(desk, &prefix, &mut hints);
    fit(frame, area, &hints, Style::new());
}

/// What the footer says of the desk whatever has the keys: a running
/// agent, decisions waiting, troubles unseen, the mouse off, and last,
/// always, where every command is.
fn more_hints(desk: &Desk, prefix: &str, hints: &mut Vec<(String, String)>) {
    let pair = |keys: &str, what: &str| (keys.to_owned(), what.to_owned());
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
    // Said first while it lasts: the desk takes no mouse.
    if !desk.mouse {
        hints.insert(0, pair(&format!("{prefix} m"), "mouse off"));
    }
    // Always last, always shown: where every command is.
    hints.push(pair(&format!("{prefix} ?"), "commands"));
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
pub fn wrap(spans: &[Span<'_>], width: u16) -> Vec<Line<'static>> {
    crate::wrap::words(spans, usize::from(width))
        .into_iter()
        .map(Line::from)
        .collect()
}

/// What the editor of `tab` does now, as its title says.
fn input_hint(tab: &Conversation) -> String {
    match (tab.gone, tab.worker, tab.running()) {
        (true, ..) => " Deleted elsewhere · Enter copies this text ".to_owned(),
        (false, Worker::Stopped, _) if tab.interrupted() => {
            " No worker runs this session; its last turn was interrupted ".to_owned()
        }
        (false, Worker::Stopped, _) => " No worker runs this session ".to_owned(),
        (false, _, Some(_)) => " Steer the running turn · Alt+Enter queues ".to_owned(),
        (false, _, None) => " Prompt ".to_owned(),
    }
}

/// What may not have arrived for `tab`, said in what room a pane `width`
/// wide leaves it, and painted as shown.
fn uncertain_shown(
    tab: &Conversation,
    width: u16,
    compact: bool,
    painter: &mut Painter,
) -> Option<(String, bool)> {
    let room = if compact {
        usize::from(width / 2).saturating_sub(1)
    } else {
        usize::from(width.saturating_sub(4))
    };
    let uncertain = uncertain_said(tab.uncertain(), room);
    if let (Some(first), Some((_, shown))) = (tab.uncertain().first(), &uncertain) {
        painter
            .painted
            .uncertain
            .insert(tab.origin.session, (first.id, *shown));
    }
    uncertain
}

/// What may not have arrived, the first of it, said in at most `room`
/// cells: its snippet shortened, then its keys left out, before what it
/// is and risks (a steer may arrive twice) is cut. Whether all it risks
/// fits.
fn uncertain_said(uncertain: &[crate::kept::Submission], room: usize) -> Option<(String, bool)> {
    let first = uncertain.first()?;
    let (kind, risk) = match first.sent {
        crate::kept::Sent::Prompt(_) => ("prompt", ""),
        crate::kept::Sent::Steer(_) => ("steer", " · may arrive twice"),
    };
    let more = match uncertain.len() {
        1 => String::new(),
        n => format!(" (+{})", n - 1),
    };
    let text = &first.draft.text;
    let line = text.lines().next().unwrap_or("");
    let fits = |said: &String| said.width() <= room;
    for cells in (1..=UNCERTAIN_SNIPPET).rev() {
        let mut snippet = crate::wrap::head(line, cells);
        if line.len() < text.len() && !snippet.ends_with('…') {
            snippet.push('…');
        }
        let said =
            format!("maybe not sent: “{snippet}” {kind}{risk}{more} · Alt+R again · Alt+X back");
        if fits(&said) {
            return Some((said, true));
        }
    }
    for said in [
        format!("maybe not sent: {kind}{risk}{more} · Alt+R again · Alt+X back"),
        format!("maybe not sent: {kind}{risk}{more}"),
        format!("{kind}{risk}{more}"),
    ] {
        if fits(&said) {
            return Some((said, true));
        }
    }
    Some((
        crate::wrap::head(&format!("{kind}{risk}"), room),
        risk.is_empty(),
    ))
}

/// How much of what may not have arrived is shown.
const UNCERTAIN_SNIPPET: usize = 24;

#[cfg(test)]
mod tests {
    use super::*;

    /// A decision box of two lines, its option the second, shown whole.
    fn shown(fits: bool) -> DecisionShown {
        let session = core_schema::ids::SessionId([1; 16]);
        DecisionShown {
            fits,
            scoped: false,
            session,
            offered: Some(crate::model::Offered {
                session,
                request: core_schema::ids::RequestId([7; 16]),
                fence: core_schema::ids::FenceEpoch(1),
                whole: true,
                option: Some("allow".to_owned()),
                seen: false,
            }),
            laid: crate::model::DecisionBox {
                top: 0,
                covered: 0,
                rows: 2,
                laid: 1,
            },
            count: 2,
            head: 1,
            option: (1, 2),
            area: Rect::new(0, 10, 20, 4),
        }
    }

    fn offered(painter: &Painter) -> (bool, bool) {
        let o = painter.offered.as_ref().unwrap();
        (o.seen, o.whole)
    }

    /// Shown whole and uncovered, it is read and offered; a line cut short
    /// or a row covered, by a cell even, it is neither.
    #[test]
    fn a_decision_is_offered_only_as_it_shows() {
        let mut painter = Painter::default();
        settle_decision(shown(true), None, &mut painter);
        assert_eq!(offered(&painter), (true, true));

        let mut painter = Painter::default();
        settle_decision(shown(false), None, &mut painter);
        assert_eq!(offered(&painter), (false, false));

        // Its option's row, by one cell: read up to it, not through it.
        let mut painter = Painter::default();
        settle_decision(shown(true), Some(Rect::new(19, 12, 5, 1)), &mut painter);
        assert_eq!(offered(&painter), (false, false));
        assert_eq!(
            painter.decisions[&core_schema::ids::SessionId([1; 16])].covered,
            1
        );

        // Only its border: read, but not all of it shows at once.
        let mut painter = Painter::default();
        settle_decision(shown(true), Some(Rect::new(0, 13, 5, 1)), &mut painter);
        assert_eq!(offered(&painter), (true, false));
    }
}
