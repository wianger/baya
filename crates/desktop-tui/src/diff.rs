//! Unified patches, shown inline or side by side, with syntax colours and
//! the changed words picked out.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::highlight::{self, Highlighter};
use crate::wrap::{self, Row};

/// From this many cells on, a patch shows side by side.
pub const SIDE_BY_SIDE: u16 = 120;

/// Below this share of unchanged text, a line pair is not compared word
/// by word: it was rewritten, not edited.
const SIMILAR: f32 = 0.4;

const ADDED: Color = Color::Indexed(22);
const ADDED_WORD: Color = Color::Indexed(28);
const REMOVED: Color = Color::Indexed(52);
const REMOVED_WORD: Color = Color::Indexed(88);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Context,
    Added,
    Removed,
}

#[derive(Debug)]
struct Hunk {
    /// The patch line of its `@@` header.
    at: usize,
    old_start: u32,
    new_start: u32,
    /// What follows the second `@@`: often the enclosing function.
    heading: String,
    lines: Vec<(Kind, String)>,
    /// The patch line of each of `lines`.
    sources: Vec<usize>,
}

#[derive(Debug)]
struct File {
    /// The patch line it starts at.
    at: usize,
    path: String,
    hunks: Vec<Hunk>,
}

/// A hunk range, `-a,b` or `+c,d`: where it starts and how many lines it
/// covers (a missing count is one line).
fn range(text: &str) -> (u32, u32) {
    let mut parts = text.trim_start_matches(['-', '+']).split(',');
    let start = parts.next().and_then(|n| n.parse().ok()).unwrap_or(1);
    let count = parts
        .next()
        .map_or(Some(1), |n| n.parse().ok())
        .unwrap_or(1);
    (start, count)
}

/// Inside a hunk every line belongs to it, whatever it starts with: a
/// removed `-- comment` is `--- comment`, an added `++x` is `+++x`. Only the
/// line counts in the `@@` header say where a hunk ends, so only past them
/// can a line start a file.
fn parse(patch: &str) -> Vec<File> {
    let mut files: Vec<File> = Vec::new();
    // Lines the current hunk still has: old side, new side.
    let mut left = (0u32, 0u32);
    for (n, line) in patch.lines().enumerate() {
        if left != (0, 0) {
            let (kind, text) = match line.as_bytes().first() {
                Some(b'+') => (Kind::Added, &line[1..]),
                Some(b'-') => (Kind::Removed, &line[1..]),
                Some(b' ') => (Kind::Context, &line[1..]),
                // A context line whose space a tool trimmed.
                None => (Kind::Context, ""),
                // `\ No newline at end of file`: about the line before.
                Some(b'\\') => continue,
                // The hunk said more lines than it had: it is over.
                Some(_) => {
                    left = (0, 0);
                    (Kind::Context, "")
                }
            };
            if left != (0, 0) {
                match kind {
                    Kind::Added => left.1 = left.1.saturating_sub(1),
                    Kind::Removed => left.0 = left.0.saturating_sub(1),
                    Kind::Context => {
                        left = (left.0.saturating_sub(1), left.1.saturating_sub(1));
                    }
                }
                if let Some(hunk) = files.last_mut().and_then(|f| f.hunks.last_mut()) {
                    hunk.lines.push((kind, text.to_owned()));
                    hunk.sources.push(n);
                }
                continue;
            }
        }
        if let Some(names) = line.strip_prefix("diff --git ") {
            files.push(File {
                at: n,
                path: names.rsplit(" b/").next().unwrap_or(names).to_owned(),
                hunks: Vec::new(),
            });
        } else if let Some(target) = line.strip_prefix("+++ ") {
            let target = target.strip_prefix("b/").unwrap_or(target);
            match files.last_mut() {
                Some(file) if file.hunks.is_empty() => {
                    if target != "/dev/null" {
                        target.clone_into(&mut file.path);
                    }
                }
                _ => files.push(File {
                    at: n,
                    path: target.to_owned(),
                    hunks: Vec::new(),
                }),
            }
        } else if line.starts_with("--- ") && files.last().is_none_or(|f| !f.hunks.is_empty()) {
            // A patch without `diff --git` lines: the file starts here.
            let source = line[4..].strip_prefix("a/").unwrap_or(&line[4..]);
            files.push(File {
                at: n,
                path: source.to_owned(),
                hunks: Vec::new(),
            });
        } else if let Some(rest) = line.strip_prefix("@@ ") {
            let (ranges, heading) = rest.split_once(" @@").unwrap_or((rest, ""));
            let mut parts = ranges.split_whitespace();
            let (old_start, old_count) = parts.next().map_or((1, 1), range);
            let (new_start, new_count) = parts.next().map_or((1, 1), range);
            left = (old_count, new_count);
            if files.is_empty() {
                files.push(File {
                    at: n,
                    path: String::new(),
                    hunks: Vec::new(),
                });
            }
            if let Some(file) = files.last_mut() {
                file.hunks.push(Hunk {
                    at: n,
                    old_start,
                    new_start,
                    heading: heading.trim().to_owned(),
                    lines: Vec::new(),
                    sources: Vec::new(),
                });
            }
        }
    }
    files
}

/// Splits `spans` so every byte in `ranges` also gets `style` patched in.
fn overlay(spans: Vec<Span<'static>>, ranges: &[std::ops::Range<usize>], style: Style) -> Row {
    if ranges.is_empty() {
        return spans;
    }
    let mut out = Vec::new();
    let mut at = 0;
    for span in spans {
        let text = span.content.as_ref();
        let mut cuts = vec![0, text.len()];
        for r in ranges {
            for edge in [r.start, r.end] {
                if edge > at && edge < at + text.len() && text.is_char_boundary(edge - at) {
                    cuts.push(edge - at);
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for pair in cuts.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            if from == to {
                continue;
            }
            let inside = ranges
                .iter()
                .any(|r| r.start <= at + from && at + to <= r.end);
            let piece = text[from..to].to_owned();
            out.push(if inside {
                Span::styled(piece, span.style.patch(style))
            } else {
                Span::styled(piece, span.style)
            });
        }
        at += text.len();
    }
    out
}

/// The byte ranges that differ between `old` and `new`, word by word, or
/// nothing when they are too different to compare.
fn changed_words(
    old: &str,
    new: &str,
) -> (Vec<std::ops::Range<usize>>, Vec<std::ops::Range<usize>>) {
    let diff = similar::TextDiff::from_unicode_words(old, new);
    if diff.ratio() < SIMILAR {
        return (Vec::new(), Vec::new());
    }
    let (mut olds, mut news) = (Vec::new(), Vec::new());
    for op in diff.ops() {
        match *op {
            similar::DiffOp::Equal { .. } => {}
            similar::DiffOp::Delete {
                old_index, old_len, ..
            } => olds.push(byte_range(&diff, true, old_index, old_len)),
            similar::DiffOp::Insert {
                new_index, new_len, ..
            } => news.push(byte_range(&diff, false, new_index, new_len)),
            similar::DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                olds.push(byte_range(&diff, true, old_index, old_len));
                news.push(byte_range(&diff, false, new_index, new_len));
            }
        }
    }
    (olds, news)
}

/// The bytes the `len` tokens from `index` cover.
fn byte_range(
    diff: &similar::TextDiff<'_, '_, '_, str>,
    old: bool,
    index: usize,
    len: usize,
) -> std::ops::Range<usize> {
    let tokens = if old {
        diff.old_slices()
    } else {
        diff.new_slices()
    };
    let start: usize = tokens[..index].iter().map(|t| t.len()).sum();
    let end = start
        + tokens[index..index + len]
            .iter()
            .map(|t| t.len())
            .sum::<usize>();
    start..end
}

/// One line of a hunk, ready to draw.
struct Shown {
    kind: Kind,
    /// Its number in the file it is shown from: the new file for context.
    number: u32,
    /// Its number in the old file.
    old_number: u32,
    /// Its line in the patch.
    source: usize,
    spans: Row,
}

/// The hunk's lines with syntax colours and the changed words marked.
fn shown(hunk: &Hunk, lang: Option<&'static highlight::Lang>, hl: &mut Highlighter) -> Vec<Shown> {
    // Each side whole, so constructs spanning lines colour right.
    let side = |kinds: [Kind; 2]| -> String {
        hunk.lines
            .iter()
            .filter(|(k, _)| kinds.contains(k))
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let paint = |hl: &mut Highlighter, text: &str| match lang {
        Some(lang) => hl.once(lang, text),
        None => highlight::plain(text),
    };
    let mut old_side = paint(hl, &side([Kind::Context, Kind::Removed])).into_iter();
    let mut new_side = paint(hl, &side([Kind::Context, Kind::Added])).into_iter();
    let (mut old_no, mut new_no) = (hunk.old_start, hunk.new_start);
    let mut out: Vec<Shown> = Vec::new();
    for ((kind, _), &source) in hunk.lines.iter().zip(&hunk.sources) {
        let (spans, number) = match kind {
            Kind::Context => {
                old_side.next();
                (new_side.next().unwrap_or_default(), new_no)
            }
            Kind::Removed => (old_side.next().unwrap_or_default(), old_no),
            Kind::Added => (new_side.next().unwrap_or_default(), new_no),
        };
        match kind {
            Kind::Context => {
                old_no += 1;
                new_no += 1;
            }
            Kind::Removed => old_no += 1,
            Kind::Added => new_no += 1,
        }
        let old_number = match kind {
            Kind::Context => old_no - 1,
            Kind::Removed | Kind::Added => number,
        };
        out.push(Shown {
            kind: *kind,
            number,
            old_number,
            source,
            spans,
        });
    }
    // Pair each run of removed lines with the added run after it.
    let mut i = 0;
    while i < out.len() {
        if out[i].kind != Kind::Removed {
            i += 1;
            continue;
        }
        let removed = i..out[i..]
            .iter()
            .position(|s| s.kind != Kind::Removed)
            .map_or(out.len(), |n| i + n);
        let added = removed.end
            ..out[removed.end..]
                .iter()
                .position(|s| s.kind != Kind::Added)
                .map_or(out.len(), |n| removed.end + n);
        for (o, n) in removed.clone().zip(added.clone()) {
            let text = |s: &Shown| {
                s.spans
                    .iter()
                    .map(|x| x.content.as_ref())
                    .collect::<String>()
            };
            let (olds, news) = changed_words(&text(&out[o]), &text(&out[n]));
            let emphasis = |bg| Style::new().bg(bg).add_modifier(Modifier::BOLD);
            out[o].spans = overlay(
                std::mem::take(&mut out[o].spans),
                &olds,
                emphasis(REMOVED_WORD),
            );
            out[n].spans = overlay(
                std::mem::take(&mut out[n].spans),
                &news,
                emphasis(ADDED_WORD),
            );
        }
        i = added.end.max(removed.end);
    }
    out
}

fn tint(kind: Kind) -> (Style, &'static str) {
    match kind {
        Kind::Context => (Style::new(), " "),
        Kind::Added => (Style::new().bg(ADDED), "+"),
        Kind::Removed => (Style::new().bg(REMOVED), "-"),
    }
}

/// A line's rows in `width` cells: number, marker, code, tinted to the end.
fn rows(line: &Shown, digits: usize, width: usize) -> Vec<Row> {
    let (style, marker) = tint(line.kind);
    let gutter = digits + 3;
    let room = width.saturating_sub(gutter).max(1);
    let code: Row = line
        .spans
        .iter()
        .map(|s| Span::styled(s.content.clone(), style.patch(s.style)))
        .collect();
    wrap::hard(code, room)
        .into_iter()
        .enumerate()
        .map(|(i, mut row)| {
            let number = if i == 0 {
                format!("{:>digits$} ", line.number)
            } else {
                " ".repeat(digits + 1)
            };
            let mut out = vec![
                Span::styled(number, Style::new().fg(Color::DarkGray)),
                Span::styled(format!("{marker} "), style.add_modifier(Modifier::BOLD)),
            ];
            let used = wrap::width(&row);
            out.append(&mut row);
            out.push(Span::styled(" ".repeat(room.saturating_sub(used)), style));
            out
        })
        .collect()
}

fn blank(width: usize) -> Row {
    vec![Span::raw(" ".repeat(width))]
}

/// A patch laid out: its rows, and where each piece of it starts.
#[derive(Debug, Default)]
pub struct Laid {
    pub lines: Vec<Line<'static>>,
    /// The patch line each piece shows and its first row, in order:
    /// file and hunk headers, lines, or side-by-side pairs.
    pub starts: Vec<(usize, usize)>,
}

/// Lays `patch` out in `width` cells.
#[must_use]
pub fn render(patch: &str, width: u16, hl: &mut Highlighter) -> Vec<Line<'static>> {
    lay(patch, width, hl).lines
}

/// Lays `patch` out in `width` cells, saying where each piece starts.
#[must_use]
pub fn lay(patch: &str, width: u16, hl: &mut Highlighter) -> Laid {
    let mut out = Laid::default();
    let width = usize::from(width.max(1));
    let side_by_side = width >= usize::from(SIDE_BY_SIDE);
    for file in parse(patch) {
        let lang = highlight::for_file(&file.path);
        let (adds, removes) =
            file.hunks
                .iter()
                .flat_map(|h| &h.lines)
                .fold((0, 0), |(a, r), (k, _)| match k {
                    Kind::Added => (a + 1, r),
                    Kind::Removed => (a, r + 1),
                    Kind::Context => (a, r),
                });
        out.starts.push((file.at, out.lines.len()));
        out.lines.push(Line::from(vec![
            Span::styled(file.path.clone(), Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(format!("  +{adds}"), Style::new().fg(Color::Green)),
            Span::styled(format!(" -{removes}"), Style::new().fg(Color::Red)),
        ]));
        let highest = file
            .hunks
            .iter()
            .map(|h| h.old_start.max(h.new_start) + u32::try_from(h.lines.len()).unwrap_or(0))
            .max()
            .unwrap_or(1);
        let digits = highest.to_string().len();
        for (n, hunk) in file.hunks.iter().enumerate() {
            if n > 0 || !hunk.heading.is_empty() {
                out.starts.push((hunk.at, out.lines.len()));
                out.lines.push(Line::from(Span::styled(
                    format!("{:>digits$}  ⋯ {}", "", hunk.heading),
                    Style::new().fg(Color::DarkGray),
                )));
            }
            let lines = shown(hunk, lang, hl);
            if side_by_side {
                side_by_side_rows(&lines, digits, width, &mut out);
            } else {
                for line in &lines {
                    out.starts.push((line.source, out.lines.len()));
                    out.lines
                        .extend(rows(line, digits, width).into_iter().map(Line::from));
                }
            }
        }
    }
    out
}

fn side_by_side_rows(lines: &[Shown], digits: usize, width: usize, out: &mut Laid) {
    let half = (width - 1) / 2;
    let divider = Span::styled("│", Style::new().fg(Color::DarkGray));
    let mut pair = |source: usize, left: Vec<Row>, right: Vec<Row>| {
        out.starts.push((source, out.lines.len()));
        let height = left.len().max(right.len());
        let (mut left, mut right) = (left.into_iter(), right.into_iter());
        for _ in 0..height {
            let mut line = left.next().unwrap_or_else(|| blank(half));
            line.push(divider.clone());
            line.extend(right.next().unwrap_or_else(|| blank(half)));
            out.lines.push(Line::from(line));
        }
    };
    let mut i = 0;
    while i < lines.len() {
        match lines[i].kind {
            Kind::Context => {
                let old = Shown {
                    kind: Kind::Context,
                    number: lines[i].old_number,
                    old_number: lines[i].old_number,
                    source: lines[i].source,
                    spans: lines[i].spans.clone(),
                };
                pair(
                    lines[i].source,
                    rows(&old, digits, half),
                    rows(&lines[i], digits, half),
                );
                i += 1;
            }
            Kind::Removed | Kind::Added => {
                let end = lines[i..]
                    .iter()
                    .position(|l| l.kind == Kind::Context)
                    .map_or(lines.len(), |n| i + n);
                let removed: Vec<&Shown> = lines[i..end]
                    .iter()
                    .filter(|l| l.kind == Kind::Removed)
                    .collect();
                let added: Vec<&Shown> = lines[i..end]
                    .iter()
                    .filter(|l| l.kind == Kind::Added)
                    .collect();
                for k in 0..removed.len().max(added.len()) {
                    // A pair is where its first line is.
                    let source = removed.get(k).or(added.get(k)).map_or(0, |l| l.source);
                    pair(
                        source,
                        removed
                            .get(k)
                            .map_or_else(Vec::new, |l| rows(l, digits, half)),
                        added
                            .get(k)
                            .map_or_else(Vec::new, |l| rows(l, digits, half)),
                    );
                }
                i = end;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/src/lib.rs b/src/lib.rs
index 1..2 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,3 +10,3 @@ fn main() {
     let a = 1;
-    let total = a + 2;
+    let total = a + 3;
     done();
";

    fn text(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .map(|s| s.trim_end().to_owned())
            .collect()
    }

    #[test]
    fn inline_shows_numbers_markers_and_counts() {
        let lines = render(PATCH, 60, &mut Highlighter::default());
        assert_eq!(
            text(&lines),
            [
                "src/lib.rs  +1 -1",
                "    ⋯ fn main() {",
                "10       let a = 1;",
                "11 -     let total = a + 2;",
                "11 +     let total = a + 3;",
                "12       done();",
            ]
        );
    }

    #[test]
    fn only_the_changed_word_is_picked_out() {
        let lines = render(PATCH, 60, &mut Highlighter::default());
        let picked = |line: &Line<'static>, bg| {
            line.spans
                .iter()
                .filter(|s| s.style.bg == Some(bg) && s.style.add_modifier.contains(Modifier::BOLD))
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(picked(&lines[3], REMOVED_WORD), "2");
        assert_eq!(picked(&lines[4], ADDED_WORD), "3");
    }

    #[test]
    fn rewritten_lines_are_not_compared_word_by_word() {
        let (olds, news) = changed_words("let x = compute(a, b);", "return Err(nothing_alike);");
        assert!(olds.is_empty() && news.is_empty());
    }

    #[test]
    fn wide_panes_put_the_sides_next_to_each_other() {
        let lines = render(PATCH, 130, &mut Highlighter::default());
        let rows = text(&lines);
        let changed = rows.iter().find(|r| r.contains("a + 2")).unwrap();
        assert!(changed.contains("a + 3"), "{rows:#?}");
        assert!(changed.contains('│'));
    }

    #[test]
    fn code_in_a_patch_is_highlighted_by_its_path() {
        let lines = render(PATCH, 60, &mut Highlighter::default());
        let keyword = lines[2].spans.iter().find(|s| s.content == "let").unwrap();
        assert_eq!(keyword.style.fg, Some(Color::Magenta));
    }

    #[test]
    fn a_patch_without_git_headers_still_names_its_file() {
        let patch = "--- a/notes.txt\n+++ b/notes.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let rows = text(&render(patch, 60, &mut Highlighter::default()));
        assert_eq!(rows, ["notes.txt  +1 -1", "1 - old", "1 + new"]);
    }

    /// Every line of every hunk, as (kind, text), file by file.
    fn parsed(patch: &str) -> Vec<(String, Vec<(Kind, String)>)> {
        parse(patch)
            .into_iter()
            .map(|f| (f.path, f.hunks.into_iter().flat_map(|h| h.lines).collect()))
            .collect()
    }

    #[test]
    fn lines_that_look_like_headers_inside_a_hunk_stay_in_it() {
        let patch = "\
diff --git a/conf.yml b/conf.yml
--- a/conf.yml
+++ b/conf.yml
@@ -1,5 +1,4 @@
---
-- old comment
+++ new
 keep

-x
+y
diff --git a/next.rs b/next.rs
--- a/next.rs
+++ b/next.rs
@@ -1 +1 @@
-a
\\ No newline at end of file
+b
";
        let files = parsed(patch);
        assert_eq!(files.len(), 2, "{files:#?}");
        assert_eq!(files[0].0, "conf.yml");
        assert_eq!(
            files[0].1,
            [
                (Kind::Removed, "--".to_owned()),
                (Kind::Removed, "- old comment".to_owned()),
                (Kind::Added, "++ new".to_owned()),
                (Kind::Context, "keep".to_owned()),
                (Kind::Context, String::new()),
                (Kind::Removed, "x".to_owned()),
                (Kind::Added, "y".to_owned()),
            ]
        );
        assert_eq!(files[1].0, "next.rs");
        assert_eq!(
            files[1].1,
            [
                (Kind::Removed, "a".to_owned()),
                (Kind::Added, "b".to_owned())
            ]
        );
    }
}
