//! What a session changed, beside its session list (design §6, G-2): its
//! files with their counts, and the patch of the one under the cursor.
//! The desktop runs on the host, so it reads them from the repository
//! itself: the workspace from its base to what it holds now, or a landed
//! session's repository to the landed commit. One listing is of one state
//! of the files; `r` takes a new one.

use core_schema::collab::{ChangeKind, ChangesSource, FileChange, NoChanges};
use core_schema::event::{StateField, StateKey};
use core_schema::ids::SessionId;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize as _};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};

use crate::highlight::Highlighter;
use crate::layout::Split;
use crate::model::{Desk, Effect, Focus};
use crate::panes::Leaf;
use crate::troubles::Scope;
use crate::view::border;

/// How far a patch scrolls with one page key.
const PAGE: u16 = 12;

/// A session's changes, while they are shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    pub session: SessionId,
    pub source: ChangesSource,
    /// Which listing the answers are for; older ones are dropped.
    pub asked: u64,
    pub listing: Listing,
    pub cursor: usize,
    /// The patch of the file under the cursor.
    pub patch: Option<Shown>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    Asking,
    /// The files as of `at`.
    Listed {
        at: String,
        files: Vec<FileChange>,
    },
    Failed(String),
}

/// One file's patch, as far as it has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub path: String,
    pub asked: u64,
    /// Its text and whether it was cut, once read; why not, if it could
    /// not be.
    pub text: Option<Result<(String, bool), String>>,
    pub scroll: u16,
}

impl Desk {
    /// Shows the focused session's changes in a pane beside it, or where
    /// they already show, if it has any to read.
    pub(crate) fn open_changes(&mut self) -> Vec<Effect> {
        let Some(tab) = self.selected().and_then(|id| self.sessions.get(&id)) else {
            return Vec::new();
        };
        let closed = match tab.view.state.get(&StateKey::Closed) {
            Some(StateField::Closed(closed)) => Some(closed),
            _ => None,
        };
        let session = tab.origin.session;
        match tab.origin.workspace.changes_source(closed) {
            Ok(source) => {
                let leaf = Leaf::Changes(session);
                let shown = self.panes.find(leaf).is_some();
                if !shown {
                    self.panes.split(Split::Columns);
                    self.changes.insert(
                        session,
                        Changes {
                            session,
                            source,
                            asked: 0,
                            listing: Listing::Asking,
                            cursor: 0,
                            patch: None,
                        },
                    );
                }
                self.panes.show(leaf);
                self.focus = Focus::Changes;
                if shown {
                    Vec::new()
                } else {
                    self.list_changes(session)
                }
            }
            Err(NoChanges::NotARepository) => {
                self.trouble_in(
                    Scope::Session(session),
                    "This session works in no repository: it has no changes to show.".to_owned(),
                );
                Vec::new()
            }
            Err(NoChanges::Discarded) => {
                self.trouble_in(
                    Scope::Session(session),
                    "This session's worktree was discarded, and its changes with it.".to_owned(),
                );
                Vec::new()
            }
        }
    }

    /// Lists the changes as they are now.
    fn list_changes(&mut self, session: SessionId) -> Vec<Effect> {
        self.asked += 1;
        let asked = self.asked;
        let Some(changes) = self.changes.get_mut(&session) else {
            return Vec::new();
        };
        changes.asked = asked;
        if let Listing::Failed(_) = changes.listing {
            changes.listing = Listing::Asking;
        }
        vec![Effect::ListChanges {
            asked,
            source: changes.source.clone(),
        }]
    }

    /// A listing came: the files as of `at`, or why there are none.
    pub fn listed(
        &mut self,
        asked: u64,
        listed: Result<(String, Vec<FileChange>), String>,
    ) -> Vec<Effect> {
        let Some(changes) = self.changes.values_mut().find(|c| c.asked == asked) else {
            return Vec::new();
        };
        let session = changes.session;
        // The cursor stays on the file it was on, if it is still there.
        let on = changes.file().map(|f| f.path.clone());
        changes.listing = match listed {
            Ok((at, files)) => {
                changes.cursor = on
                    .and_then(|path| files.iter().position(|f| f.path == path))
                    .unwrap_or(0);
                Listing::Listed { at, files }
            }
            Err(why) => Listing::Failed(why),
        };
        changes.patch = None;
        self.read_patch(session)
    }

    /// Reads the patch of the file under the cursor.
    fn read_patch(&mut self, session: SessionId) -> Vec<Effect> {
        self.asked += 1;
        let asked = self.asked;
        let Some(changes) = self.changes.get_mut(&session) else {
            return Vec::new();
        };
        let Listing::Listed { at, files } = &changes.listing else {
            return Vec::new();
        };
        let Some(file) = files.get(changes.cursor) else {
            changes.patch = None;
            return Vec::new();
        };
        changes.patch = Some(Shown {
            path: file.path.clone(),
            asked,
            text: None,
            scroll: 0,
        });
        vec![Effect::ReadPatch {
            asked,
            source: changes.source.clone(),
            at: at.clone(),
            path: file.path.clone(),
            from: file.from.clone(),
        }]
    }

    /// A patch came, or why it could not be read.
    pub fn patched(&mut self, asked: u64, patch: Result<(String, bool), String>) {
        if let Some(shown) = self
            .changes
            .values_mut()
            .filter_map(|c| c.patch.as_mut())
            .find(|p| p.asked == asked)
        {
            shown.text = Some(patch);
        }
    }

    pub(crate) fn changes_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(session) = self.selected() else {
            return Vec::new();
        };
        let Some(changes) = self.changes.get_mut(&session) else {
            return Vec::new();
        };
        let files = match &changes.listing {
            Listing::Listed { files, .. } => files.len(),
            _ => 0,
        };
        // Down no further than its last line; the view keeps the last
        // screenful in sight.
        let scroll = |changes: &mut Changes, down: bool| {
            if let Some(Shown {
                text: Some(Ok((text, _))),
                scroll,
                ..
            }) = &mut changes.patch
            {
                let last = u16::try_from(text.lines().count()).unwrap_or(u16::MAX);
                *scroll = if down {
                    scroll.saturating_add(PAGE).min(last)
                } else {
                    scroll.saturating_sub(PAGE)
                };
            }
        };
        match key.code {
            KeyCode::Char('q') if ctrl => self.leave(),
            // The pane closes; its session stays where it shows.
            KeyCode::Esc => {
                self.panes.close();
                self.keys_to_pane();
            }
            KeyCode::Up | KeyCode::Char('k') if changes.cursor > 0 => {
                changes.cursor -= 1;
                return self.read_patch(session);
            }
            KeyCode::Down | KeyCode::Char('j') if changes.cursor + 1 < files => {
                changes.cursor += 1;
                return self.read_patch(session);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => scroll(changes, true),
            KeyCode::Char('d') if ctrl => scroll(changes, true),
            KeyCode::PageUp => scroll(changes, false),
            KeyCode::Char('u') if ctrl => scroll(changes, false),
            KeyCode::Char('r') => return self.list_changes(session),
            _ => {}
        }
        Vec::new()
    }
}

impl Changes {
    fn file(&self) -> Option<&FileChange> {
        match &self.listing {
            Listing::Listed { files, .. } => files.get(self.cursor),
            _ => None,
        }
    }
}

/// The files on the left, the patch of the one under the cursor on the
/// right.
pub(crate) fn draw(
    frame: &mut Frame,
    changes: &Changes,
    area: Rect,
    highlighter: &mut Highlighter,
    focused: bool,
) {
    let block = Block::bordered().border_style(border(focused));
    let files = match &changes.listing {
        Listing::Asking => {
            frame.render_widget(
                Paragraph::new("Listing…")
                    .dim()
                    .block(block.title(" Changes ")),
                area,
            );
            return;
        }
        Listing::Failed(why) => {
            frame.render_widget(
                Paragraph::new(why.as_str())
                    .fg(Color::Red)
                    .block(block.title(" Changes ")),
                area,
            );
            return;
        }
        Listing::Listed { files, .. } => files,
    };
    let [header, area] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    frame.render_widget(
        Paragraph::new(Line::from(title(changes, files)).bold()),
        header,
    );
    if files.is_empty() {
        frame.render_widget(
            Paragraph::new("Nothing has changed since the session began.")
                .dim()
                .block(block),
            area,
        );
        return;
    }
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(36), Constraint::Fill(1)]).areas(area);
    let room = usize::from(left.width.saturating_sub(4));
    let items: Vec<ListItem> = files
        .iter()
        .map(|file| ListItem::new(row(file, room)))
        .collect();
    let mut state = ListState::default().with_selected(Some(changes.cursor));
    frame.render_stateful_widget(
        List::new(items)
            .block(block.title(" Files "))
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
        left,
        &mut state,
    );
    patch(frame, changes, right, highlighter);
}

/// "Changes · 12 files +340 −25 since 1a2b3c4", and that they landed.
fn title(changes: &Changes, files: &[FileChange]) -> String {
    let added: u64 = files.iter().filter_map(|f| f.lines).map(|l| l.0).sum();
    let removed: u64 = files.iter().filter_map(|f| f.lines).map(|l| l.1).sum();
    let since: String = changes.source.base.chars().take(7).collect();
    let landed = if changes.source.landed.is_some() {
        " · landed"
    } else {
        ""
    };
    format!(
        " Changes · {} files +{added} −{removed} since {since}{landed}",
        files.len()
    )
}

/// "M src/lib.rs        +12 −3", the path cut from the left to fit.
fn row(file: &FileChange, room: usize) -> Line<'static> {
    let (letter, colour) = match file.kind {
        ChangeKind::Added => ("A", Color::Green),
        ChangeKind::Modified => ("M", Color::Yellow),
        ChangeKind::Deleted => ("D", Color::Red),
        ChangeKind::Renamed => ("R", Color::Cyan),
        ChangeKind::Copied => ("C", Color::Cyan),
        ChangeKind::TypeChanged => ("T", Color::Magenta),
    };
    let counts = match file.lines {
        Some((added, removed)) => format!(" +{added} −{removed}"),
        None => " binary".to_owned(),
    };
    let path = crate::wrap::tail(&file.path, room.saturating_sub(2 + counts.chars().count()));
    let gap = room.saturating_sub(
        2 + unicode_width::UnicodeWidthStr::width(path.as_str()) + counts.chars().count(),
    );
    Line::from(vec![
        Span::raw(letter).fg(colour).bold(),
        Span::raw(" "),
        Span::raw(path),
        Span::raw(" ".repeat(gap)),
        Span::raw(counts).dim(),
    ])
}

fn patch(frame: &mut Frame, changes: &Changes, area: Rect, highlighter: &mut Highlighter) {
    let block = Block::bordered().border_style(border(false));
    let Some(shown) = &changes.patch else {
        frame.render_widget(block, area);
        return;
    };
    let block = block.title(format!(" {} ", shown.path));
    match &shown.text {
        None => frame.render_widget(Paragraph::new("Reading…").dim().block(block), area),
        Some(Err(why)) => frame.render_widget(
            Paragraph::new(why.as_str()).fg(Color::Red).block(block),
            area,
        ),
        Some(Ok((text, cut))) => {
            let width = area.width.saturating_sub(2);
            let mut lines = if text.trim().is_empty() {
                vec![
                    Line::from(
                        "No lines to show: a binary file, or only what the file is changed.",
                    )
                    .dim(),
                ]
            } else {
                crate::diff::render(text, width, highlighter)
            };
            if *cut {
                lines.push(Line::from("The rest is too long to show.").dim());
            }
            let reach = u16::try_from(lines.len())
                .unwrap_or(u16::MAX)
                .saturating_sub(area.height.saturating_sub(2));
            frame.render_widget(
                Paragraph::new(lines)
                    .block(block)
                    .scroll((shown.scroll.min(reach), 0)),
                area,
            );
        }
    }
}
