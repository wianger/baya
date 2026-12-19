//! Breaking styled text into rows of a given width in cells.

use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

/// One row of styled text.
pub type Row = Vec<Span<'static>>;

/// Word-wraps `spans` to `width` cells, as one paragraph: rows break only
/// where Unicode's line breaking (UAX #14) allows, across styles, so
/// closing punctuation stays with what it closes (`word,` and `中文，`)
/// and opening punctuation with what it opens. A piece longer than a row
/// is broken between graphemes (UAX #29, across styles too), which is how
/// the rules give way at a width too small to keep them. Spaces where a
/// row breaks are dropped; a line break in the text ends a row.
#[must_use]
pub fn words(spans: &[Span<'_>], width: usize) -> Vec<Row> {
    let width = width.max(1);
    let mut text = String::new();
    let mut styles = Vec::with_capacity(spans.len());
    for span in spans {
        let start = text.len();
        text.push_str(&span.content);
        styles.push((start..text.len(), span.style));
    }
    let mut rows: Vec<std::ops::Range<usize>> = Vec::new();
    let mut row = 0..0;
    let mut used = 0;
    let mut from = 0;
    for (at, chance) in unicode_linebreak::linebreaks(&text) {
        let piece = &text[from..at];
        let mandatory = chance == unicode_linebreak::BreakOpportunity::Mandatory;
        // What counts is the piece without its spaces and line break: they
        // may hang past the row's end, where they are dropped.
        let kept = piece.trim_end_matches(char::is_whitespace);
        let w = kept.width();
        if used + w > width && used > 0 {
            rows.push(row.start..trimmed(&text, row.clone()));
            row = from..from;
            used = 0;
        }
        if w > width {
            // Longer than a row: between graphemes, the rows it fills.
            for (offset, g) in kept.grapheme_indices(true) {
                let gw = g.width();
                if used + gw > width && used > 0 {
                    rows.push(row.clone());
                    row = from + offset..from + offset;
                    used = 0;
                }
                row.end = from + offset + g.len();
                used += gw;
            }
            // Its spaces stay on the row it ends, and take their cells
            // there unless the row breaks after them.
            row.end = at;
            used += piece.trim_end_matches(['\n', '\r']).width() - w;
        } else {
            row.end = at;
            used += piece.trim_end_matches(['\n', '\r']).width();
        }
        if mandatory && at < text.len() {
            rows.push(row.start..trimmed(&text, row.clone()));
            row = at..at;
            used = 0;
        }
        from = at;
    }
    rows.push(row.start..trimmed(&text, row.clone()));
    rows.into_iter()
        .map(|range| {
            styles
                .iter()
                .filter_map(|(span, style)| {
                    let start = span.start.max(range.start);
                    let end = span.end.min(range.end);
                    (start < end).then(|| Span::styled(text[start..end].to_owned(), *style))
                })
                .collect()
        })
        .collect()
}

/// Where `range` of `text` ends once the spaces and line break where it
/// broke are dropped.
fn trimmed(text: &str, range: std::ops::Range<usize>) -> usize {
    range.start + text[range].trim_end_matches(char::is_whitespace).len()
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

/// `text` cut to `room` cells in its middle, marked with `…` where cut:
/// a path keeps its first folders and its file name.
#[must_use]
pub fn middle(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_owned();
    }
    if room < 3 {
        return head(text, room);
    }
    // A path's file name kept whole when it leaves room for a start: the
    // name tells files apart. Otherwise the end gets the larger half.
    let name = text.rfind(['/', '\\']).map_or(0, |at| text[at..].width());
    let end = if name > 0 && name + 4 <= room {
        name
    } else {
        room - 1 - (room - 1) / 2
    };
    let start = room - 1 - end;
    let first = head(text, start + 1);
    let first = first.strip_suffix('…').unwrap_or(&first);
    let last = tail(text, end + 1);
    let last = last.strip_prefix('…').unwrap_or(&last);
    format!("{first}…{last}")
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

    fn plain(rows: &[Row]) -> Vec<String> {
        text(rows)
    }

    /// Punctuation that closes stays with what it closes: no row starts
    /// with a comma or a full stop.
    #[test]
    fn closing_punctuation_never_starts_a_row() {
        let line = "It retries on its own, never on a timer. Then it stops.";
        for width in 8..40 {
            let rows = plain(&words(&[Span::raw(line)], width));
            for row in &rows {
                assert!(!row.starts_with([',', '.']), "width {width}: {rows:?}");
                assert!(row.width() <= width, "width {width}: {rows:?}");
            }
            assert_eq!(rows.join(" "), line, "width {width}");
        }
    }

    /// CJK: `，。」）` never start a row and `「（` never end one, whatever
    /// the styles around them.
    #[test]
    fn cjk_punctuation_stays_with_its_words_across_styles() {
        let spans = vec![
            Span::raw("他说「这是"),
            Span::styled("重要的", ratatui::style::Style::new().bold()),
            Span::raw("」，然后（又）走了。再见。"),
        ];
        let whole: String = spans.iter().map(|s| s.content.as_ref()).collect();
        // From 6 cells, the widest piece that may not be broken (`的」，`).
        for width in 6..20 {
            let rows = plain(&words(&spans, width));
            for row in &rows {
                assert!(
                    !row.starts_with(['，', '。', '」', '）']),
                    "width {width}: {rows:?}"
                );
                assert!(!row.ends_with(['「', '（']), "width {width}: {rows:?}");
                assert!(row.width() <= width, "width {width}: {rows:?}");
            }
            assert_eq!(rows.concat(), whole, "width {width}");
        }
        // The bold part keeps its style wherever it lands.
        let rows = words(&spans, 6);
        let bold: String = rows
            .iter()
            .flatten()
            .filter(|s| {
                s.style
                    .add_modifier
                    .contains(ratatui::style::Modifier::BOLD)
            })
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(bold, "重要的");
    }

    /// A grapheme made across styles (a letter and its combining mark, an
    /// emoji and its modifier) is never split, even when a word is broken.
    #[test]
    fn a_grapheme_across_styles_is_never_split() {
        let spans = vec![
            Span::raw("abcde"),
            Span::styled("\u{301}fgh👍", ratatui::style::Style::new().bold()),
            Span::raw("\u{1F3FD}ij"),
        ];
        for width in 1..8 {
            let rows = plain(&words(&spans, width));
            for row in &rows {
                assert!(!row.starts_with('\u{301}'), "width {width}: {rows:?}");
                assert!(!row.starts_with('\u{1F3FD}'), "width {width}: {rows:?}");
            }
        }
    }

    /// At a width too small for the rules, text is still all there, every
    /// row within the width (a wide character alone on its row).
    #[test]
    fn tiny_widths_give_way_and_lose_nothing() {
        let line = "a, 中文，「b」 c.";
        for width in 1..=2 {
            let rows = plain(&words(&[Span::raw(line)], width));
            assert_eq!(
                rows.concat().replace(' ', ""),
                line.replace(' ', ""),
                "width {width}: {rows:?}"
            );
            for row in &rows {
                assert!(row.width() <= width.max(2), "width {width}: {rows:?}");
            }
        }
    }

    /// A line break in the text ends a row.
    #[test]
    fn a_line_break_ends_a_row() {
        let rows = plain(&words(&[Span::raw("one\ntwo three")], 40));
        assert_eq!(rows, ["one", "two three"]);
    }

    /// Cut in the middle: the first folders and the name kept, the name
    /// given the larger half, wide characters never split.
    #[test]
    fn a_path_is_cut_in_its_middle() {
        let path = "/home/someone/.local/share/collie/desktop/saved/1734567890123.txt";
        assert_eq!(middle(path, 200), path);
        let cut = middle(path, 30);
        assert_eq!(cut.width(), 30);
        assert!(cut.starts_with("/home/some"), "{cut}");
        assert!(cut.ends_with("1734567890123.txt"), "{cut}");
        assert_eq!(cut.matches('…').count(), 1);
        let wide = middle("文件夹/文件夹/文件夹/名字.txt", 14);
        assert!(wide.width() <= 14, "{wide}");
        assert!(wide.ends_with("名字.txt"), "{wide}");
        assert_eq!(middle(path, 2).width(), 2);
    }

    #[test]
    fn words_break_at_spaces_and_drop_them() {
        let rows = words(&[Span::raw("the quick brown fox")], 10);
        assert_eq!(text(&rows), ["the quick", "brown fox"]);
    }

    /// The spaces after a word broken between graphemes take their cells
    /// on the row it ends: what follows never runs past the width.
    #[test]
    fn a_broken_words_spaces_count_where_it_ends() {
        assert_eq!(
            text(&words(&[Span::raw("abcdef gh")], 4)),
            ["abcd", "ef", "gh"]
        );
        let title = format!("{} yz", "a".repeat(54));
        let rows = words(&[Span::raw(title)], 28);
        assert_eq!(text(&rows).last().map(String::as_str), Some("yz"));
        for text in [
            "abcdef gh",
            "aaaaaaaaa  bb c",
            "你好世界很长 ab",
            "ab 你好世界很长 cd",
            "x\u{1F469}\u{200D}\u{1F4BB}yyyy zz",
        ] {
            for width in 1..12 {
                for row in words(&[Span::raw(text)], width) {
                    // A grapheme wider than the row has it to itself.
                    let alone = plain(std::slice::from_ref(&row))[0].graphemes(true).count() == 1;
                    assert!(
                        super::width(&row) <= width || alone,
                        "{text:?} at {width}: {row:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_long_word_breaks_between_graphemes() {
        let rows = words(&[Span::raw("ab 你好世界很长")], 6);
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
