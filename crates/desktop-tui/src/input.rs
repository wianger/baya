//! The prompt editor: multi-line text and a cursor, moved and edited a
//! grapheme at a time, and wrapped by display width. Files mentioned in it
//! are ranges of its text that stand for them: the cursor steps over one
//! whole, a deletion at its edge takes it whole, an edit inside turns it
//! back into text.

use std::ops::Range;

use core_schema::event::BlockContent;
use core_schema::prompt::{FileRef, Part};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

/// The text over `range` (bytes) stands for `file`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mention {
    pub range: Range<usize>,
    pub file: FileRef,
}

/// What the editor held: text, and the mentions in it in order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub text: String,
    pub mentions: Vec<Mention>,
}

impl Draft {
    /// The prompt it makes: each mention in its place, and the text between
    /// them exactly as typed (indentation is meaning in code), but for
    /// blank text at either end.
    #[must_use]
    pub fn parts(&self) -> Vec<Part> {
        let mut parts = Vec::new();
        let mut from = 0;
        for m in &self.mentions {
            if m.range.start > from {
                parts.push(Part::Block(BlockContent::Text(
                    self.text[from..m.range.start].to_owned(),
                )));
            }
            parts.push(Part::Mention(m.file.clone()));
            from = m.range.end;
        }
        if from < self.text.len() {
            parts.push(Part::Block(BlockContent::Text(
                self.text[from..].to_owned(),
            )));
        }
        // Blank text at either end (the space after a picked file, a
        // trailing newline) says nothing; text that says something goes as
        // typed.
        let blank =
            |p: &Part| matches!(p, Part::Block(BlockContent::Text(t)) if t.trim().is_empty());
        while parts.last().is_some_and(blank) {
            parts.pop();
        }
        while parts.first().is_some_and(blank) {
            parts.remove(0);
        }
        parts
    }

    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.mentions.is_empty() && self.text.trim().is_empty()
    }
}

/// The `@` query being typed: where it is, `@` included, and what follows
/// the `@`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub range: Range<usize>,
    pub text: String,
}

/// Before an `@` that starts a mention: what opens a phrase.
const OPENERS: &str = "([{<\"'“‘「『（【《";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Input {
    text: String,
    /// A byte offset on a grapheme boundary.
    cursor: usize,
    /// In order, never overlapping.
    mentions: Vec<Mention>,
}

/// The editor laid out for a width: its rows, and the cursor's row and
/// column in cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub rows: Vec<String>,
    /// For each row, the byte ranges of it that are mentions.
    pub marks: Vec<Vec<Range<usize>>>,
    pub cursor: (usize, usize),
}

impl Input {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.mentions.clear();
    }

    /// What it holds, leaving it empty.
    pub fn take(&mut self) -> Draft {
        let draft = Draft {
            text: std::mem::take(&mut self.text),
            mentions: std::mem::take(&mut self.mentions),
        };
        self.cursor = 0;
        draft
    }

    /// What it holds, as a draft, leaving it as it is.
    #[must_use]
    pub fn draft(&self) -> Draft {
        Draft {
            text: self.text.clone(),
            mentions: self.mentions.clone(),
        }
    }

    /// Puts `draft` back before what it holds, a line between, the cursor
    /// where it was in what was typed since.
    pub fn put_back(&mut self, draft: Draft) {
        if draft.text.is_empty() {
            return;
        }
        let typed = !self.text.is_empty();
        let joint = if typed { "\n" } else { "" };
        let shift = draft.text.len() + joint.len();
        self.text = format!("{}{joint}{}", draft.text, self.text);
        self.cursor = if typed {
            self.cursor + shift
        } else {
            self.text.len()
        };
        for m in &mut self.mentions {
            m.range = m.range.start + shift..m.range.end + shift;
        }
        let mut mentions = draft.mentions;
        mentions.append(&mut self.mentions);
        self.mentions = mentions;
    }

    #[must_use]
    pub fn mentions(&self) -> &[Mention] {
        &self.mentions
    }

    /// Replaces `range` with `with`: mentions after it move, one it cuts
    /// into or inserts inside goes back to being text.
    fn splice(&mut self, range: Range<usize>, with: &str) {
        let delta = with.len().cast_signed() - range.len().cast_signed();
        self.text.replace_range(range.clone(), with);
        self.mentions.retain_mut(|m| {
            if m.range.end <= range.start {
                true
            } else if m.range.start >= range.end {
                m.range = m.range.start.saturating_add_signed(delta)
                    ..m.range.end.saturating_add_signed(delta);
                true
            } else {
                false
            }
        });
    }

    pub fn insert(&mut self, c: char) {
        let mut buf = [0; 4];
        self.splice(self.cursor..self.cursor, c.encode_utf8(&mut buf));
        self.cursor += c.len_utf8();
    }

    /// Inserts `text`, with line endings made `\n`.
    pub fn insert_str(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.splice(self.cursor..self.cursor, &text);
        self.cursor += text.len();
    }

    /// Deletes from `start` to `end` and leaves the cursor at `start`.
    fn delete(&mut self, start: usize, end: usize) {
        self.splice(start..end, "");
        self.cursor = start;
    }

    /// One step back: a grapheme, or a mention that ends here whole.
    fn previous(&self) -> usize {
        if let Some(m) = self.mentions.iter().find(|m| m.range.end == self.cursor) {
            return m.range.start;
        }
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    /// One step on: a grapheme, or a mention that starts here whole.
    fn next(&self) -> usize {
        if let Some(m) = self.mentions.iter().find(|m| m.range.start == self.cursor) {
            return m.range.end;
        }
        self.text[self.cursor..]
            .graphemes(true)
            .next()
            .map_or(self.cursor, |g| self.cursor + g.len())
    }

    /// The `@` query at the cursor: an `@` at the start or after a space
    /// or an opening mark (so `a@b.com` is never one), no space since, and
    /// outside every mention.
    #[must_use]
    pub fn query(&self) -> Option<Query> {
        let cursor = self.cursor;
        if self
            .mentions
            .iter()
            .any(|m| cursor > m.range.start && cursor <= m.range.end)
        {
            return None;
        }
        let before = &self.text[..cursor];
        let (at, _) = before
            .char_indices()
            .rev()
            .take_while(|(_, c)| !c.is_whitespace())
            .find(|(_, c)| *c == '@')?;
        let opens = before[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || OPENERS.contains(c));
        opens.then(|| Query {
            range: at..cursor,
            text: before[at + 1..].to_owned(),
        })
    }

    /// The query typed becomes a mention of `file` shown as `shown`, a
    /// space after it unless one follows already.
    pub fn pick(&mut self, query: &Query, file: FileRef, shown: &str) {
        // The space after it: the one already there (of whatever width),
        // or one put in.
        let space = self.text[query.range.end..]
            .chars()
            .next()
            .filter(|c| c.is_whitespace())
            .map_or(1, char::len_utf8);
        let spaced = self.text[query.range.end..].starts_with(char::is_whitespace);
        let inserted = if spaced {
            shown.to_owned()
        } else {
            format!("{shown} ")
        };
        self.splice(query.range.clone(), &inserted);
        let start = query.range.start;
        let at = self.mentions.partition_point(|m| m.range.start < start);
        self.mentions.insert(
            at,
            Mention {
                range: start..start + shown.len(),
                file,
            },
        );
        self.cursor = start + shown.len() + space;
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i)
    }

    /// Where the word before the cursor starts.
    fn word_back(&self) -> usize {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end();
        trimmed
            .unicode_word_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    /// Where the word after the cursor ends.
    fn word_forward(&self) -> usize {
        let after = &self.text[self.cursor..];
        after
            .unicode_word_indices()
            .next()
            .map_or(self.text.len(), |(i, w)| self.cursor + i + w.len())
    }

    /// Moves to the same column of the line above (`up`) or below.
    fn vertical(&mut self, up: bool) {
        let start = self.line_start();
        let column = self.text[start..self.cursor].width();
        let target = if up {
            if start == 0 {
                return;
            }
            self.text[..start - 1].rfind('\n').map_or(0, |i| i + 1)
        } else {
            let end = self.line_end();
            if end == self.text.len() {
                return;
            }
            end + 1
        };
        let line_end = self.text[target..]
            .find('\n')
            .map_or(self.text.len(), |i| target + i);
        let mut at = target;
        for (i, g) in self.text[target..line_end].grapheme_indices(true) {
            if self.text[target..target + i + g.len()].width() > column {
                break;
            }
            at = target + i + g.len();
        }
        self.cursor = at;
    }

    /// Whether the cursor is on the first line typed: Up from it leaves
    /// the editor.
    #[must_use]
    pub fn on_first_line(&self) -> bool {
        !self.text[..self.cursor].contains('\n')
    }

    /// Edits as `key` says; keys it has no use for are ignored.
    pub fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(),
            KeyCode::Char('u') if ctrl => self.delete(self.line_start(), self.cursor),
            KeyCode::Char('k') if ctrl => self.delete(self.cursor, self.line_end()),
            KeyCode::Char('w') if ctrl => self.delete(self.word_back(), self.cursor),
            KeyCode::Backspace if ctrl || alt => self.delete(self.word_back(), self.cursor),
            KeyCode::Char(c) if !ctrl => self.insert(c),
            KeyCode::Backspace => self.delete(self.previous(), self.cursor),
            KeyCode::Delete => self.delete(self.cursor, self.next()),
            KeyCode::Left if ctrl || alt => self.cursor = self.word_back(),
            KeyCode::Right if ctrl || alt => self.cursor = self.word_forward(),
            KeyCode::Left => self.cursor = self.previous(),
            KeyCode::Right => self.cursor = self.next(),
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Up => self.vertical(true),
            KeyCode::Down => self.vertical(false),
            _ => {}
        }
    }

    /// Wraps the text to `width` cells, breaking between graphemes; a
    /// cursor at the very end of a full row starts the next one.
    #[must_use]
    pub fn layout(&self, width: usize) -> Layout {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut marks = Vec::new();
        let mut row = String::new();
        let mut marked: Vec<Range<usize>> = Vec::new();
        let mut used = 0;
        let mut cursor = (0, 0);
        let mut next_row =
            |rows: &mut Vec<String>, row: &mut String, marked: &mut Vec<Range<usize>>| {
                rows.push(std::mem::take(row));
                marks.push(std::mem::take(marked));
            };
        for (i, g) in self.text.grapheme_indices(true) {
            let newline = g == "\n";
            let w = if newline { 0 } else { g.width() };
            // A grapheme that does not fit starts the next row, and the
            // cursor before it goes with it.
            if !newline && used + w > width && used > 0 {
                next_row(&mut rows, &mut row, &mut marked);
                used = 0;
            }
            // Before a line's end the cursor stays on its row, even a full
            // one (the view keeps it inside the pane).
            if i == self.cursor {
                cursor = (rows.len(), used);
            }
            if newline {
                next_row(&mut rows, &mut row, &mut marked);
                used = 0;
                continue;
            }
            if self.mentions.iter().any(|m| m.range.contains(&i)) {
                let at = row.len()..row.len() + g.len();
                match marked.last_mut() {
                    Some(last) if last.end == at.start => last.end = at.end,
                    _ => marked.push(at),
                }
            }
            row.push_str(g);
            used += w;
        }
        if self.cursor == self.text.len() {
            if used >= width {
                next_row(&mut rows, &mut row, &mut marked);
                used = 0;
            }
            cursor = (rows.len(), used);
        }
        next_row(&mut rows, &mut row, &mut marked);
        Layout {
            rows,
            marks,
            cursor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(text: &str) -> Input {
        let mut input = Input::default();
        input.insert_str(text);
        input
    }

    #[test]
    fn graphemes_move_and_delete_whole() {
        let mut input = typed("a👍🏽b");
        input.key(key(KeyCode::Left));
        input.key(key(KeyCode::Backspace));
        assert_eq!(input.text(), "ab");
        input.key(key(KeyCode::Home));
        input.key(key(KeyCode::Delete));
        assert_eq!(input.text(), "b");
    }

    #[test]
    fn up_and_down_keep_the_column_in_cells() {
        let mut input = typed("你好世界\nabcdefgh");
        // The cursor is at the end: column 8 of the second line.
        input.key(key(KeyCode::Left));
        input.key(key(KeyCode::Left));
        input.key(key(KeyCode::Left));
        input.key(key(KeyCode::Left));
        // Column 4 is after "你好".
        input.key(key(KeyCode::Up));
        input.insert('|');
        assert_eq!(input.text(), "你好|世界\nabcdefgh");
        input.key(key(KeyCode::Down));
        input.insert('|');
        assert_eq!(input.text(), "你好|世界\nabcde|fgh");
    }

    #[test]
    fn words_go_at_once() {
        let mut input = typed("run the  tests");
        input.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(input.text(), "run the  ");
        input.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(input.text(), "run ");
    }

    fn lib() -> FileRef {
        FileRef::Workspace {
            root: 0,
            path: "src/lib.rs".to_owned(),
        }
    }

    /// "see " then a mention of src/lib.rs, and the cursor after it.
    fn mentioned() -> Input {
        let mut input = typed("see @li");
        let query = input.query().unwrap();
        assert_eq!(query.text, "li");
        input.pick(&query, lib(), "@src/lib.rs");
        input
    }

    #[test]
    fn a_pick_makes_the_query_a_mention_and_a_space() {
        let input = mentioned();
        assert_eq!(input.text(), "see @src/lib.rs ");
        assert_eq!(input.mentions()[0].range, 4..15);
        assert_eq!(input.query(), None);
        let draft = input.clone().take();
        assert_eq!(
            draft.parts(),
            [
                Part::Block(BlockContent::Text("see ".to_owned())),
                Part::Mention(lib())
            ]
        );
    }

    #[test]
    fn an_at_starts_a_query_only_where_a_word_starts() {
        assert_eq!(typed("a@b.com").query(), None);
        assert_eq!(typed("@x y").query(), None);
        assert_eq!(typed("(@x").query().unwrap().range, 1..3);
        assert_eq!(typed("「@").query().unwrap().text, "");
    }

    #[test]
    fn a_mention_is_stepped_over_and_deleted_whole() {
        let mut input = mentioned();
        input.key(key(KeyCode::Backspace));
        input.key(key(KeyCode::Backspace));
        assert_eq!(input.text(), "see ");
        assert_eq!(input.mentions(), []);

        let mut input = mentioned();
        input.key(key(KeyCode::Left));
        input.key(key(KeyCode::Left));
        input.insert('!');
        assert_eq!(input.text(), "see !@src/lib.rs ");
        assert_eq!(input.mentions()[0].range, 5..16);
        input.key(key(KeyCode::Delete));
        assert_eq!(input.text(), "see ! ");
    }

    #[test]
    fn an_edit_inside_a_mention_leaves_it_text() {
        let mut input = mentioned();
        input.key(key(KeyCode::Home));
        for _ in 0..6 {
            input.key(key(KeyCode::Right));
        }
        // "see " is four steps, the mention one, the space one.
        assert_eq!(input.cursor, 16);
        input.cursor = 8;
        input.insert('x');
        assert_eq!(input.mentions(), []);
    }

    #[test]
    fn a_draft_put_back_goes_first_with_its_mentions() {
        let draft = mentioned().take();
        let mut input = typed("@a");
        let query = input.query().unwrap();
        input.pick(&query, FileRef::Absolute("/a".to_owned()), "@a");
        input.put_back(draft);
        assert_eq!(input.text(), "see @src/lib.rs \n@a ");
        let ranges: Vec<_> = input.mentions().iter().map(|m| m.range.clone()).collect();
        assert_eq!(ranges, [4..15, 17..19]);
        let layout = input.layout(80);
        let marks: Vec<Vec<(usize, usize)>> = layout
            .marks
            .iter()
            .map(|row| row.iter().map(|r| (r.start, r.end)).collect())
            .collect();
        assert_eq!(marks, [[(4, 15)], [(0, 2)]]);
    }

    #[test]
    fn pasted_line_endings_become_newlines() {
        assert_eq!(typed("a\r\nb\rc").text(), "a\nb\nc");
    }

    #[test]
    fn wide_text_wraps_by_cells_and_the_cursor_follows() {
        let input = typed("你好世界ab");
        let layout = input.layout(5);
        assert_eq!(layout.rows, ["你好", "世界a", "b"]);
        assert_eq!(layout.cursor, (2, 1));
        let full = typed("abcde");
        assert_eq!(full.layout(5).rows, ["abcde", ""]);
        assert_eq!(full.layout(5).cursor, (1, 0));
    }

    #[test]
    fn a_file_picked_before_a_wide_space_leaves_the_cursor_after_it() {
        let mut i = Input::default();
        i.insert_str("@x\u{3000}");
        i.key(KeyEvent::from(KeyCode::Left));
        let q = i.query().unwrap();
        i.pick(&q, FileRef::Absolute("x".into()), "@x");
        i.insert('a');
        assert_eq!(i.text(), "@x\u{3000}a");
    }

    #[test]
    fn the_cursor_goes_with_a_wide_glyph_that_wraps_and_stays_before_a_line_end() {
        let mut wide = typed("abc中");
        wide.key(KeyEvent::from(KeyCode::Left));
        let layout = wide.layout(4);
        assert_eq!(layout.rows, ["abc", "中"]);
        assert_eq!(layout.cursor, (1, 0));
        let mut full = typed("abcd\nY");
        full.key(KeyEvent::from(KeyCode::Home));
        full.key(KeyEvent::from(KeyCode::Left));
        let layout = full.layout(4);
        assert_eq!(layout.rows, ["abcd", "Y"]);
        assert_eq!(layout.cursor, (0, 4));
    }

    #[test]
    fn a_prompt_is_sent_as_typed_indentation_and_all() {
        let mut i = typed("    foo\n    bar  ");
        assert_eq!(
            i.take().parts(),
            core_schema::prompt::text("    foo\n    bar  ")
        );
    }
}
