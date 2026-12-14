//! The files of a git-format patch, as git and jj both write it, read a
//! line at a time: only each file's header and counts are kept, so a
//! patch of any size is read in what its file list takes.

use core_schema::collab::{ChangeKind, Entry, FileChange};

/// The files of a patch so far, one per `diff --git` section, in order.
#[derive(Default)]
pub(crate) struct Files {
    done: Vec<FileChange>,
    section: Option<Section>,
}

impl Files {
    /// The patch's next line, without its newline.
    pub(crate) fn line(&mut self, line: &[u8]) {
        if let Some(header) = line.strip_prefix(b"diff --git ") {
            self.close();
            self.section = Some(Section::new(text(header)));
        } else if let Some(section) = &mut self.section {
            section.line(line);
        }
    }

    pub(crate) fn finish(mut self) -> Vec<FileChange> {
        self.close();
        self.done
    }

    /// A path whose type changed (a file become a link) comes as its
    /// deletion and its addition: one change of that path, both sides
    /// kept.
    fn merged(&mut self, next: FileChange) -> Option<FileChange> {
        let Some(last) = self.done.last_mut() else {
            return Some(next);
        };
        if last.kind != ChangeKind::Deleted
            || next.kind != ChangeKind::Added
            || last.path != next.path
        {
            return Some(next);
        }
        last.kind = ChangeKind::Modified;
        last.was = Some(last.entry);
        last.entry = next.entry;
        last.lines = match (last.lines, next.lines) {
            (Some((_, removed)), Some((added, _))) => Some((added, removed)),
            _ => None,
        };
        None
    }

    fn close(&mut self) {
        if let Some(section) = self.section.take()
            && let Some(change) = self.merged(section.finish())
        {
            self.done.push(change);
        }
    }
}

/// The files of a whole patch.
pub(crate) fn files(patch: &[u8]) -> Vec<FileChange> {
    let mut files = Files::default();
    for line in patch.split(|&b| b == b'\n') {
        files.line(line);
    }
    files.finish()
}

/// One file's section, as far as it has come.
struct Section {
    header: String,
    kind: ChangeKind,
    old: Option<String>,
    new: Option<String>,
    from: Option<String>,
    before: Option<Entry>,
    after: Option<Entry>,
    binary: bool,
    added: u64,
    removed: u64,
    in_hunk: bool,
}

impl Section {
    fn new(header: String) -> Self {
        Self {
            header,
            kind: ChangeKind::Modified,
            old: None,
            new: None,
            from: None,
            before: None,
            after: None,
            binary: false,
            added: 0,
            removed: 0,
            in_hunk: false,
        }
    }

    fn line(&mut self, line: &[u8]) {
        if self.in_hunk {
            match line.first() {
                Some(b'+') => self.added += 1,
                Some(b'-') => self.removed += 1,
                Some(b' ' | b'\\') => {}
                _ => self.in_hunk = line.starts_with(b"@@"),
            }
            return;
        }
        let line = text(line);
        let line = line.as_str();
        if line.starts_with("@@") {
            self.in_hunk = true;
        } else if let Some(mode) = line.strip_prefix("new file mode ") {
            self.kind = ChangeKind::Added;
            self.after = entry(mode);
        } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
            self.kind = ChangeKind::Deleted;
            self.before = entry(mode);
        } else if let Some(mode) = line.strip_prefix("old mode ") {
            self.before = entry(mode);
        } else if let Some(mode) = line.strip_prefix("new mode ") {
            self.after = entry(mode);
        } else if let Some(index) = line.strip_prefix("index ") {
            // `index <old>..<new> <mode>`: the mode when it did not change.
            if let Some((_, mode)) = index.split_once(' ') {
                self.before = self.before.or_else(|| entry(mode));
                self.after = self.after.or_else(|| entry(mode));
            }
        } else if let Some(path) = line.strip_prefix("rename from ") {
            self.kind = ChangeKind::Renamed;
            self.from = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("rename to ") {
            self.new = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("copy from ") {
            self.kind = ChangeKind::Copied;
            self.from = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("copy to ") {
            self.new = Some(unquote(path));
        } else if let Some(path) = line.strip_prefix("--- ") {
            self.old = side(path, "a/");
        } else if let Some(path) = line.strip_prefix("+++ ") {
            self.new = self.new.take().or_else(|| side(path, "b/"));
        } else if line.starts_with("GIT binary patch") || line.starts_with("Binary files ") {
            self.binary = true;
        }
    }

    fn finish(self) -> FileChange {
        let path = self
            .new
            .or(self.old)
            .or_else(|| header_path(&self.header))
            .unwrap_or_default();
        let entry = match self.kind {
            ChangeKind::Deleted => self.before,
            _ => self.after.or(self.before),
        }
        .unwrap_or(Entry::File);
        let was = match (self.before, self.after) {
            (Some(before), Some(after)) if before != after => Some(before),
            _ => None,
        };
        let counted = !self.binary && entry != Entry::Submodule;
        FileChange {
            path,
            from: self.from,
            kind: self.kind,
            entry,
            was,
            lines: counted.then_some((self.added, self.removed)),
        }
    }
}

/// What a git mode says a path holds.
fn entry(mode: &str) -> Option<Entry> {
    match mode.trim() {
        "100644" | "100664" => Some(Entry::File),
        "100755" => Some(Entry::Executable),
        "120000" => Some(Entry::Symlink),
        "160000" => Some(Entry::Submodule),
        _ => None,
    }
}

/// A header line as text, without a carriage return: a path with one in
/// it is quoted.
fn text(line: &[u8]) -> String {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    String::from_utf8_lossy(line).into_owned()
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
    fn a_file_become_a_link_is_one_change() {
        let patch = b"diff --git a/src/lib b/src/lib\n\
deleted file mode 100644\n\
index 1111111..0000000\n\
--- a/src/lib\n\
+++ /dev/null\n\
@@ -1,2 +0,0 @@\n\
-one\n\
-two\n\
diff --git a/src/lib b/src/lib\n\
new file mode 120000\n\
index 0000000..2222222\n\
--- /dev/null\n\
+++ b/src/lib\n\
@@ -0,0 +1 @@\n\
+target\n";
        let changes = files(patch);
        assert_eq!(
            changes,
            [FileChange {
                path: "src/lib".to_owned(),
                from: None,
                kind: ChangeKind::Modified,
                entry: Entry::Symlink,
                was: Some(Entry::File),
                lines: Some((1, 2)),
            }]
        );
    }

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
diff --git a/link b/link
new file mode 120000
--- /dev/null
+++ b/link
@@ -0,0 +1 @@
+target
\\ No newline at end of file
diff --git a/vendor/lib b/vendor/lib
index 1..2 160000
--- a/vendor/lib
+++ b/vendor/lib
@@ -1 +1 @@
-Subproject commit 1
+Subproject commit 2
";
        let files = files(patch.as_bytes());
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.from.as_deref(), f.kind, f.lines))
            .collect();
        let entries: Vec<_> = files.iter().map(|f| (f.entry, f.was)).collect();
        assert_eq!(
            entries,
            vec![
                (Entry::File, None),
                (Entry::File, None),
                (Entry::File, None),
                (Entry::File, None),
                (Entry::File, None),
                (Entry::Executable, Some(Entry::File)),
                (Entry::File, None),
                (Entry::Symlink, None),
                (Entry::Submodule, None),
            ]
        );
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
                ("link", None, ChangeKind::Added, Some((1, 0))),
                ("vendor/lib", None, ChangeKind::Modified, None),
            ]
        );
    }
}
