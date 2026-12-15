//! Finding text in a terminal's rows (round M, M7b): literal, case
//! ignored unless what is sought has a capital, over logical lines, so a
//! match may run over a soft wrap. Copy mode finds in the rows it holds;
//! the terminal's engine thread finds in the history it keeps, a slice at
//! a time, with the same code.

use std::ops::Range;

use core_reducer::selection;
use core_schema::term::{CellWidth, Row, RowId};

/// A match: its first cell, and the boundary after its last, each a row
/// and a column.
pub type Hit = ((u64, u16), (u64, u16));

/// What is sought.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    chars: Vec<char>,
    /// Matched as typed: it has a capital.
    exact: bool,
}

impl Query {
    /// `None` for nothing.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let exact = text.chars().any(char::is_uppercase);
        let mut chars = Vec::new();
        for c in text.chars() {
            fold(c, exact, &mut chars);
        }
        Some(Self {
            text: text.to_owned(),
            chars,
            exact,
        })
    }
}

fn fold(c: char, exact: bool, out: &mut Vec<char>) {
    if exact {
        out.push(c);
    } else {
        out.extend(c.to_lowercase());
    }
}

/// Every match on the logical line through row `id`, rows found by `row`.
fn on_line<'a>(row: &impl Fn(u64) -> Option<&'a Row>, id: u64, query: &Query) -> Vec<Hit> {
    let Some((rows, first, _)) = selection::line(RowId(id), |r| row(r.0)) else {
        return Vec::new();
    };
    // The line's characters, each with the cell it is in and that cell's
    // end.
    let mut line: Vec<(char, (u64, u16), u16)> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let at = first.0 + i as u64;
        let mut col = 0u16;
        for run in &r.runs {
            let width = u16::try_from(run.cell.width.columns()).unwrap_or(1);
            for _ in 0..run.count {
                if run.cell.width != CellWidth::WrapPad {
                    let text = if run.cell.grapheme.is_empty() {
                        " "
                    } else {
                        run.cell.grapheme.as_str()
                    };
                    let mut folded = Vec::new();
                    for c in text.chars() {
                        fold(c, query.exact, &mut folded);
                    }
                    for c in folded {
                        line.push((c, (at, col), col.saturating_add(width)));
                    }
                }
                col = col.saturating_add(width);
            }
        }
    }
    let wanted = query.chars.len();
    let mut hits: Vec<Hit> = Vec::new();
    if wanted == 0 || line.len() < wanted {
        return hits;
    }
    for start in 0..=line.len() - wanted {
        if line[start..start + wanted]
            .iter()
            .map(|(c, ..)| *c)
            .eq(query.chars.iter().copied())
        {
            let (_, (last_row, _), end) = line[start + wanted - 1];
            let hit = (line[start].1, (last_row, end));
            // A character folded into several starts one match.
            if hits.last().is_none_or(|h| h.0 != hit.0) {
                hits.push(hit);
            }
        }
    }
    hits
}

/// The match nearest `bound` (past it, `backward` or not; nearest the
/// start of the search without one) that starts on one of `rows`, the
/// rows read by `row`, which may give rows around them, lines running
/// over.
pub fn find<'a>(
    row: impl Fn(u64) -> Option<&'a Row>,
    rows: Range<u64>,
    query: &Query,
    backward: bool,
    bound: Option<(u64, u16)>,
) -> Option<Hit> {
    let ids: Box<dyn Iterator<Item = u64>> = if backward {
        Box::new(rows.rev())
    } else {
        Box::new(rows)
    };
    for id in ids {
        let hits = on_line(&row, id, query)
            .into_iter()
            .filter(|(start, _)| start.0 == id)
            .filter(|(start, _)| {
                bound.is_none_or(|b| if backward { *start < b } else { *start > b })
            });
        let nearest = if backward {
            hits.max_by_key(|h| h.0)
        } else {
            hits.min_by_key(|h| h.0)
        };
        if nearest.is_some() {
            return nearest;
        }
    }
    None
}

/// The columns of row `id`, `cols` wide, that matches cover.
pub fn covered<'a>(
    row: impl Fn(u64) -> Option<&'a Row>,
    id: u64,
    cols: u16,
    query: &Query,
) -> Vec<(Range<u16>, Hit)> {
    on_line(&row, id, query)
        .into_iter()
        .filter(|(start, end)| start.0 <= id && id <= end.0)
        .map(|hit| {
            let (start, end) = hit;
            let from = if start.0 == id { start.1 } else { 0 };
            let to = if end.0 == id { end.1 } else { cols };
            (from..to, hit)
        })
        .collect()
}
