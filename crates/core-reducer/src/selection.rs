//! Selecting terminal text (design §5, §9): a span between two cell
//! boundaries, each a row (numbered as history is) and a column, so the
//! ends snap between cells as a phone's text handles do.
//!
//! - A long press takes the word under it, or the link it falls on, within
//!   its logical line (rows joined where they wrapped).
//! - The text of a span joins wrapped rows without a break and ends every
//!   other line with one, trailing blanks dropped; the pad a wrapped wide
//!   character left is no text.

use std::cmp::Ordering;

use core_schema::term::{CellWidth, Row, RowId};

use crate::links;

/// A boundary between cells: before column `col` of row `row`. `col` may
/// be the row's width: its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Point {
    pub row: RowId,
    pub col: u16,
}

/// What is selected: from one boundary to another, in either order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub anchor: Point,
    pub head: Point,
}

impl Span {
    /// Its ends, first one first.
    #[must_use]
    pub fn ordered(&self) -> (Point, Point) {
        match self.anchor.cmp(&self.head) {
            Ordering::Greater => (self.head, self.anchor),
            _ => (self.anchor, self.head),
        }
    }

    /// The columns of `row`, `cols` wide, it covers.
    #[must_use]
    pub fn on(&self, row: RowId, cols: u16) -> Option<std::ops::Range<u16>> {
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return None;
        }
        let from = if row == start.row { start.col } else { 0 };
        let to = if row == end.row { end.col } else { cols };
        (from < to).then_some(from..to)
    }
}

/// Each cell of a row: where it starts, how wide, its text (`None` for a
/// wrapped wide character's pad).
fn cells(row: &Row) -> Vec<(u16, u16, Option<&str>)> {
    let mut out = Vec::new();
    let mut col = 0u16;
    for run in &row.runs {
        let width = u16::try_from(run.cell.width.columns()).unwrap_or(1);
        for _ in 0..run.count {
            let text = match run.cell.width {
                CellWidth::WrapPad => None,
                _ if run.cell.grapheme.is_empty() => Some(" "),
                _ => Some(run.cell.grapheme.as_str()),
            };
            out.push((col, width, text));
            col += width;
        }
    }
    out
}

/// Whether a cell's text belongs to a word: anything but blanks and the
/// marks that set words apart.
fn wordy(text: Option<&str>) -> bool {
    text.is_some_and(|t| {
        !t.chars().all(char::is_whitespace)
            && !t.chars().any(|c| {
                matches!(
                    c,
                    '(' | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '<'
                        | '>'
                        | '"'
                        | '\''
                        | '`'
                        | '|'
                        | ','
                        | ';'
                )
            })
    })
}

/// The most rows a logical line is followed over, either way from a row.
pub const LINE_ROWS: u64 = 16;

/// The logical line around row `id`: its rows (each found by `row`), the
/// first one's number, and where `id` is among them. A line is followed at
/// most [`LINE_ROWS`] rows back and forward from `id`, and only over rows
/// at hand. `None` if `id` itself is not.
pub fn line<'a>(
    id: RowId,
    row: impl Fn(RowId) -> Option<&'a Row>,
) -> Option<(Vec<&'a Row>, RowId, usize)> {
    let mut start = id.0;
    while id.0 - start < LINE_ROWS
        && let Some(before) = start.checked_sub(1)
        && row(RowId(before)).is_some_and(|r| r.wrapped)
    {
        start = before;
    }
    let mut rows = Vec::new();
    let mut at = start;
    while let Some(r) = row(RowId(at)) {
        rows.push(r);
        if !r.wrapped || at.saturating_sub(id.0) >= LINE_ROWS {
            break;
        }
        at += 1;
    }
    let index = usize::try_from(id.0 - start).ok()?;
    (index < rows.len()).then_some((rows, RowId(start), index))
}

/// The span a long press on column `col` of `rows[row]` takes: the link
/// there, or the word, or the one cell. `rows` are consecutive and numbered
/// from `first`; a word follows wraps within them.
#[must_use]
pub fn word(rows: &[&Row], first: RowId, row: usize, col: u16) -> Option<Span> {
    let number = |i: usize| RowId(first.0 + i as u64);
    let found = links::links(rows);
    if let Some(hit) = found
        .iter()
        .find(|f| f.row == row && (f.from..f.to).contains(&col))
    {
        // The whole address, over every row it runs on.
        let pieces: Vec<&links::Found> = found.iter().filter(|f| f.uri == hit.uri).collect();
        let joined = pieces
            .windows(2)
            .all(|w| w[1].row == w[0].row + 1 && rows[w[0].row].wrapped);
        let (head, tail) = if joined {
            (pieces[0], pieces[pieces.len() - 1])
        } else {
            (hit, hit)
        };
        return Some(Span {
            anchor: Point {
                row: number(head.row),
                col: head.from,
            },
            head: Point {
                row: number(tail.row),
                col: tail.to,
            },
        });
    }
    // The logical line as one list of cells.
    let line: Vec<(usize, u16, u16, Option<&str>)> = rows
        .iter()
        .enumerate()
        .flat_map(|(i, r)| cells(r).into_iter().map(move |(c, w, t)| (i, c, w, t)))
        .collect();
    let at = line
        .iter()
        .position(|&(i, c, w, _)| i == row && (c..c + w).contains(&col))?;
    let (mut start, mut end) = (at, at);
    if wordy(line[at].3) {
        let joins = |a: usize, b: usize| line[a].0 == line[b].0 || rows[line[a].0].wrapped;
        while start > 0
            && joins(start - 1, start)
            && (wordy(line[start - 1].3) || line[start - 1].3.is_none())
        {
            start -= 1;
        }
        while end + 1 < line.len()
            && joins(end, end + 1)
            && (wordy(line[end + 1].3) || line[end + 1].3.is_none())
        {
            end += 1;
        }
    }
    let (si, sc, _, _) = line[start];
    let (ei, ec, ew, _) = line[end];
    Some(Span {
        anchor: Point {
            row: number(si),
            col: sc,
        },
        head: Point {
            row: number(ei),
            col: ec + ew,
        },
    })
}

/// A row's text, every cell of it, blanks at its end kept: what a line
/// wrapped across rows is made of.
#[must_use]
pub fn row_text(row: &Row) -> String {
    cells(row)
        .into_iter()
        .filter_map(|(_, _, text)| text)
        .collect()
}

/// The text of `span` over `rows`, which are the rows from its first to
/// its last, in order.
#[must_use]
pub fn text(span: &Span, rows: &[&Row]) -> String {
    let (start, end) = span.ordered();
    let mut out = String::new();
    let mut line = String::new();
    for (i, row) in rows.iter().enumerate() {
        let id = RowId(start.row.0 + i as u64);
        let cols = u16::try_from(row.columns()).unwrap_or(u16::MAX);
        let Some(range) = span.on(id, cols) else {
            if id < end.row {
                out.push_str(line.trim_end());
                out.push('\n');
                line.clear();
            }
            continue;
        };
        for (col, _, text) in cells(row) {
            if range.contains(&col)
                && let Some(text) = text
            {
                line.push_str(text);
            }
        }
        if id < end.row && !row.wrapped {
            out.push_str(line.trim_end());
            out.push('\n');
            line.clear();
        }
    }
    out.push_str(line.trim_end());
    out
}

#[cfg(test)]
mod tests {
    use core_schema::ids::StyleId;
    use core_schema::term::{Cell, Run};

    use super::*;

    fn row(text: &str, cols: u16, wrapped: bool) -> Row {
        let mut runs: Vec<Run> = text
            .chars()
            .map(|c| Run {
                cell: Cell {
                    grapheme: c.to_string(),
                    width: CellWidth::Narrow,
                    style: StyleId(0),
                },
                count: 1,
            })
            .collect();
        let pad = cols - u16::try_from(text.chars().count()).unwrap();
        if pad > 0 {
            runs.push(Run {
                cell: Cell {
                    grapheme: String::new(),
                    width: CellWidth::Narrow,
                    style: StyleId(0),
                },
                count: pad,
            });
        }
        Row {
            runs,
            wrapped,
            links: Vec::new(),
        }
    }

    fn point(row: u64, col: u16) -> Point {
        Point {
            row: RowId(row),
            col,
        }
    }

    #[test]
    fn a_span_covers_columns_whichever_way_it_was_drawn() {
        let span = Span {
            anchor: point(12, 3),
            head: point(10, 5),
        };
        assert_eq!(span.ordered(), (point(10, 5), point(12, 3)));
        assert_eq!(span.on(RowId(10), 8), Some(5..8));
        assert_eq!(span.on(RowId(11), 8), Some(0..8));
        assert_eq!(span.on(RowId(12), 8), Some(0..3));
        assert_eq!(span.on(RowId(13), 8), None);
    }

    #[test]
    fn a_long_press_takes_the_word_across_a_wrap() {
        let rows = [row("cd /usr/lo", 10, true), row("cal/bin ok", 10, false)];
        let rows: Vec<&Row> = rows.iter().collect();
        let span = word(&rows, RowId(40), 0, 5).unwrap();
        assert_eq!(span.ordered(), (point(40, 3), point(41, 7)));
        assert_eq!(text(&span, &rows), "/usr/local/bin");
        // On a blank: that cell alone.
        let blank = word(&rows, RowId(40), 0, 2).unwrap();
        assert_eq!(blank.ordered(), (point(40, 2), point(40, 3)));
        // Quotes and brackets set a word apart.
        let quoted = [row("say \"hi\" (x)", 14, false)];
        let quoted: Vec<&Row> = quoted.iter().collect();
        let hi = word(&quoted, RowId(0), 0, 5).unwrap();
        assert_eq!(text(&hi, &quoted), "hi");
    }

    #[test]
    fn a_line_is_found_from_any_of_its_rows() {
        let rows = [
            row("before", 6, false),
            row("go https", 8, true),
            row("://e.x/a", 8, true),
            row(".b c", 8, false),
            row("after", 6, false),
        ];
        let at = |id: RowId| rows.get(usize::try_from(id.0.checked_sub(10)?).ok()?);
        for (id, index) in [(11, 0), (12, 1), (13, 2)] {
            let (found, first, i) = line(RowId(id), at).unwrap();
            assert_eq!(
                (found.len(), first, i),
                (3, RowId(11), index),
                "from row {id}"
            );
        }
        assert_eq!(
            line(RowId(10), at).map(|(r, f, i)| (r.len(), f, i)),
            Some((1, RowId(10), 0))
        );
        // From a continuation row, the link is the whole of it.
        let (found, first, i) = line(RowId(13), at).unwrap();
        let span = word(&found, first, i, 1).unwrap();
        assert_eq!(text(&span, &found), "https://e.x/a.b");
        // A row not at hand has no line.
        assert!(line(RowId(15), at).is_none());
        // Row 0 wrapped from nothing before it.
        let top = [row("ab", 2, true), row("cd", 2, false)];
        let at = |id: RowId| top.get(usize::try_from(id.0).ok()?);
        assert_eq!(
            line(RowId(1), at).map(|(r, f, i)| (r.len(), f, i)),
            Some((2, RowId(0), 1))
        );
    }

    #[test]
    fn a_line_longer_than_the_bound_is_cut_around_the_row() {
        let rows: Vec<Row> = (0..60).map(|_| row("x", 1, true)).collect();
        let at = |id: RowId| rows.get(usize::try_from(id.0).ok()?);
        let (found, first, i) = line(RowId(30), at).unwrap();
        assert_eq!(first, RowId(30 - LINE_ROWS));
        assert_eq!(i, usize::try_from(LINE_ROWS).unwrap());
        assert_eq!(found.len(), usize::try_from(2 * LINE_ROWS + 1).unwrap());
    }

    #[test]
    fn a_long_press_on_a_link_takes_all_of_it() {
        let rows = [row("go https:/", 10, true), row("/e.x/a.b c", 10, false)];
        let rows: Vec<&Row> = rows.iter().collect();
        let span = word(&rows, RowId(0), 1, 2).unwrap();
        assert_eq!(text(&span, &rows), "https://e.x/a.b");
    }

    #[test]
    fn text_breaks_where_lines_do_and_drops_trailing_blanks_and_pads() {
        let mut pad = row("ab", 3, true);
        pad.runs[2].cell.width = CellWidth::WrapPad;
        let rows = [
            row("one  ", 5, false),
            pad,
            row("cd", 3, false),
            row("", 3, false),
            row("end", 3, false),
        ];
        let rows: Vec<&Row> = rows.iter().collect();
        let all = Span {
            anchor: point(0, 0),
            head: point(4, 3),
        };
        assert_eq!(text(&all, &rows), "one\nabcd\n\nend");
        let part = Span {
            anchor: point(4, 2),
            head: point(0, 1),
        };
        assert_eq!(text(&part, &rows), "ne\nabcd\n\nen");
    }
}
