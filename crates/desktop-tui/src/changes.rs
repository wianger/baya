//! What a session changed, beside its session list (design §6, G-2): its
//! files with their counts, and the patch of the one under the cursor.
//! The desktop runs on the host, so it reads them from the repository
//! itself: the workspace from its base to what it holds now, or a landed
//! session's repository to the landed commit. One listing is of one state
//! of the files; `r` takes a new one.

use core_schema::collab::{ChangeKind, ChangesSource, Entry, FileChange, NoChanges};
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

/// Rows a page keeps of the one before it.
const OVERLAP: usize = 2;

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
    /// What it was read from is no more: discarded, or the session
    /// deleted. Nothing more is read for it.
    Gone(String),
}

/// One file's patch, as far as it has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    pub path: String,
    pub asked: u64,
    /// Its text and whether it was cut, once read; why not, if it could
    /// not be.
    pub text: Option<Result<(String, bool), String>>,
    /// The patch line at the top, and how many of its rows are above.
    /// Kept by line, so a narrower or wider pane shows the same place.
    pub top: (usize, usize),
    /// How it lay at the last frame.
    pub laid: Option<PatchLaid>,
}

/// How a patch lay when last drawn: the view knows rows, the keys ask it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatchLaid {
    /// Where each piece starts: its patch line and first row.
    pub starts: Vec<(usize, usize)>,
    pub rows: usize,
    /// The rows the pane shows.
    pub height: usize,
}

impl PatchLaid {
    /// The first row the top shows.
    #[must_use]
    pub fn row(&self, (line, within): (usize, usize)) -> usize {
        // The last piece at or before the line: it holds it, or the line
        // is gone and the place nearest it shows.
        let at = self.starts.partition_point(|&(l, _)| l <= line);
        let row = match at.checked_sub(1) {
            Some(i) => self.starts[i].1 + within,
            None => 0,
        };
        row.min(self.reach())
    }

    /// The top that shows `row`.
    #[must_use]
    pub fn top(&self, row: usize) -> (usize, usize) {
        let row = row.min(self.reach());
        let at = self.starts.partition_point(|&(_, r)| r <= row);
        match at.checked_sub(1) {
            Some(i) => (self.starts[i].0, row - self.starts[i].1),
            None => (0, row),
        }
    }

    /// The furthest row that can be at the top: the last ones fill the
    /// pane.
    #[must_use]
    pub fn reach(&self) -> usize {
        self.rows.saturating_sub(self.height)
    }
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

    /// Open changes follow their sessions: landed elsewhere, they are
    /// listed again from what landed; discarded or deleted, they say so
    /// and read nothing more. Answers asked of what was before are
    /// dropped: they were asked under another number.
    pub(crate) fn follow_changes(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        let open: Vec<SessionId> = self.changes.keys().copied().collect();
        for session in open {
            let now = match self.sessions.get(&session) {
                Some(tab) if !tab.gone => {
                    let closed = match tab.view.state.get(&StateKey::Closed) {
                        Some(StateField::Closed(closed)) => Some(closed),
                        _ => None,
                    };
                    tab.origin
                        .workspace
                        .changes_source(closed)
                        .map_err(|no| match no {
                            NoChanges::Discarded => {
                                "This session's worktree was discarded, and its changes with it."
                            }
                            NoChanges::NotARepository => {
                                "This session works in no repository: it has no changes to show."
                            }
                        })
                }
                _ => Err("This session was deleted: its changes are no longer read."),
            };
            let Some(changes) = self.changes.get_mut(&session) else {
                continue;
            };
            match now {
                Ok(source) if source != changes.source => {
                    changes.source = source;
                    changes.listing = Listing::Asking;
                    changes.patch = None;
                    changes.cursor = 0;
                    effects.extend(self.list_changes(session));
                }
                Ok(_) => {}
                Err(why) => {
                    if changes.listing != Listing::Gone(why.to_owned()) {
                        changes.listing = Listing::Gone(why.to_owned());
                        changes.patch = None;
                        // No answer is taken any more.
                        changes.asked = 0;
                    }
                }
            }
        }
        effects
    }

    /// Lists the changes as they are now.
    fn list_changes(&mut self, session: SessionId) -> Vec<Effect> {
        self.asked += 1;
        let asked = self.asked;
        let Some(changes) = self.changes.get_mut(&session) else {
            return Vec::new();
        };
        if let Listing::Gone(_) = changes.listing {
            return Vec::new();
        }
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
        // The same file read again stays where it was read.
        let top = changes
            .patch
            .as_ref()
            .filter(|p| p.path == file.path)
            .map_or((0, 0), |p| p.top);
        changes.patch = Some(Shown {
            path: file.path.clone(),
            asked,
            text: None,
            top,
            laid: None,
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
        // By the rows the pane showed: no further than the last screenful.
        let scroll = |changes: &mut Changes, to: &dyn Fn(usize, usize) -> usize| {
            if let Some(Shown {
                top,
                laid: Some(laid),
                ..
            }) = &mut changes.patch
            {
                *top = laid.top(to(laid.row(*top), laid.height));
            }
        };
        let page = |h: usize| h.saturating_sub(OVERLAP).max(1);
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
            KeyCode::PageDown | KeyCode::Char(' ') => scroll(changes, &|r, h| r + page(h)),
            KeyCode::PageUp => scroll(changes, &|r, h| r.saturating_sub(page(h))),
            KeyCode::Char('d') if ctrl => scroll(changes, &|r, h| r + (h / 2).max(1)),
            KeyCode::Char('u') if ctrl => scroll(changes, &|r, h| r.saturating_sub((h / 2).max(1))),
            KeyCode::Char('J') => scroll(changes, &|r, _| r + 1),
            KeyCode::Char('K') => scroll(changes, &|r, _| r.saturating_sub(1)),
            KeyCode::Home | KeyCode::Char('g') => scroll(changes, &|_, _| 0),
            KeyCode::End | KeyCode::Char('G') => scroll(changes, &|_, _| usize::MAX),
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
/// right; how the patch lay, if it did.
pub(crate) fn draw(
    frame: &mut Frame,
    changes: &Changes,
    area: Rect,
    highlighter: &mut Highlighter,
    focused: bool,
) -> Option<PatchLaid> {
    let block = Block::bordered().border_style(border(focused));
    let files = match &changes.listing {
        Listing::Asking => {
            frame.render_widget(
                Paragraph::new("Listing…")
                    .dim()
                    .block(block.title(" Changes ")),
                area,
            );
            return None;
        }
        Listing::Failed(why) => {
            frame.render_widget(
                Paragraph::new(why.as_str())
                    .fg(Color::Red)
                    .block(block.title(" Changes ")),
                area,
            );
            return None;
        }
        Listing::Gone(why) => {
            frame.render_widget(
                Paragraph::new(why.as_str())
                    .dim()
                    .block(block.title(" Changes ")),
                area,
            );
            return None;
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
        return None;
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
    patch(frame, changes, right, highlighter)
}

/// Why a patch has no lines, as far as the listing says.
fn no_lines(file: Option<&FileChange>) -> String {
    let Some(file) = file else {
        return "No lines to show.".to_owned();
    };
    let what = |entry: Entry| match entry {
        Entry::File => "a file",
        Entry::Executable => "an executable file",
        Entry::Symlink => "a link",
        Entry::Submodule => "another repository's commit",
    };
    match (file.lines, file.entry, file.was, file.from.as_deref()) {
        (None, Entry::Submodule, ..) => "Another repository's commit: no lines to show.".to_owned(),
        (None, ..) => "A binary file: no lines to show.".to_owned(),
        (_, entry, Some(was), _) if was != entry => {
            format!("Was {}, now {}; no lines changed.", what(was), what(entry))
        }
        (_, _, _, Some(from)) => format!("Moved from {from}; no lines changed."),
        _ => "No lines changed.".to_owned(),
    }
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

/// The patch under the cursor; how it lay, if it lay.
fn patch(
    frame: &mut Frame,
    changes: &Changes,
    area: Rect,
    highlighter: &mut Highlighter,
) -> Option<PatchLaid> {
    let block = Block::bordered().border_style(border(false));
    let Some(shown) = &changes.patch else {
        frame.render_widget(block, area);
        return None;
    };
    let block = block.title(format!(" {} ", shown.path));
    let (text, cut) = match &shown.text {
        None => {
            frame.render_widget(Paragraph::new("Reading…").dim().block(block), area);
            return None;
        }
        Some(Err(why)) => {
            frame.render_widget(
                Paragraph::new(why.as_str()).fg(Color::Red).block(block),
                area,
            );
            return None;
        }
        Some(Ok(read)) => read,
    };
    let width = area.width.saturating_sub(2);
    let mut laid = if text.trim().is_empty() {
        crate::diff::Laid {
            lines: vec![Line::from(no_lines(changes.file())).dim()],
            starts: Vec::new(),
        }
    } else {
        crate::diff::lay(text, width, highlighter)
    };
    if *cut {
        laid.lines
            .push(Line::from("The rest is too long to show.").dim());
    }
    let measured = PatchLaid {
        starts: laid.starts,
        rows: laid.lines.len(),
        height: usize::from(area.height.saturating_sub(2)),
    };
    // Rows, not a u16 scroll: a patch can be taller than that.
    let from = measured.row(shown.top);
    let lines: Vec<Line> = laid
        .lines
        .into_iter()
        .skip(from)
        .take(measured.height)
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
    Some(measured)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(
        lines: Option<(u64, u64)>,
        entry: Entry,
        was: Option<Entry>,
        from: Option<&str>,
    ) -> FileChange {
        FileChange {
            path: "p".to_owned(),
            from: from.map(str::to_owned),
            kind: ChangeKind::Modified,
            entry,
            was,
            lines,
        }
    }

    /// A patch without lines says why, as far as the listing knows.
    #[test]
    fn an_empty_patch_says_why() {
        let says = |f: FileChange| no_lines(Some(&f));
        assert_eq!(
            says(file(None, Entry::File, None, None)),
            "A binary file: no lines to show."
        );
        assert_eq!(
            says(file(None, Entry::Submodule, None, None)),
            "Another repository's commit: no lines to show."
        );
        assert_eq!(
            says(file(
                Some((0, 0)),
                Entry::Executable,
                Some(Entry::File),
                None
            )),
            "Was a file, now an executable file; no lines changed."
        );
        assert_eq!(
            says(file(Some((0, 0)), Entry::File, None, Some("old.rs"))),
            "Moved from old.rs; no lines changed."
        );
        assert_eq!(no_lines(None), "No lines to show.");
    }
}
