//! Syntax highlighting with tree-sitter (design §10), for every client.
//!
//! Code goes in with a language hint; out come byte ranges, each with the
//! [`Class`] of token it is. How a class looks is each client's: the
//! terminal desktop maps classes to the user's 16 colours, the phone to its
//! theme. Where captures nest, the innermost wins; on the same range the
//! first pattern wins, as in tree-sitter-highlight.
//!
//! Each language's grammar and query compile once. A code block that grows
//! while the agent writes it is parsed incrementally: its last tree is told
//! about the appended text and reused, so a long block costs the new lines
//! only.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use streaming_iterator::StreamingIterator as _;
use tree_sitter::{InputEdit, Language, Parser, Point, Query, QueryCursor, Tree};

/// What kind of token a range of code is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Keyword,
    String,
    /// A string that names something: a key in JSON, TOML or YAML.
    Key,
    Comment,
    Function,
    Type,
    /// Numbers, booleans, constants, escapes.
    Constant,
    /// Attributes, labels, properties.
    Property,
    Operator,
    Punctuation,
    /// A line a diff adds.
    Inserted,
    /// A line a diff removes.
    Deleted,
}

impl Class {
    /// The class of a capture, by its name's leading parts; none for captures
    /// left uncoloured (variables, plain text).
    #[must_use]
    pub fn of(capture: &str) -> Option<Self> {
        let head = capture.split('.').next().unwrap_or(capture);
        Some(match head {
            "keyword" | "conditional" | "repeat" | "include" | "import" | "exception"
            | "storage" => Self::Keyword,
            "string" if capture.starts_with("string.special.key") => Self::Key,
            "string" | "character" => Self::String,
            "comment" => Self::Comment,
            "function" | "method" | "constructor" => Self::Function,
            "type" | "namespace" | "module" | "tag" => Self::Type,
            "number" | "float" | "boolean" | "constant" | "escape" => Self::Constant,
            "attribute" | "label" | "property" => Self::Property,
            "operator" => Self::Operator,
            "embedded" | "punctuation" => Self::Punctuation,
            _ => return None,
        })
    }
}

/// A run of code of one class: `range` is in bytes, on char boundaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub class: Class,
}

/// A language: a grammar and its compiled highlight query, or a diff,
/// which its lines' first characters colour without a grammar.
pub struct Lang {
    pub name: &'static str,
    grammar: Option<Grammar>,
}

struct Grammar {
    language: Language,
    query: Query,
    /// The class of each of the query's captures.
    classes: Vec<Option<Class>>,
}

/// Diffs and patches.
static DIFF: Lang = Lang {
    name: "diff",
    grammar: None,
};

impl std::fmt::Debug for Lang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lang")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn lang(name: &'static str, language: Language, queries: &[&str]) -> Option<Lang> {
    let query = Query::new(&language, &queries.concat()).ok()?;
    let classes = query.capture_names().iter().map(|n| Class::of(n)).collect();
    Some(Lang {
        name,
        grammar: Some(Grammar {
            language,
            query,
            classes,
        }),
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
            // Neither crate exports a query: ours for Kotlin, Dockerfile's
            // vendored (see queries/).
            lang(
                "kotlin",
                tree_sitter_kotlin_ng::LANGUAGE.into(),
                &[include_str!("../queries/kotlin.scm")],
            ),
            lang(
                "dockerfile",
                tree_sitter_dockerfile_updated::language(),
                &[include_str!("../queries/dockerfile.scm")],
            ),
        ]
        .into_iter()
        .flatten()
        .collect()
    })
}

/// The language a code fence's info string names: its first word, or the
/// extension of a file name given as that word.
#[must_use]
pub fn find(fence: &str) -> Option<&'static Lang> {
    let fence = fence.trim().to_ascii_lowercase();
    let word = fence.split([' ', ',', '{']).next().unwrap_or_default();
    let word = std::path::Path::new(word)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or(word);
    named(word)
}

/// The language of a file, by its name (any directories before it, `/`
/// or `\` apart, and spaces in it are its own): `Dockerfile` or
/// `Containerfile`, else its extension.
#[must_use]
pub fn for_file(path: &str) -> Option<&'static Lang> {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(name.as_str(), "dockerfile" | "containerfile") {
        return named("dockerfile");
    }
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    named(extension)
}

fn named(word: &str) -> Option<&'static Lang> {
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
        // C++ is coloured as C: its own grammar would cost 3.3 MB.
        "c" | "h" | "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "c",
        "kotlin" | "kt" | "kts" => "kotlin",
        "dockerfile" | "containerfile" | "docker" => "dockerfile",
        "diff" | "patch" => return Some(&DIFF),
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

impl Highlighter {
    /// The classed runs of `code` in `lang`, in order and apart; what is in
    /// none is plain. `key` names the block across calls; code that extends
    /// what `key` last held is parsed incrementally.
    pub fn highlight(&mut self, key: &str, lang: &'static Lang, code: &str) -> Vec<Span> {
        let Some(grammar) = &lang.grammar else {
            return diff_spans(code);
        };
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
                self.parse(grammar, code, Some(&p.tree))
            }
            _ => self.parse(grammar, code, None),
        };
        let Some(tree) = tree else {
            return Vec::new();
        };
        let spans = spans(grammar, &tree, code);
        self.blocks.insert(
            key.to_owned(),
            Parsed {
                lang: lang.name,
                text: code.to_owned(),
                tree,
            },
        );
        spans
    }

    /// `code` in `lang`, parsed afresh and not kept.
    pub fn once(&mut self, lang: &'static Lang, code: &str) -> Vec<Span> {
        let Some(grammar) = &lang.grammar else {
            return diff_spans(code);
        };
        self.parse(grammar, code, None)
            .map_or_else(Vec::new, |tree| spans(grammar, &tree, code))
    }

    /// Forgets blocks not in `keep`.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.blocks.retain(|key, _| keep(key));
    }

    fn parse(&mut self, grammar: &Grammar, code: &str, old: Option<&Tree>) -> Option<Tree> {
        self.parser.set_language(&grammar.language).ok()?;
        self.parser.parse(code, old)
    }
}

/// A diff's lines by their first characters: what it adds and removes,
/// and its file and hunk headers as quiet as comments. Inside a hunk a
/// line is the hunk's (`---x` is a removed `--x`): the hunk header's
/// counts say how many lines it has, and a header is only looked for
/// once they are used up.
fn diff_spans(code: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut at = 0;
    // Lines the current hunk still has: (old, new).
    let mut left = (0u64, 0u64);
    for line in code.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let class = if left != (0, 0) {
            match body.as_bytes().first() {
                Some(b'+') => {
                    left.1 = left.1.saturating_sub(1);
                    Some(Class::Inserted)
                }
                Some(b'-') => {
                    left.0 = left.0.saturating_sub(1);
                    Some(Class::Deleted)
                }
                // `\ No newline at end of file` belongs to no side.
                Some(b'\\') => None,
                _ => {
                    left = (left.0.saturating_sub(1), left.1.saturating_sub(1));
                    None
                }
            }
        } else if let Some(counts) = hunk(body) {
            left = counts;
            Some(Class::Comment)
        } else if body.starts_with("+++") || body.starts_with("---") {
            Some(Class::Comment)
        } else if body.starts_with('+') {
            Some(Class::Inserted)
        } else if body.starts_with('-') {
            Some(Class::Deleted)
        } else {
            None
        };
        if let Some(class) = class
            && !body.is_empty()
        {
            spans.push(Span {
                range: at..at + body.len(),
                class,
            });
        }
        at += line.len();
    }
    spans
}

/// A hunk header's line counts, old and new: `@@ -a[,b] +c[,d] @@`, a count
/// left out being 1.
fn hunk(line: &str) -> Option<(u64, u64)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let count = |range: &str| -> Option<u64> {
        match range.split_once(',') {
            Some((start, n)) => {
                start.parse::<u64>().ok()?;
                n.parse().ok()
            }
            None => range.parse::<u64>().ok().map(|_| 1),
        }
    };
    Some((count(old)?, count(new)?))
}

fn spans(grammar: &Grammar, tree: &Tree, code: &str) -> Vec<Span> {
    // The class of each byte, and the length of the capture that set it.
    let mut classes: Vec<Option<(Class, usize)>> = vec![None; code.len()];
    let mut cursor = QueryCursor::new();
    let mut captures = cursor.captures(&grammar.query, tree.root_node(), code.as_bytes());
    while let Some((found, index)) = captures.next() {
        let capture = found.captures()[*index];
        let Some(class) = grammar.classes[capture.index as usize] else {
            continue;
        };
        let range = capture.node.byte_range();
        let len = range.len();
        for slot in &mut classes[range] {
            if slot.is_none_or(|(_, set)| len < set) {
                *slot = Some((class, len));
            }
        }
    }
    let mut spans: Vec<Span> = Vec::new();
    for (i, slot) in classes.iter().enumerate() {
        let Some((class, _)) = *slot else { continue };
        match spans.last_mut() {
            Some(last) if last.class == class && last.range.end == i => last.range.end = i + 1,
            _ => spans.push(Span {
                range: i..i + 1,
                class,
            }),
        }
    }
    spans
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
                "java",
                "html",
                "css",
                "kotlin",
                "dockerfile"
            ]
        );
    }

    #[test]
    fn fences_and_paths_name_languages() {
        assert_eq!(find("rust").unwrap().name, "rust");
        assert_eq!(find("RS").unwrap().name, "rust");
        assert_eq!(find("ts title=a.ts").unwrap().name, "typescript");
        assert_eq!(find("src/main.cpp").unwrap().name, "c");
        assert_eq!(find("kotlin").unwrap().name, "kotlin");
        assert_eq!(find("build.gradle.kts").unwrap().name, "kotlin");
        assert_eq!(find("Dockerfile").unwrap().name, "dockerfile");
        assert_eq!(find("patch").unwrap().name, "diff");
        assert_eq!(find("Cargo.toml").unwrap().name, "toml");
        assert!(find("brainfuck").is_none());
        assert!(find("").is_none());
    }

    fn class_of(code: &str, spans: &[Span], text: &str) -> Option<Class> {
        let at = code.find(text).unwrap();
        spans
            .iter()
            .find(|s| s.range.start <= at && at + text.len() <= s.range.end)
            .map(|s| s.class)
    }

    #[test]
    fn keywords_strings_and_comments_differ() {
        let code = "fn main() {\n    // hi\n    let s = \"x\";\n}";
        let spans = Highlighter::default().once(find("rust").unwrap(), code);
        assert_eq!(class_of(code, &spans, "fn"), Some(Class::Keyword));
        assert_eq!(class_of(code, &spans, "// hi"), Some(Class::Comment));
        assert_eq!(class_of(code, &spans, "\"x\""), Some(Class::String));
        assert_eq!(class_of(code, &spans, "main"), Some(Class::Function));
        assert_eq!(class_of(code, &spans, "s ="), None);
    }

    #[test]
    fn kotlin_is_coloured_by_our_query() {
        let code = "// note\nclass Box(val x: Int) {\n    fun get(): String = \"v $x\"\n}\nval ok = Box(1).get() ?: null";
        let spans = Highlighter::default().once(find("kt").unwrap(), code);
        assert_eq!(class_of(code, &spans, "// note"), Some(Class::Comment));
        assert_eq!(class_of(code, &spans, "class"), Some(Class::Keyword));
        assert_eq!(class_of(code, &spans, "Box"), Some(Class::Type));
        assert_eq!(class_of(code, &spans, "Int"), Some(Class::Type));
        assert_eq!(class_of(code, &spans, "get"), Some(Class::Function));
        assert_eq!(class_of(code, &spans, "\"v "), Some(Class::String));
        assert_eq!(class_of(code, &spans, "1"), Some(Class::Constant));
        assert_eq!(class_of(code, &spans, "null"), Some(Class::Constant));
        assert_eq!(class_of(code, &spans, "?:"), Some(Class::Operator));
    }

    #[test]
    fn a_dockerfile_is_coloured() {
        let code = "# base\nFROM rust:1 AS build\nRUN cargo build\n";
        let spans = Highlighter::default().once(find("Dockerfile").unwrap(), code);
        assert_eq!(class_of(code, &spans, "# base"), Some(Class::Comment));
        assert_eq!(class_of(code, &spans, "FROM"), Some(Class::Keyword));
        assert_eq!(class_of(code, &spans, "RUN"), Some(Class::Keyword));
    }

    #[test]
    fn a_diff_is_coloured_by_its_lines_first_characters() {
        let code = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n same\n";
        let spans = Highlighter::default().once(find("diff").unwrap(), code);
        let classes: Vec<(&str, Class)> = spans
            .iter()
            .map(|s| (&code[s.range.clone()], s.class))
            .collect();
        assert_eq!(
            classes,
            [
                ("--- a/x", Class::Comment),
                ("+++ b/x", Class::Comment),
                ("@@ -1 +1 @@", Class::Comment),
                ("-old", Class::Deleted),
                ("+new", Class::Inserted),
            ]
        );
        // Growing, a diff is coloured the same way.
        assert_eq!(
            Highlighter::default().highlight("d", find("diff").unwrap(), code),
            spans
        );
    }

    #[test]
    fn a_hunks_lines_are_its_own_whatever_they_begin_with() {
        let code = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n---count;\n+++count;\n same\n\\ No newline at end of file\n--- a/y\n+++ b/y\n@@ -3 +3,0 @@\n-gone\n";
        let spans = Highlighter::default().once(find("diff").unwrap(), code);
        let classes: Vec<(&str, Class)> = spans
            .iter()
            .map(|s| (&code[s.range.clone()], s.class))
            .collect();
        assert_eq!(
            classes,
            [
                ("--- a/x", Class::Comment),
                ("+++ b/x", Class::Comment),
                ("@@ -1,2 +1,2 @@", Class::Comment),
                ("---count;", Class::Deleted),
                ("+++count;", Class::Inserted),
                // The hunk's counts are used up: the next file's headers.
                ("--- a/y", Class::Comment),
                ("+++ b/y", Class::Comment),
                ("@@ -3 +3,0 @@", Class::Comment),
                ("-gone", Class::Deleted),
            ]
        );
    }

    #[test]
    fn a_file_is_named_by_its_own_name() {
        let name = |path| for_file(path).map(|l| l.name);
        assert_eq!(name("My project/src/main.rs"), Some("rust"));
        assert_eq!(name("ops/Dockerfile"), Some("dockerfile"));
        assert_eq!(name(r"C:\work\My notes.kt"), Some("kotlin"));
        assert_eq!(name("build.gradle.kts"), Some("kotlin"));
        assert_eq!(
            name("ops/rust"),
            None,
            "a bare word is not a file's language"
        );
        assert_eq!(name(".rs"), None, "a dotfile has no extension");
        assert_eq!(name("notes"), None);
    }

    #[test]
    fn spans_are_ordered_apart_and_on_char_boundaries() {
        let code = "// 日本語 ünïcode\nlet s = \"é😀\"; // ok\n";
        let spans = Highlighter::default().once(find("js").unwrap(), code);
        assert!(spans.len() > 2, "{spans:?}");
        for pair in spans.windows(2) {
            assert!(pair[0].range.end <= pair[1].range.start);
            // Two runs of one class that touch are one run.
            assert!(pair[0].range.end < pair[1].range.start || pair[0].class != pair[1].class);
        }
        for s in &spans {
            assert!(code.is_char_boundary(s.range.start) && code.is_char_boundary(s.range.end));
        }
    }

    #[test]
    fn growing_code_is_parsed_on_and_ends_as_a_fresh_parse_would() {
        let lang = find("python").unwrap();
        let full = "def f(x):\n    return x + 1\n\nprint(f(2))\n";
        let mut grown = Highlighter::default();
        let mut spans = Vec::new();
        for end in (1..=full.len()).filter(|i| full.is_char_boundary(*i)) {
            spans = grown.highlight("m/0/0", lang, &full[..end]);
        }
        assert_eq!(spans, Highlighter::default().once(lang, full));
        assert_eq!(grown.blocks.len(), 1);
    }

    #[test]
    fn code_that_changes_is_parsed_afresh() {
        let lang = find("javascript").unwrap();
        let mut h = Highlighter::default();
        h.highlight("k", lang, "const a = 1;");
        let spans = h.highlight("k", lang, "let b = 'two';");
        assert_eq!(spans, Highlighter::default().once(lang, "let b = 'two';"));
    }
}
