//! Syntax highlighting with tree-sitter (design §10).
//!
//! Each language's grammar and highlight query compile once. A code block
//! that grows while the agent writes it is parsed incrementally: its last
//! tree is told about the appended text and reused, so a long block costs
//! the new lines only.
//!
//! Captures map to the terminal's own 16 colours, so the user's palette
//! decides how they look. Where captures nest, the innermost wins; on the
//! same range the first pattern wins, as in tree-sitter-highlight.

use std::collections::HashMap;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use streaming_iterator::StreamingIterator as _;
use tree_sitter::{InputEdit, Language, Parser, Point, Query, QueryCursor, Tree};

/// A language and its compiled highlight query.
pub struct Lang {
    pub name: &'static str,
    language: Language,
    query: Query,
    /// The style of each of the query's captures.
    styles: Vec<Option<Style>>,
}

impl std::fmt::Debug for Lang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lang")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// How a capture looks, by its name's leading parts.
fn style(capture: &str) -> Option<Style> {
    let head = capture.split('.').next().unwrap_or(capture);
    let style = Style::new();
    Some(match head {
        "keyword" | "conditional" | "repeat" | "include" | "import" | "exception" | "storage" => {
            style.fg(Color::Magenta)
        }
        "string" if capture.starts_with("string.special.key") => style.fg(Color::Blue),
        "string" | "character" => style.fg(Color::Green),
        "comment" => style.fg(Color::DarkGray).add_modifier(Modifier::ITALIC),
        "function" | "method" | "constructor" => style.fg(Color::Blue),
        "type" | "namespace" | "module" | "tag" => style.fg(Color::Yellow),
        "number" | "float" | "boolean" | "constant" | "escape" => style.fg(Color::Cyan),
        "attribute" | "label" | "property" => style.fg(Color::Red),
        "operator" => style.fg(Color::LightMagenta),
        "embedded" | "punctuation" => style.fg(Color::Gray),
        _ => return None,
    })
}

fn lang(name: &'static str, language: Language, queries: &[&str]) -> Option<Lang> {
    let query = Query::new(&language, &queries.concat()).ok()?;
    let styles = query.capture_names().iter().map(|n| style(n)).collect();
    Some(Lang {
        name,
        language,
        query,
        styles,
    })
}

fn langs() -> &'static [Lang] {
    static LANGS: OnceLock<Vec<Lang>> = OnceLock::new();
    LANGS.get_or_init(|| {
        let js = tree_sitter_javascript::HIGHLIGHT_QUERY;
        let jsx = tree_sitter_javascript::JSX_HIGHLIGHT_QUERY;
        let ts = tree_sitter_typescript::HIGHLIGHTS_QUERY;
        let c = tree_sitter_c::HIGHLIGHT_QUERY;
        [
            lang(
                "rust",
                tree_sitter_rust::LANGUAGE.into(),
                &[tree_sitter_rust::HIGHLIGHTS_QUERY],
            ),
            lang(
                "python",
                tree_sitter_python::LANGUAGE.into(),
                &[tree_sitter_python::HIGHLIGHTS_QUERY],
            ),
            lang(
                "javascript",
                tree_sitter_javascript::LANGUAGE.into(),
                &[js, jsx],
            ),
            // TypeScript's query adds to JavaScript's.
            lang(
                "typescript",
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                &[js, ts],
            ),
            lang(
                "tsx",
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                &[js, jsx, ts],
            ),
            lang(
                "go",
                tree_sitter_go::LANGUAGE.into(),
                &[tree_sitter_go::HIGHLIGHTS_QUERY],
            ),
            lang(
                "bash",
                tree_sitter_bash::LANGUAGE.into(),
                &[tree_sitter_bash::HIGHLIGHT_QUERY],
            ),
            lang(
                "json",
                tree_sitter_json::LANGUAGE.into(),
                &[tree_sitter_json::HIGHLIGHTS_QUERY],
            ),
            lang(
                "toml",
                tree_sitter_toml_ng::LANGUAGE.into(),
                &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
            ),
            lang(
                "yaml",
                tree_sitter_yaml::LANGUAGE.into(),
                &[tree_sitter_yaml::HIGHLIGHTS_QUERY],
            ),
            lang("c", tree_sitter_c::LANGUAGE.into(), &[c]),
            // C++'s query adds to C's.
            lang(
                "cpp",
                tree_sitter_cpp::LANGUAGE.into(),
                &[c, tree_sitter_cpp::HIGHLIGHT_QUERY],
            ),
            lang(
                "java",
                tree_sitter_java::LANGUAGE.into(),
                &[tree_sitter_java::HIGHLIGHTS_QUERY],
            ),
            lang(
                "html",
                tree_sitter_html::LANGUAGE.into(),
                &[tree_sitter_html::HIGHLIGHTS_QUERY],
            ),
            lang(
                "css",
                tree_sitter_css::LANGUAGE.into(),
                &[tree_sitter_css::HIGHLIGHTS_QUERY],
            ),
        ]
        .into_iter()
        .flatten()
        .collect()
    })
}

/// The language a code fence's info string or a file name names.
#[must_use]
pub fn find(hint: &str) -> Option<&'static Lang> {
    let hint = hint.trim().to_ascii_lowercase();
    // A fence's first word, or a path's extension.
    let word = hint.split([' ', ',', '{']).next().unwrap_or_default();
    let word = std::path::Path::new(word)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or(word);
    let name = match word {
        "rust" | "rs" => "rust",
        "python" | "py" | "pyi" => "python",
        "javascript" | "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "typescript" | "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "go" | "golang" => "go",
        "bash" | "sh" | "shell" | "zsh" | "console" => "bash",
        "json" | "jsonc" | "json5" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "c" | "h" => "c",
        "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "java" => "java",
        "html" | "htm" => "html",
        "css" => "css",
        _ => return None,
    };
    langs().iter().find(|l| l.name == name)
}

/// The end of `text` as a tree-sitter point.
fn end_point(text: &str) -> Point {
    let row = text.matches('\n').count();
    let column = text.len() - text.rfind('\n').map_or(0, |i| i + 1);
    Point { row, column }
}

struct Parsed {
    lang: &'static str,
    text: String,
    tree: Tree,
}

/// Highlights code, keeping each block's tree to parse its growth only.
#[derive(Default)]
pub struct Highlighter {
    parser: Parser,
    blocks: HashMap<String, Parsed>,
}

impl std::fmt::Debug for Highlighter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Highlighter")
            .field("blocks", &self.blocks.len())
            .finish_non_exhaustive()
    }
}

/// Highlighted code: per line, its spans.
pub type Lines = Vec<Vec<Span<'static>>>;

impl Highlighter {
    /// `code` in `lang`, split into lines of styled spans. `key` names the
    /// block across calls; code that extends what `key` last held is
    /// parsed incrementally.
    pub fn highlight(&mut self, key: &str, lang: &'static Lang, code: &str) -> Lines {
        let previous = self.blocks.remove(key).filter(|p| p.lang == lang.name);
        let tree = match previous {
            Some(p) if p.text == code => Some(p.tree),
            Some(mut p) if code.starts_with(&p.text) => {
                let old_end = p.text.len();
                let start = end_point(&p.text);
                p.tree.edit(&InputEdit {
                    start_byte: old_end,
                    old_end_byte: old_end,
                    new_end_byte: code.len(),
                    start_position: start,
                    old_end_position: start,
                    new_end_position: end_point(code),
                });
                self.parse(lang, code, Some(&p.tree))
            }
            _ => self.parse(lang, code, None),
        };
        let Some(tree) = tree else {
            return plain(code);
        };
        let lines = paint(lang, &tree, code);
        self.blocks.insert(
            key.to_owned(),
            Parsed {
                lang: lang.name,
                text: code.to_owned(),
                tree,
            },
        );
        lines
    }

    /// `code` in `lang`, parsed afresh and not kept.
    pub fn once(&mut self, lang: &'static Lang, code: &str) -> Lines {
        match self.parse(lang, code, None) {
            Some(tree) => paint(lang, &tree, code),
            None => plain(code),
        }
    }

    /// Forgets blocks not in `keep`.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.blocks.retain(|key, _| keep(key));
    }

    fn parse(&mut self, lang: &Lang, code: &str, old: Option<&Tree>) -> Option<Tree> {
        self.parser.set_language(&lang.language).ok()?;
        self.parser.parse(code, old)
    }
}

/// `code` without styles, by line.
#[must_use]
pub fn plain(code: &str) -> Lines {
    code.split('\n')
        .map(|line| vec![Span::raw(line.to_owned())])
        .collect()
}

fn paint(lang: &Lang, tree: &Tree, code: &str) -> Lines {
    // The style of each byte, and the length of the capture that set it.
    let mut styles: Vec<Option<(Style, usize)>> = vec![None; code.len()];
    let mut cursor = QueryCursor::new();
    let mut captures = cursor.captures(&lang.query, tree.root_node(), code.as_bytes());
    while let Some((found, index)) = captures.next() {
        let capture = found.captures()[*index];
        let Some(style) = lang.styles[capture.index as usize] else {
            continue;
        };
        let range = capture.node.byte_range();
        let len = range.len();
        for slot in &mut styles[range] {
            if slot.is_none_or(|(_, set)| len < set) {
                *slot = Some((style, len));
            }
        }
    }
    let mut lines: Lines = Vec::new();
    let mut line: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_style = Style::new();
    for (i, c) in code.char_indices() {
        let style = styles[i].map_or(Style::new(), |(s, _)| s);
        if (c == '\n' || style != run_style) && !run.is_empty() {
            line.push(Span::styled(std::mem::take(&mut run), run_style));
        }
        if c == '\n' {
            lines.push(std::mem::take(&mut line));
            continue;
        }
        run_style = style;
        run.push(c);
    }
    if !run.is_empty() {
        line.push(Span::styled(run, run_style));
    }
    lines.push(line);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_compiles() {
        let names: Vec<&str> = langs().iter().map(|l| l.name).collect();
        assert_eq!(
            names,
            [
                "rust",
                "python",
                "javascript",
                "typescript",
                "tsx",
                "go",
                "bash",
                "json",
                "toml",
                "yaml",
                "c",
                "cpp",
                "java",
                "html",
                "css"
            ]
        );
    }

    #[test]
    fn fences_and_paths_name_languages() {
        assert_eq!(find("rust").unwrap().name, "rust");
        assert_eq!(find("RS").unwrap().name, "rust");
        assert_eq!(find("ts title=a.ts").unwrap().name, "typescript");
        assert_eq!(find("src/main.cpp").unwrap().name, "cpp");
        assert_eq!(find("Cargo.toml").unwrap().name, "toml");
        assert!(find("brainfuck").is_none());
        assert!(find("").is_none());
    }

    fn colour_of(lines: &Lines, text: &str) -> Option<Color> {
        lines
            .iter()
            .flatten()
            .find(|s| s.content.contains(text))
            .and_then(|s| s.style.fg)
    }

    #[test]
    fn keywords_strings_and_comments_differ() {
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
    }

    #[test]
    fn growing_code_is_parsed_on_and_ends_as_a_fresh_parse_would() {
        let lang = find("python").unwrap();
        let full = "def f(x):\n    return x + 1\n\nprint(f(2))\n";
        let mut grown = Highlighter::default();
        let mut lines = Vec::new();
        for end in (1..=full.len()).filter(|i| full.is_char_boundary(*i)) {
            lines = grown.highlight("m/0/0", lang, &full[..end]);
        }
        assert_eq!(lines, Highlighter::default().once(lang, full));
        assert_eq!(grown.blocks.len(), 1);
    }

    #[test]
    fn code_that_changes_is_parsed_afresh() {
        let lang = find("javascript").unwrap();
        let mut h = Highlighter::default();
        h.highlight("k", lang, "const a = 1;");
        let lines = h.highlight("k", lang, "let b = 'two';");
        assert_eq!(lines, Highlighter::default().once(lang, "let b = 'two';"));
    }
}
