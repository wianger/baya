//! A host's files as its sessions see them (design §7, polish G-4): the
//! roots a session works in, their files found by a fuzzy query, and the
//! `file:` URIs that name them. Shared by collied (the phone's picker) and
//! collie-desktop (its own), so both find the same files the same way.

mod dims;
mod list;
mod rank;
mod read;
mod uri;
mod view;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

pub use list::{Bound, Entry, Listing, exact, inside, list, under};
pub use rank::{Matched, rank};
pub use read::{Kind, kind, mime_of, small_text};
pub use uri::{file_uri, uri_of};
pub use view::{FileRead, Limits, PIECE, Viewed, view, view_file};

/// What names each of a session's roots to a person: its folder's name,
/// with as many parent folders as tell it from the others.
#[must_use]
pub fn labels(roots: &[PathBuf]) -> Vec<String> {
    let parts: Vec<Vec<String>> = roots
        .iter()
        .map(|r| {
            r.components()
                .rev()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .filter(|p| !p.is_empty() && p != "/" && p != "\\")
                .collect()
        })
        .collect();
    (0..roots.len())
        .map(|i| {
            let own = &parts[i];
            let mut depth = 1;
            while depth < own.len()
                && parts
                    .iter()
                    .enumerate()
                    .any(|(j, other)| j != i && other.iter().take(depth).eq(own.iter().take(depth)))
            {
                depth += 1;
            }
            let mut shown: Vec<&str> = own.iter().take(depth).map(String::as_str).collect();
            shown.reverse();
            if shown.is_empty() {
                roots[i].to_string_lossy().into_owned()
            } else {
                shown.join("/")
            }
        })
        .collect()
}

/// A file a query found: which root (0 the workspace, then its extra
/// directories in order), where in it, and which of its characters matched.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub root: usize,
    pub path: String,
    pub dir: bool,
    /// Matched characters' indices in `path` (Unicode scalars).
    pub positions: Vec<usize>,
    score: f64,
}

/// The best hits, and whether every root was listed whole.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Found {
    pub hits: Vec<Hit>,
    pub complete: bool,
}

type Slot = Arc<Mutex<Option<Arc<Listing>>>>;

/// Listings kept per root, so a query per keystroke does not walk the disk
/// each time, and callers asking at once share one walk.
#[derive(Default)]
pub struct Finder {
    roots: Mutex<HashMap<PathBuf, Slot>>,
}

impl std::fmt::Debug for Finder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Finder")
            .field("roots", &roots.len())
            .finish()
    }
}

impl Finder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The `limit` best entries of `roots` for `query`. Blocks while a
    /// root is first listed (at most [`Bound::PICKER`]).
    pub fn find(&self, roots: &[PathBuf], query: &str, limit: usize) -> Found {
        let query = query.trim();
        let mut hits = Vec::new();
        let mut complete = true;
        for (index, root) in roots.iter().enumerate() {
            let listing = self.listing(root);
            complete &= listing.complete;
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            let extra = more(root, query, &listing);
            for entry in listing.entries.iter().chain(extra.iter()) {
                if !seen.insert(entry.path.as_str()) {
                    continue;
                }
                if query.is_empty() && entry.path.contains('/') {
                    // Nothing typed yet: the root's own top level.
                    continue;
                }
                if let Some(m) = rank(query, &entry.path) {
                    hits.push(Hit {
                        root: index,
                        path: entry.path.clone(),
                        dir: entry.dir,
                        positions: m.positions,
                        score: m.score,
                    });
                }
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.path.chars().count().cmp(&b.path.chars().count()))
                .then(a.root.cmp(&b.root))
                .then(a.path.cmp(&b.path))
        });
        hits.truncate(limit);
        Found { hits, complete }
    }

    /// Lists `root` afresh next time: its files may have changed (a turn ended).
    pub fn forget(&self, root: &Path) {
        self.roots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(root);
    }

    fn listing(&self, root: &Path) -> Arc<Listing> {
        let slot = Arc::clone(
            self.roots
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(root.to_path_buf())
                .or_default(),
        );
        // Held while listing: a second caller for this root waits for this walk.
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(listing) = held.as_ref() {
            return Arc::clone(listing);
        }
        let listing = Arc::new(list(root, Bound::PICKER));
        *held = Some(Arc::clone(&listing));
        listing
    }
}

/// For a root not listed whole: the directory the query names walked on
/// its own, and the path it names exactly.
fn more(root: &Path, query: &str, listing: &Listing) -> Vec<Entry> {
    if listing.complete || query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some((dir, _)) = query.rsplit_once('/')
        && !dir.is_empty()
    {
        out.extend(under(root, dir, Bound::PICKER).entries);
    }
    out.extend(exact(root, query));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_say_as_much_as_tells_roots_apart() {
        let roots = [
            PathBuf::from("/home/me/app"),
            PathBuf::from("/home/me/lib"),
            PathBuf::from("/srv/other/app"),
        ];
        assert_eq!(labels(&roots), ["me/app", "lib", "other/app"]);
        assert_eq!(labels(&[PathBuf::from("/x/y")]), ["y"]);
    }

    #[test]
    fn hits_come_from_every_root_best_first() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(a.path().join("src")).unwrap();
        std::fs::write(a.path().join("src/bulk.rs"), "").unwrap();
        std::fs::write(b.path().join("bulky.md"), "").unwrap();
        let finder = Finder::new();
        let roots = [a.path().to_path_buf(), b.path().to_path_buf()];
        let found = finder.find(&roots, "bulk", 10);
        assert!(found.complete);
        let got: Vec<_> = found
            .hits
            .iter()
            .map(|h| (h.root, h.path.as_str()))
            .collect();
        assert_eq!(got, [(0, "src/bulk.rs"), (1, "bulky.md")]);
        // Kept until forgotten.
        std::fs::write(a.path().join("bulk2.rs"), "").unwrap();
        assert_eq!(finder.find(&roots, "bulk2", 10).hits.len(), 0);
        finder.forget(a.path());
        assert_eq!(finder.find(&roots, "bulk2", 10).hits.len(), 1);
        // Nothing typed: the top level of each root.
        let top: Vec<_> = finder
            .find(&roots, "", 10)
            .hits
            .into_iter()
            .map(|h| h.path)
            .collect();
        assert!(top.contains(&"src".to_owned()) && !top.contains(&"src/bulk.rs".to_owned()));
    }
}
