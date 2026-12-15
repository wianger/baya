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
use std::time::{Duration, Instant};

pub use list::{Bound, Entry, Listing, exact, inside, list, under};
pub use rank::{Matched, rank};
pub use read::{Kind, kind, mime_of, small_text};
pub use uri::{file_uri, uri_of};
pub use view::{FileRead, Limits, PIECE, Reader, Viewed, reader, view, view_file};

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

/// A root's listing and when it was made.
type Slot = Arc<Mutex<Option<(Instant, Arc<Listing>)>>>;

/// How long a listing is kept: long enough for a query per keystroke,
/// short enough that a file made meanwhile (an editor, a build) is soon
/// found without waiting for a turn to end.
pub const KEPT: Duration = Duration::from_secs(10);

/// The most roots whose listings are kept; the least recently asked go.
const ROOTS_KEPT: usize = 8;

/// Listings kept per root, so a query per keystroke does not walk the disk
/// each time, and callers asking at once share one walk. A listing lasts
/// [`KEPT`]; one the walk could not finish reading is not kept.
#[derive(Default)]
pub struct Finder {
    roots: Mutex<HashMap<PathBuf, (Instant, Slot)>>,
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
        let slot = {
            let mut roots = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            // What has not been asked for in a while goes: a workspace
            // since removed with it.
            roots.retain(|_, (asked, _)| now.duration_since(*asked) < KEPT);
            if !roots.contains_key(root) && roots.len() >= ROOTS_KEPT {
                let oldest = roots
                    .iter()
                    .min_by_key(|(_, (asked, _))| *asked)
                    .map(|(r, _)| r.clone());
                if let Some(oldest) = oldest {
                    roots.remove(&oldest);
                }
            }
            let (asked, slot) = roots
                .entry(root.to_path_buf())
                .or_insert_with(|| (now, Slot::default()));
            *asked = now;
            Arc::clone(slot)
        };
        // Held while listing: a second caller for this root waits for this walk.
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((made, listing)) = held.as_ref()
            && made.elapsed() < KEPT
        {
            return Arc::clone(listing);
        }
        let listing = Arc::new(list(root, Bound::PICKER));
        *held = (!listing.failed).then(|| (Instant::now(), Arc::clone(&listing)));
        listing
    }
}

/// The path the query names exactly, as the disk has it now (made since
/// the listing, or past its bound); and, for a root not listed whole, the
/// directory the query names walked on its own.
fn more(root: &Path, query: &str, listing: &Listing) -> Vec<Entry> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if !listing.complete
        && let Some((dir, _)) = query.rsplit_once('/')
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

    #[test]
    fn a_file_made_after_the_listing_is_found_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [dir.path().to_owned()];
        let finder = Finder::new();
        assert!(finder.find(&roots, "", 10).complete);
        std::fs::write(roots[0].join("made.rs"), "x").unwrap();
        let found = finder.find(&roots, "made.rs", 10);
        assert_eq!(
            found
                .hits
                .iter()
                .map(|h| h.path.as_str())
                .collect::<Vec<_>>(),
            ["made.rs"]
        );
    }

    #[test]
    fn a_root_that_cannot_be_read_is_not_complete_nor_kept() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [dir.path().join("later")];
        let finder = Finder::new();
        let found = finder.find(&roots, "", 10);
        assert!(!found.complete && found.hits.is_empty());
        std::fs::create_dir(&roots[0]).unwrap();
        std::fs::write(roots[0].join("a.rs"), "x").unwrap();
        let found = finder.find(&roots, "a", 10);
        assert!(found.complete);
        assert_eq!(found.hits.len(), 1);
    }
}
