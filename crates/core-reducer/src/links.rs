//! Addresses in terminal text (design §5): the links a program marked
//! (OSC 8, carried on the rows) and the plain `http(s)` URLs in the text,
//! found over logical lines, rows joined where they wrapped, so an address
//! broken across rows is one link.

use std::ops::Range;

use core_schema::term::{CellWidth, Row};

/// Columns `from..to` of `rows[row]` go to `uri`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub row: usize,
    pub from: u16,
    pub to: u16,
    pub uri: String,
}

/// Every link in `rows`, consecutive rows from top to bottom: the marked
/// ones, and URLs in the text where nothing is marked. A URL that wraps
/// gives a piece on each of its rows. For an address that starts above
/// `rows`, begin them at a row that does not continue one.
#[must_use]
pub fn links(rows: &[&Row]) -> Vec<Found> {
    let mut found: Vec<Found> = rows
        .iter()
        .enumerate()
        .flat_map(|(row, r)| {
            r.links.iter().map(move |l| Found {
                row,
                from: l.from,
                to: l.to,
                uri: l.uri.clone(),
            })
        })
        .collect();
    let marked = found.clone();
    let mut start = 0;
    while start < rows.len() {
        let mut end = start;
        while end + 1 < rows.len() && rows[end].wrapped {
            end += 1;
        }
        let (text, cells) = logical(&rows[start..=end]);
        for url in urls(&text) {
            let uri = text[url.clone()].to_owned();
            for (row, cols) in pieces(&cells, url, start) {
                let covered = marked
                    .iter()
                    .any(|m| m.row == row && m.from < cols.end && cols.start < m.to);
                if !covered {
                    found.push(Found {
                        row,
                        from: cols.start,
                        to: cols.end,
                        uri: uri.clone(),
                    });
                }
            }
        }
        start = end + 1;
    }
    found.sort_by_key(|f| (f.row, f.from));
    found
}

/// The link at column `col` of `rows[row]`, if any.
#[must_use]
pub fn link_at(rows: &[&Row], row: usize, col: u16) -> Option<String> {
    links(rows)
        .into_iter()
        .find(|f| f.row == row && (f.from..f.to).contains(&col))
        .map(|f| f.uri)
}

/// Where a character of a logical line is: its row (within the line) and
/// columns.
#[derive(Clone, Copy, Debug)]
struct Cell {
    byte: usize,
    row: usize,
    from: u16,
    to: u16,
}

/// The text of rows joined as one line, and where each character is. A
/// pad left by a wrapped wide character is no text; a blank cell is a
/// space.
fn logical(rows: &[&Row]) -> (String, Vec<Cell>) {
    let mut text = String::new();
    let mut cells = Vec::new();
    for (row, r) in rows.iter().enumerate() {
        let mut col: u16 = 0;
        for run in &r.runs {
            let width = u16::try_from(run.cell.width.columns()).unwrap_or(1);
            for _ in 0..run.count {
                if run.cell.width != CellWidth::WrapPad {
                    cells.push(Cell {
                        byte: text.len(),
                        row,
                        from: col,
                        to: col + width,
                    });
                    text.push_str(if run.cell.grapheme.is_empty() {
                        " "
                    } else {
                        &run.cell.grapheme
                    });
                }
                col += width;
            }
        }
    }
    (text, cells)
}

/// The columns of each row that `bytes` of a logical line cover, rows
/// numbered from `first`.
fn pieces(cells: &[Cell], bytes: Range<usize>, first: usize) -> Vec<(usize, Range<u16>)> {
    let mut out: Vec<(usize, Range<u16>)> = Vec::new();
    for cell in cells.iter().filter(|c| bytes.contains(&c.byte)) {
        match out.last_mut() {
            Some((row, cols)) if *row == first + cell.row => cols.end = cell.to,
            _ => out.push((first + cell.row, cell.from..cell.to)),
        }
    }
    out
}

/// Where the `http://` and `https://` URLs in `text` are.
#[must_use]
pub fn urls(text: &str) -> Vec<Range<usize>> {
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some((start, scheme)) = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| lower[at..].find(scheme).map(|i| (at + i, scheme.len())))
        .min()
    {
        let preceded = text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let body = text[start + scheme..]
            .char_indices()
            .find(|&(_, c)| !in_url(c))
            .map_or(text.len(), |(i, _)| start + scheme + i);
        let end = trimmed(&text[start..body]) + start;
        if !preceded && end > start + scheme {
            found.push(start..end);
        }
        at = body.max(start + scheme);
    }
    found
}

fn in_url(c: char) -> bool {
    !(c.is_whitespace()
        || c.is_control()
        || matches!(c, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '\\' | '^')
        // CJK and full-width punctuation end a URL written in running text.
        || ('\u{3000}'..='\u{303F}').contains(&c)
        || ('\u{FF01}'..='\u{FF0F}').contains(&c)
        || ('\u{FF1A}'..='\u{FF20}').contains(&c))
}

/// How much of `url` is the address: without punctuation that ends a
/// sentence, or a bracket that closes around it.
fn trimmed(url: &str) -> usize {
    let mut end = url.len();
    loop {
        let Some(last) = url[..end].chars().next_back() else {
            return end;
        };
        let unbalanced = |open: char, close: char| {
            last == close && url[..end].matches(close).count() > url[..end].matches(open).count()
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'')
            || unbalanced('(', ')')
            || unbalanced('[', ']')
        {
            end -= last.len_utf8();
        } else {
            return end;
        }
    }
}

#[cfg(test)]
mod tests {
    use core_schema::ids::StyleId;
    use core_schema::term::{Cell as SchemaCell, Link, Run};

    use super::*;

    fn found(text: &str) -> Vec<&str> {
        urls(text).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn urls_end_where_the_sentence_does() {
        assert_eq!(found("see https://e.x/a."), ["https://e.x/a"]);
        assert_eq!(found("(https://e.x/a_(b))"), ["https://e.x/a_(b)"]);
        assert_eq!(found("[http://e.x]"), ["http://e.x"]);
        assert_eq!(found("HTTPS://E.X/q?a=1&b=2,"), ["HTTPS://E.X/q?a=1&b=2"]);
        assert_eq!(
            found("链接：https://e.x/路径。下一句"),
            ["https://e.x/路径"]
        );
        assert_eq!(
            found("a https://e.x b http://f.y"),
            ["https://e.x", "http://f.y"]
        );
        assert_eq!(found("xhttps://e.x https:// ftp://e.x"), Vec::<&str>::new());
    }

    fn row(text: &str, cols: u16, wrapped: bool) -> Row {
        let mut runs: Vec<Run> = text
            .chars()
            .map(|c| Run {
                cell: SchemaCell {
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
                cell: SchemaCell {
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

    #[test]
    fn a_url_that_wraps_is_one_link_on_each_of_its_rows() {
        let rows = [
            row("go https:/", 10, true),
            row("/e.x/abc d", 10, false),
            row("http://z", 10, false),
        ];
        let rows: Vec<&Row> = rows.iter().collect();
        let all = links(&rows);
        assert_eq!(
            all,
            [
                Found {
                    row: 0,
                    from: 3,
                    to: 10,
                    uri: "https://e.x/abc".to_owned()
                },
                Found {
                    row: 1,
                    from: 0,
                    to: 8,
                    uri: "https://e.x/abc".to_owned()
                },
                Found {
                    row: 2,
                    from: 0,
                    to: 8,
                    uri: "http://z".to_owned()
                },
            ]
        );
        assert_eq!(link_at(&rows, 1, 2).as_deref(), Some("https://e.x/abc"));
        assert_eq!(link_at(&rows, 1, 9), None);
    }

    #[test]
    fn a_marked_link_wins_over_the_text() {
        let mut marked = row("https://shown.x", 20, false);
        marked.links.push(Link {
            from: 0,
            to: 15,
            uri: "https://real.x".to_owned(),
        });
        let rows = [&marked];
        assert_eq!(link_at(&rows, 0, 3).as_deref(), Some("https://real.x"));
        assert_eq!(links(&rows).len(), 1);
    }

    #[test]
    fn a_wide_character_and_its_pad_keep_columns_right() {
        let mut first = row("ab", 3, true);
        first.runs[2].cell.width = CellWidth::WrapPad;
        let mut second = row("", 4, false);
        second.runs = vec![
            Run {
                cell: SchemaCell {
                    grapheme: "好".to_owned(),
                    width: CellWidth::Wide,
                    style: StyleId(0),
                },
                count: 1,
            },
            Run {
                cell: SchemaCell {
                    grapheme: String::new(),
                    width: CellWidth::Narrow,
                    style: StyleId(0),
                },
                count: 1,
            },
        ];
        let (text, cells) = logical(&[&first, &second]);
        assert_eq!(text, "ab好 ");
        assert_eq!((cells[2].row, cells[2].from, cells[2].to), (1, 0, 2));
    }
}
