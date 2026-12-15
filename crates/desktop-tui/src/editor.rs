//! The user's editor (round M, M7b): `$VISUAL`, else `$EDITOR`, split into
//! a program and its arguments as a shell would quote them, but never run
//! through one.

/// The editor's command, from what `var` gives for an environment
/// variable; `None` if neither names one, or one cannot be split.
pub fn from(var: impl Fn(&str) -> Option<String>) -> Option<Vec<String>> {
    ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|name| var(name))
        .find(|line| !line.trim().is_empty())
        .and_then(|line| split(&line))
}

/// The editor's command, from this process's environment.
#[must_use]
pub fn from_env() -> Option<Vec<String>> {
    from(|name| std::env::var(name).ok())
}

/// `line` as words, quotes and escapes taken as a POSIX shell takes them
/// (on Windows only double quotes, as its paths are full of backslashes);
/// `None` if a quote is left open, or there is no word.
#[must_use]
pub fn split(line: &str) -> Option<Vec<String>> {
    let escapes = !cfg!(windows);
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if let Some(done) = word.take() {
                    words.push(done);
                }
            }
            '\'' if escapes => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => w.push(c),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' if escapes => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => w.push(c),
                            c => {
                                w.push('\\');
                                w.push(c);
                            }
                        },
                        c => w.push(c),
                    }
                }
            }
            '\\' if escapes => {
                let next = chars.next()?;
                word.get_or_insert_with(String::new).push(next);
            }
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    (!words.is_empty()).then_some(words)
}
