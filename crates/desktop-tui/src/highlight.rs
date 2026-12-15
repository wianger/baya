//! Highlighted code for the terminal: [`code_highlight`]'s classes in the
//! terminal's own 16 colours, so the user's palette decides how they look.

use code_highlight::{Class, Span as Classed};
pub use code_highlight::{Lang, find, for_file};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

/// Highlighted code: per line, its spans.
pub type Lines = Vec<Vec<Span<'static>>>;

/// Highlights code, keeping each block's tree to parse its growth only.
#[derive(Debug, Default)]
pub struct Highlighter(code_highlight::Highlighter);

impl Highlighter {
    /// `code` in `lang`, split into lines of styled spans. `key` names the
    /// block across calls; code that extends what `key` last held is
    /// parsed incrementally.
    pub fn highlight(&mut self, key: &str, lang: &'static Lang, code: &str) -> Lines {
        paint(code, &self.0.highlight(key, lang, code))
    }

    /// `code` in `lang`, parsed afresh and not kept.
    pub fn once(&mut self, lang: &'static Lang, code: &str) -> Lines {
        paint(code, &self.0.once(lang, code))
    }

    /// Forgets blocks not in `keep`.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.0.retain(keep);
    }
}

/// How a class looks in the terminal.
fn style(class: Class) -> Style {
    let style = Style::new();
    match class {
        Class::Keyword => style.fg(Color::Magenta),
        Class::Key | Class::Function => style.fg(Color::Blue),
        Class::String | Class::Inserted => style.fg(Color::Green),
        Class::Comment => style.fg(Color::DarkGray).add_modifier(Modifier::ITALIC),
        Class::Type => style.fg(Color::Yellow),
        Class::Constant => style.fg(Color::Cyan),
        Class::Property | Class::Deleted => style.fg(Color::Red),
        Class::Operator => style.fg(Color::LightMagenta),
        Class::Punctuation => style.fg(Color::Gray),
    }
}

/// `code` without styles, by line.
#[must_use]
pub fn plain(code: &str) -> Lines {
    code.split('\n')
        .map(|line| vec![Span::raw(line.to_owned())])
        .collect()
}

/// `code` split into lines, each a run of spans styled by `classed`.
fn paint(code: &str, classed: &[Classed]) -> Lines {
    let mut lines: Lines = Vec::new();
    let mut line: Vec<Span<'static>> = Vec::new();
    let push = |line: &mut Vec<Span<'static>>, text: &str, style: Style| {
        if !text.is_empty() {
            line.push(Span::styled(text.to_owned(), style));
        }
    };
    // Each piece: plain up to the next span, then the span; each split at
    // line ends.
    let mut pieces: Vec<(std::ops::Range<usize>, Style)> = Vec::new();
    let mut at = 0;
    for span in classed {
        pieces.push((at..span.range.start, Style::new()));
        pieces.push((span.range.clone(), style(span.class)));
        at = span.range.end;
    }
    pieces.push((at..code.len(), Style::new()));
    for (range, style) in pieces {
        let mut parts = code[range].split('\n');
        if let Some(first) = parts.next() {
            push(&mut line, first, style);
        }
        for part in parts {
            lines.push(std::mem::take(&mut line));
            push(&mut line, part, style);
        }
    }
    lines.push(line);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colour_of(lines: &Lines, text: &str) -> Option<Color> {
        lines
            .iter()
            .flatten()
            .find(|s| s.content.contains(text))
            .and_then(|s| s.style.fg)
    }

    #[test]
    fn classes_take_the_terminals_colours_line_by_line() {
        let mut h = Highlighter::default();
        let lines = h.once(
            find("rust").unwrap(),
            "fn main() {\n    // hi\n    let s = \"x\";\n}",
        );
        assert_eq!(lines.len(), 4);
        assert_eq!(colour_of(&lines, "fn"), Some(Color::Magenta));
        assert_eq!(colour_of(&lines, "// hi"), Some(Color::DarkGray));
        assert_eq!(colour_of(&lines, "\"x\""), Some(Color::Green));
        assert_eq!(colour_of(&lines, "main"), Some(Color::Blue));
        // Nothing is lost or doubled: the lines read as the code.
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(
            text.join("\n"),
            "fn main() {\n    // hi\n    let s = \"x\";\n}"
        );
    }

    #[test]
    fn a_comment_across_lines_keeps_its_colour_on_each() {
        let lines = Highlighter::default().once(find("c").unwrap(), "/* a\nb */ int x;\n");
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0][0].style.fg, Some(Color::DarkGray));
        assert_eq!(lines[1][0].style.fg, Some(Color::DarkGray));
        assert_eq!(lines[2], Vec::<Span>::new());
    }

    #[test]
    fn plain_code_is_its_lines() {
        assert_eq!(plain("a\n\nb").len(), 3);
    }
}
