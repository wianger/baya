//! An agent's Markdown, laid out for the terminal.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr as _;

use crate::highlight::{self, Highlighter};
use crate::wrap::{self, Row};

/// Where a list item's first block still has to show its marker.
struct List {
    /// The next number, for an ordered list.
    next: Option<u64>,
    /// The marker's width: what the item's other lines are indented by.
    indent: usize,
}

struct Table {
    rows: Vec<Vec<Row>>,
    row: Vec<Row>,
    cell: Row,
    head: usize,
}

struct Writer<'h> {
    width: usize,
    highlighter: &'h mut Highlighter,
    key: &'h str,
    out: Vec<Line<'static>>,
    /// The inline text of the block being read.
    spans: Row,
    styles: Vec<Style>,
    quotes: usize,
    lists: Vec<List>,
    /// The marker the current item's first line still owes.
    marker: Option<String>,
    links: Vec<String>,
    code: Option<(String, String)>,
    codes: usize,
    table: Option<Table>,
    gap: bool,
}

const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// `text` with each mark of the Windows paths in its prose escaped, so
/// Markdown shows them as written: `C:\Users\x\.pi` would lose the
/// backslash before `.` as an escape, and `\_a_` would be emphasis. A
/// path is a drive (`C:\`) or a share (`\\host\`) and runs to whitespace,
/// or past a space into a word that has a backslash too.
/// Only paths that start in prose: code, link destinations and escapes
/// elsewhere are left as written.
#[must_use]
pub fn literal_paths(text: &str) -> std::borrow::Cow<'_, str> {
    let starts = path_starts(text);
    if starts.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    // Where prose is: text outside code blocks.
    let mut prose = Vec::new();
    let mut in_code = 0usize;
    for (event, range) in Parser::new_ext(text, OPTIONS).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code += 1,
            Event::End(TagEnd::CodeBlock) => in_code = in_code.saturating_sub(1),
            Event::Text(_) if in_code == 0 => prose.push(range),
            _ => {}
        }
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut at = 0;
    for start in starts {
        // A share's leading `\\` is one escape, told from its second byte.
        let in_prose = prose
            .iter()
            .any(|r| r.contains(&start) || r.contains(&(start + 1)));
        if start < at || !in_prose {
            continue;
        }
        let end = path_end(text, start);
        out.push_str(&text[at..start]);
        // Each mark escaped: the path shows as written, none of it read as
        // Markdown.
        for c in text[start..end].chars() {
            if c.is_ascii_punctuation() {
                out.push('\\');
            }
            out.push(c);
        }
        at = end;
    }
    out.push_str(&text[at..]);
    std::borrow::Cow::Owned(out)
}

/// Where paths may start in `text`: a drive letter before `:\`, or `\\`
/// before a host name, neither inside a word.
fn path_starts(text: &str) -> Vec<usize> {
    let b = text.as_bytes();
    let word = |i: usize| i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'\\');
    (0..b.len())
        .filter(|&i| {
            let drive = b[i].is_ascii_alphabetic()
                && b.get(i + 1) == Some(&b':')
                && b.get(i + 2) == Some(&b'\\');
            let share = b[i] == b'\\'
                && b.get(i + 1) == Some(&b'\\')
                && b.get(i + 2).is_some_and(u8::is_ascii_alphanumeric);
            (drive || share) && !word(i)
        })
        .collect()
}

/// Where the path starting at `start` ends.
fn path_end(text: &str, start: usize) -> usize {
    let stop = |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '|' | '*' | '?' | '`');
    let mut end = start;
    loop {
        end += text[end..].find(stop).unwrap_or(text.len() - end);
        // A space, then a word with a backslash: still the path.
        let rest = &text[end..];
        let Some(next) = rest.strip_prefix(' ') else {
            return end;
        };
        let word = next.find(stop).map_or(next, |n| &next[..n]);
        if word.is_empty() || !word.contains('\\') {
            return end;
        }
        end += 1;
    }
}

/// Lays `text` out in `width` cells. `key` names the text across calls,
/// so its code blocks are highlighted incrementally as it grows.
#[must_use]
pub fn render(
    text: &str,
    width: u16,
    highlighter: &mut Highlighter,
    key: &str,
) -> Vec<Line<'static>> {
    let mut writer = Writer {
        width: usize::from(width.max(8)),
        highlighter,
        key,
        out: Vec::new(),
        spans: Vec::new(),
        styles: Vec::new(),
        quotes: 0,
        lists: Vec::new(),
        marker: None,
        links: Vec::new(),
        code: None,
        codes: 0,
        table: None,
        gap: false,
    };
    let text = literal_paths(text);
    for event in Parser::new_ext(&text, OPTIONS) {
        writer.event(event);
    }
    writer.flush();
    writer.out
}

impl Writer<'_> {
    fn style(&self) -> Style {
        self.styles
            .iter()
            .fold(Style::new(), |all, s| all.patch(*s))
    }

    fn quote_prefix(&self) -> Span<'static> {
        Span::styled("│ ".repeat(self.quotes), Style::new().fg(Color::DarkGray))
    }

    /// The prefixes of a block's first line and of the rest.
    fn prefixes(&mut self) -> (Row, Row) {
        let indent: usize = self.lists.iter().map(|l| l.indent).sum();
        let rest = vec![self.quote_prefix(), Span::raw(" ".repeat(indent))];
        let first = match self.marker.take() {
            Some(marker) => {
                let before = indent - self.lists.last().map_or(0, |l| l.indent);
                vec![
                    self.quote_prefix(),
                    Span::raw(" ".repeat(before)),
                    Span::styled(marker, Style::new().fg(Color::Cyan)),
                ]
            }
            None => rest.clone(),
        };
        (first, rest)
    }

    /// Starts a block: a blank line after the one before, unless inside a
    /// tight list item.
    fn open(&mut self) {
        if self.gap && !self.out.is_empty() {
            self.out.push(Line::from(vec![self.quote_prefix()]));
        }
        self.gap = false;
    }

    /// Lays out the inline text read so far as one block.
    fn flush(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        let (first, rest) = self.prefixes();
        let room = self
            .width
            .saturating_sub(wrap::width(&rest).max(wrap::width(&first)));
        for (i, row) in wrap::words(&spans, room).into_iter().enumerate() {
            let mut line = if i == 0 { first.clone() } else { rest.clone() };
            line.extend(row);
            self.out.push(Line::from(line));
        }
    }

    fn push(&mut self, text: String, extra: Style) {
        let style = self.style().patch(extra);
        if let Some(table) = &mut self.table {
            table.cell.push(Span::styled(text, style));
        } else {
            self.spans.push(Span::styled(text, style));
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match &mut self.code {
                Some((_, code)) => code.push_str(&text),
                None => self.push(text.into_string(), Style::new()),
            },
            Event::Code(code) => {
                self.push(code.into_string(), Style::new().fg(Color::Yellow));
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.push(math.into_string(), Style::new().fg(Color::Yellow));
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                self.push(
                    html.trim_end_matches('\n').to_owned(),
                    Style::new().fg(Color::DarkGray),
                );
            }
            Event::FootnoteReference(name) => {
                self.push(format!("[^{name}]"), Style::new().fg(Color::DarkGray));
            }
            Event::SoftBreak => self.push(" ".to_owned(), Style::new()),
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.flush();
                self.open();
                let (first, _) = self.prefixes();
                let room = self.width.saturating_sub(wrap::width(&first));
                let mut line = first;
                line.push(Span::styled(
                    "─".repeat(room),
                    Style::new().fg(Color::DarkGray),
                ));
                self.out.push(Line::from(line));
                self.gap = true;
            }
            Event::TaskListMarker(done) => {
                let (mark, style) = if done {
                    ("☒ ", Style::new().fg(Color::Green))
                } else {
                    ("☐ ", Style::new())
                };
                self.push(mark.to_owned(), style);
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.open(),
            Tag::Heading { level, .. } => {
                self.flush();
                self.open();
                self.styles.push(match level {
                    HeadingLevel::H1 => Style::new()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                    HeadingLevel::H2 => Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                    _ => Style::new().add_modifier(Modifier::BOLD),
                });
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.open();
                self.quotes += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.open();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info.into_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                self.flush();
                if self.lists.is_empty() {
                    self.open();
                }
                self.lists.push(List {
                    next: start,
                    indent: 0,
                });
            }
            Tag::Item => {
                self.flush();
                if let Some(list) = self.lists.last_mut() {
                    let marker = match &mut list.next {
                        Some(n) => {
                            let marker = format!("{n}. ");
                            *n += 1;
                            marker
                        }
                        None => "• ".to_owned(),
                    };
                    list.indent = marker.width();
                    self.marker = Some(marker);
                }
            }
            Tag::Emphasis => self
                .styles
                .push(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong | Tag::TableHead => {
                self.styles.push(Style::new().add_modifier(Modifier::BOLD));
            }
            Tag::Strikethrough => self
                .styles
                .push(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.links.push(dest_url.into_string());
                self.styles.push(
                    Style::new()
                        .fg(Color::Blue)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Tag::Image { dest_url, .. } => {
                self.links.push(dest_url.into_string());
                self.push("[image: ".to_owned(), Style::new().fg(Color::DarkGray));
                self.styles.push(Style::new().fg(Color::DarkGray));
            }
            Tag::Table(_) => {
                self.flush();
                self.open();
                self.table = Some(Table {
                    rows: Vec::new(),
                    row: Vec::new(),
                    cell: Vec::new(),
                    head: 0,
                });
            }
            Tag::FootnoteDefinition(name) => {
                self.flush();
                self.open();
                self.push(format!("[^{name}]: "), Style::new().fg(Color::DarkGray));
            }
            Tag::TableRow
            | Tag::TableCell
            | Tag::HtmlBlock
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::FootnoteDefinition | TagEnd::HtmlBlock => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
                self.gap = true;
            }
            TagEnd::CodeBlock => {
                if let Some((lang, code)) = self.code.take() {
                    self.code_block(&lang, &code);
                }
                self.gap = true;
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.gap = true;
                }
            }
            TagEnd::Item => {
                self.flush();
                self.marker = None;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::TableHead => {
                self.styles.pop();
                if tag == TagEnd::TableHead
                    && let Some(table) = &mut self.table
                {
                    table.rows.push(std::mem::take(&mut table.row));
                    table.head = table.rows.len();
                }
            }
            TagEnd::Link => {
                self.styles.pop();
                let url = self.links.pop().unwrap_or_default();
                let shown: String = self.spans.iter().map(|s| s.content.as_ref()).collect();
                if !url.is_empty() && !shown.ends_with(&url) {
                    self.push(format!(" ({url})"), Style::new().fg(Color::DarkGray));
                }
            }
            TagEnd::Image => {
                self.styles.pop();
                self.links.pop();
                self.push("]".to_owned(), Style::new().fg(Color::DarkGray));
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    let cell = std::mem::take(&mut table.cell);
                    table.row.push(cell);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table(table);
                }
                self.gap = true;
            }
            TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn code_block(&mut self, lang: &str, code: &str) {
        let code = code.strip_suffix('\n').unwrap_or(code);
        let key = format!("{}/{}", self.key, self.codes);
        self.codes += 1;
        let lines = match highlight::find(lang) {
            Some(found) => self.highlighter.highlight(&key, found, code),
            None => highlight::plain(code),
        };
        let (first, rest) = self.prefixes();
        let bar = Span::styled("▎ ", Style::new().fg(Color::DarkGray));
        let room = self
            .width
            .saturating_sub(wrap::width(&rest).max(wrap::width(&first)) + 2);
        if !lang.is_empty() {
            let mut label = first.clone();
            label.push(Span::styled(
                lang.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                Style::new()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            ));
            self.out.push(Line::from(label));
        }
        let mut leading = (lang.is_empty()).then_some(first);
        for line in lines {
            for row in wrap::hard(line, room) {
                let mut out = leading.take().unwrap_or_else(|| rest.clone());
                out.push(bar.clone());
                out.extend(row);
                self.out.push(Line::from(out));
            }
        }
    }

    fn table(&mut self, table: Table) {
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut widths = vec![0; columns];
        for row in &table.rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(wrap::width(cell));
            }
        }
        let (first, rest) = self.prefixes();
        let room = self.width.saturating_sub(wrap::width(&rest));
        let grid = widths.iter().sum::<usize>() + 3 * columns.saturating_sub(1);
        let mut leading = Some(first);
        let mut emit = |out: &mut Vec<Line<'static>>, row: Row| {
            let mut line = leading.take().unwrap_or_else(|| rest.clone());
            line.extend(row);
            out.push(Line::from(line));
        };
        let separator = Style::new().fg(Color::DarkGray);
        if grid <= room {
            for (r, row) in table.rows.into_iter().enumerate() {
                let mut line: Row = Vec::new();
                for (i, cell) in row.into_iter().enumerate() {
                    if i > 0 {
                        line.push(Span::styled(" │ ", separator));
                    }
                    let pad = widths[i] - wrap::width(&cell);
                    line.extend(cell);
                    line.push(Span::raw(" ".repeat(pad)));
                }
                emit(&mut self.out, line);
                if r + 1 == table.head {
                    let rule = widths
                        .iter()
                        .map(|w| "─".repeat(*w))
                        .collect::<Vec<_>>()
                        .join("─┼─");
                    emit(&mut self.out, vec![Span::styled(rule, separator)]);
                }
            }
        } else {
            // Too wide for a grid: each row as wrapped text.
            for row in table.rows {
                let mut spans: Row = Vec::new();
                for (i, cell) in row.into_iter().enumerate() {
                    if i > 0 {
                        spans.push(Span::styled(" │ ", separator));
                    }
                    spans.extend(cell);
                }
                for wrapped in wrap::words(&spans, room) {
                    emit(&mut self.out, wrapped);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str, width: u16) -> Vec<String> {
        render(text, width, &mut Highlighter::default(), "t")
            .iter()
            .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn paragraphs_wrap_with_a_blank_line_between() {
        assert_eq!(
            shown("one two three four\n\nfive", 10),
            ["one two", "three four", "", "five"]
        );
    }

    #[test]
    fn nested_lists_hang_their_lines() {
        assert_eq!(
            shown(
                "1. first item here\n2. second\n   - inner one\n- [x] done",
                16
            ),
            [
                "1. first item",
                "   here",
                "2. second",
                "   • inner one",
                "",
                "• ☒ done"
            ]
        );
    }

    #[test]
    fn quotes_carry_their_bar() {
        assert_eq!(shown("> a quoted line", 12), ["│ a quoted", "│ line"]);
    }

    #[test]
    fn code_keeps_its_layout_under_a_label() {
        assert_eq!(
            shown("```rust\nfn main() {\n    go();\n}\n```", 30),
            ["rust", "▎ fn main() {", "▎     go();", "▎ }"]
        );
    }

    #[test]
    fn code_is_highlighted() {
        let lines = render(
            "```py\nimport os\n```",
            30,
            &mut Highlighter::default(),
            "t",
        );
        let import = lines[1]
            .spans
            .iter()
            .find(|s| s.content == "import")
            .unwrap();
        assert_eq!(import.style.fg, Some(Color::Magenta));
    }

    #[test]
    fn links_show_where_they_go() {
        assert_eq!(
            shown("see [docs](https://x.dev)", 40),
            ["see docs (https://x.dev)"]
        );
        assert_eq!(shown("<https://x.dev>", 40), ["https://x.dev"]);
    }

    #[test]
    fn tables_line_up_or_fall_back_to_rows() {
        let table = "| a | long header |\n|---|---|\n| 1 | 2 |";
        assert_eq!(
            shown(table, 40),
            ["a │ long header", "──┼────────────", "1 │ 2          "]
        );
        assert_eq!(shown(table, 10), ["a │ long", "header", "1 │ 2"]);
    }
}

#[cfg(test)]
mod path_tests {
    /// Every case of the shared fixture shows what it must.
    #[test]
    fn windows_paths_show_as_written() {
        let cases = include_str!("../../../contracts/markdown-paths.txt");
        let mut highlighter = crate::highlight::Highlighter::default();
        for case in cases
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
        {
            let (source, shows) = case.split_once('\t').expect("source TAB shows");
            let source = source.replace('⏎', "\n");
            let lines = super::render(&source, 200, &mut highlighter, "case");
            let text: String = lines
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains(shows),
                "{source:?} shows {text:?}, not {shows:?}"
            );
        }
    }
}
