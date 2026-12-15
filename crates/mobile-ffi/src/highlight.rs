//! Syntax highlighting for the phone: [`code_highlight`]'s classed runs,
//! with offsets in UTF-16 units, as Kotlin indexes its strings.

use std::cell::RefCell;

use code_highlight::{Class, Highlighter, Lang, find, for_file};

/// What kind of token a run of code is; the app's theme colours each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum CodeClass {
    Keyword,
    String,
    Key,
    Comment,
    Function,
    Type,
    Constant,
    Property,
    Operator,
    Punctuation,
    Inserted,
    Deleted,
}

impl From<Class> for CodeClass {
    fn from(class: Class) -> Self {
        match class {
            Class::Keyword => Self::Keyword,
            Class::String => Self::String,
            Class::Key => Self::Key,
            Class::Comment => Self::Comment,
            Class::Function => Self::Function,
            Class::Type => Self::Type,
            Class::Constant => Self::Constant,
            Class::Property => Self::Property,
            Class::Operator => Self::Operator,
            Class::Punctuation => Self::Punctuation,
            Class::Inserted => Self::Inserted,
            Class::Deleted => Self::Deleted,
        }
    }
}

/// A run of code of one class, `start..end` in UTF-16 units.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct CodeSpan {
    pub start: u32,
    pub end: u32,
    pub class: CodeClass,
}

thread_local! {
    /// One parser per thread the app highlights on.
    static HIGHLIGHTER: RefCell<Highlighter> = RefCell::new(Highlighter::default());
}

/// The classed runs of `code` in the language a fence's info string names,
/// in order; none when no language is known.
#[uniffi::export]
#[must_use]
pub fn highlight_code(code: &str, fence: &str) -> Vec<CodeSpan> {
    find(fence).map_or_else(Vec::new, |lang| runs(code, lang))
}

/// The classed runs of the file `name`'s `code`, by the file's own name,
/// in order; none when no language is known.
#[uniffi::export]
#[must_use]
pub fn highlight_file(code: &str, name: &str) -> Vec<CodeSpan> {
    for_file(name).map_or_else(Vec::new, |lang| runs(code, lang))
}

fn runs(code: &str, lang: &'static Lang) -> Vec<CodeSpan> {
    let spans = HIGHLIGHTER.with_borrow_mut(|h| h.once(lang, code));
    // Spans are in order, so one walk through the text maps every offset.
    let mut out = Vec::with_capacity(spans.len());
    let mut chars = code.char_indices().peekable();
    let mut units: u32 = 0;
    let mut to_units = |byte: usize| {
        while let Some(&(at, c)) = chars.peek() {
            if at >= byte {
                break;
            }
            units += u32::try_from(c.len_utf16()).unwrap_or(2);
            chars.next();
        }
        units
    };
    for span in spans {
        let start = to_units(span.range.start);
        let end = to_units(span.range.end);
        out.push(CodeSpan {
            start,
            end,
            class: span.class.into(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn offsets_count_utf16_units() {
        // "😀" is two UTF-16 units, "é" one, each more than one byte.
        let code = "let é = \"😀\"; // ok";
        let spans = highlight_code(code, "js");
        let units = utf16(code);
        let text =
            |s: &CodeSpan| String::from_utf16(&units[s.start as usize..s.end as usize]).unwrap();
        let string = spans.iter().find(|s| s.class == CodeClass::String).unwrap();
        assert_eq!(text(string), "\"😀\"");
        let comment = spans
            .iter()
            .find(|s| s.class == CodeClass::Comment)
            .unwrap();
        assert_eq!(text(comment), "// ok");
        assert_eq!(comment.end as usize, units.len());
    }

    #[test]
    fn an_unknown_language_is_plain() {
        assert_eq!(highlight_code("x", "brainfuck"), []);
        assert_eq!(highlight_code("x", ""), []);
        assert_eq!(highlight_file("x", "notes"), []);
    }

    #[test]
    fn a_file_is_known_by_its_name() {
        assert_eq!(highlight_file("x", "My notes/rust"), []);
        assert_ne!(highlight_file("fn a() {}", "My notes/a b.rs"), []);
    }
}
