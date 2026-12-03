//! The files of a git-format patch, as git and jj both write it.

use core_schema::collab::{ChangeKind, FileChange};

/// One entry per `diff --git` section, in order.
pub(crate) fn files(patch: &str) -> Vec<FileChange> {
    let mut files = Vec::new();
    let mut section: Vec<&str> = Vec::new();
    for line in patch.lines() {
        if line.starts_with("diff --git ") && !section.is_empty() {
            files.extend(file(&section));
            section.clear();
        }
        section.push(line);
    }
    if !section.is_empty() {
        files.extend(file(&section));
    }
    files
}

fn file(section: &[&str]) -> Option<FileChange> {
    let header = section.first()?.strip_prefix("diff --git ")?;
    let mut kind = ChangeKind::Modified;
    let (mut old, mut new) = (None, None);
    let mut from = None;
    let mut binary = false;
    let (mut added, mut removed) = (0_u64, 0_u64);
    let mut in_hunk = false;
    for line in &section[1..] {
        if in_hunk {
            match line.as_bytes().first() {
                Some(b'+') => added += 1,
                Some(b'-') => removed += 1,
                Some(b' ' | b'\\') => {}
                _ => in_hunk = line.starts_with("@@"),
            }
            continue;
        }
        if line.starts_with("@@") {
            in_hunk = true;
        } else if line.starts_with("new file mode") {
            kind = ChangeKind::Added;
        } else if line.starts_with("deleted file mode") {
            kind = ChangeKind::Deleted;
        } else if let Some(path) = line.strip_prefix("rename from ") {
            kind = ChangeKind::Renamed;
            from = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("rename to ") {
            new = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("copy from ") {
            kind = ChangeKind::Copied;
            from = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("copy to ") {
            new = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("--- ") {
            old = side(path, "a/");
        } else if let Some(path) = line.strip_prefix("+++ ") {
            new = new.or_else(|| side(path, "b/"));
        } else if line.starts_with("GIT binary patch") || line.starts_with("Binary files ") {
            binary = true;
        }
    }
    let path = new
        .or(old)
        .or_else(|| header_path(header))
        .unwrap_or_default();
    Some(FileChange {
        path,
        from,
        kind,
        lines: (!binary).then_some((added, removed)),
    })
}

/// A `---`/`+++` path without its prefix; `None` for `/dev/null`.
fn side(path: &str, prefix: &str) -> Option<String> {
    let path = unquote(path.trim_end_matches('\t'));
    path.strip_prefix(prefix).map(str::to_owned)
}

/// The path of a section with neither `---`/`+++` nor rename lines (a mode
/// change): `a/X b/X`, both halves the same.
fn header_path(header: &str) -> Option<String> {
    let header = unquote(header);
    let half = header.len().checked_sub(1)? / 2;
    let (a, b) = (header.get(..half)?, header.get(half + 1..)?);
    let (a, b) = (a.strip_prefix("a/")?, b.strip_prefix("b/")?);
    (a == b).then(|| a.to_owned())
}

/// Undoes git's C-style quoting of a path, if it is quoted.
fn unquote(text: &str) -> String {
    let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
        return text.to_owned();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match chars.next() {
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    if let Some(next @ b'0'..=b'7') = chars.peek().copied() {
                        value = value * 8 + u32::from(next - b'0');
                        chars.next();
                    }
                }
                bytes.push(u8::try_from(value).unwrap_or(u8::MAX));
            }
            Some(other) => bytes.push(other),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_become_files() {
        let patch = "\
diff --git a/src/a.rs b/src/a.rs
index 1..2 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,2 +1,2 @@
 keep
-old
+new
+more
diff --git a/new.txt b/new.txt
new file mode 100644
--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+hi
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/old name.txt b/new name.txt
similarity index 100%
rename from old name.txt
rename to new name.txt
diff --git a/img.png b/img.png
new file mode 100644
GIT binary patch
literal 3
Kc${NkU;qFA00031

diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"
--- \"a/caf\\303\\251.txt\"
+++ \"b/caf\\303\\251.txt\"
@@ -1 +1 @@
-a
+b
";
        let files = files(patch);
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.from.as_deref(), f.kind, f.lines))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("src/a.rs", None, ChangeKind::Modified, Some((2, 1))),
                ("new.txt", None, ChangeKind::Added, Some((1, 0))),
                ("gone.txt", None, ChangeKind::Deleted, Some((0, 1))),
                (
                    "new name.txt",
                    Some("old name.txt"),
                    ChangeKind::Renamed,
                    Some((0, 0))
                ),
                ("img.png", None, ChangeKind::Added, None),
                ("run.sh", None, ChangeKind::Modified, Some((0, 0))),
                ("café.txt", None, ChangeKind::Modified, Some((1, 1))),
            ]
        );
    }
}
