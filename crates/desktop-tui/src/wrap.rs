//! Breaking styled text into rows of a given width in cells.

use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

/// One row of styled text.
pub type Row = Vec<Span<'static>>;

/// Ends a word-wrapped row where it broke: spaces before the break go.
fn broken(mut row: Row) -> Row {
    while let Some(last) = row.last_mut() {
        let kept = last.content.trim_end().len();
        if kept > 0 {
            if kept < last.content.len() {
                last.content = last.content[..kept].to_owned().into();
            }
            break;
        }
        row.pop();
    }
    row
}

/// Word-wraps `spans` to `width` cells. A word longer than a row is broken
/// between graphemes; spaces where a row breaks are dropped.
#[must_use]
pub fn words(spans: Vec<Span<'static>>, width: usize) -> Vec<Row> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row: Row = Vec::new();
    let mut used = 0;
    for span in spans {
        let style = span.style;
        for word in span.content.split_word_bounds() {
            let w = word.width();
            if used + w > width && used > 0 {
                rows.push(broken(std::mem::take(&mut row)));
                used = 0;
                if word.chars().all(char::is_whitespace) {
                    continue;
                }
            }
            if w <= width {
                row.push(Span::styled(word.to_owned(), style));
                used += w;
                continue;
            }
            for g in word.graphemes(true) {
                let gw = g.width();
                if used + gw > width && used > 0 {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                row.push(Span::styled(g.to_owned(), style));
                used += gw;
            }
        }
    }
    rows.push(row);
    rows
}

/// Breaks `spans` every `width` cells, between graphemes, keeping every
/// space: for code, where spacing means something.
#[must_use]
pub fn hard(spans: Vec<Span<'static>>, width: usize) -> Vec<Row> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row: Row = Vec::new();
    let mut used = 0;
    for span in spans {
        let style = span.style;
        let mut piece = String::new();
        for g in span.content.graphemes(true) {
            let gw = g.width();
            if used + gw > width && used > 0 {
                if !piece.is_empty() {
                    row.push(Span::styled(std::mem::take(&mut piece), style));
                }
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            piece.push_str(g);
            used += gw;
        }
        if !piece.is_empty() {
            row.push(Span::styled(piece, style));
        }
    }
    rows.push(row);
    rows
}

/// The cells `row` takes.
#[must_use]
pub fn width(row: &[Span<'_>]) -> usize {
    row.iter().map(|s| s.content.width()).sum()
}

/// `text` cut to `room` cells from the left, marked with `…` when cut.
#[must_use]
pub fn tail(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_owned();
    }
    if room == 0 {
        return String::new();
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
    kept.reverse();
    format!("…{}", kept.concat())
}

/// `text` cut to `room` cells from the right, marked with `…` when cut.
#[must_use]
pub fn head(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_owned();
    }
    if room == 0 {
        return String::new();
    }
    let mut kept = String::new();
    let mut used = 1;
    for g in text.graphemes(true) {
        if used + g.width() > room {
            break;
        }
        used += g.width();
        kept.push_str(g);
    }
    format!("{kept}…")
}

/// The cells of `text` from `skip` on, at most `room` of them, cut
/// between graphemes (a wide one cut by `skip` is left out).
#[must_use]
pub fn window(text: &str, skip: usize, room: usize) -> String {
    let mut at = 0;
    let mut kept = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        let w = g.width();
        if at < skip {
            at += w;
            continue;
        }
        if used + w > room {
            break;
        }
        used += w;
        kept.push_str(g);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| r.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn words_break_at_spaces_and_drop_them() {
        let rows = words(vec![Span::raw("the quick brown fox")], 10);
        assert_eq!(text(&rows), ["the quick", "brown fox"]);
    }

    #[test]
    fn a_long_word_breaks_between_graphemes() {
        let rows = words(vec![Span::raw("ab 你好世界很长")], 6);
        assert_eq!(text(&rows), ["ab 你", "好世界", "很长"]);
    }

    #[test]
    fn code_keeps_its_spaces() {
        let rows = hard(vec![Span::raw("    let x = 1;")], 8);
        assert_eq!(text(&rows), ["    let ", "x = 1;"]);
    }

    #[test]
    fn a_tail_keeps_the_end() {
        assert_eq!(tail("/home/me/src/app", 8), "…src/app");
        assert_eq!(tail("short", 8), "short");
        assert_eq!(tail("anything", 0), "");
    }
}
