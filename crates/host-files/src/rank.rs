//! Fuzzy finding, after fzy: the query's characters in order anywhere in
//! a path, scored for matching where words begin and for running on, then
//! against gaps. A query that matches within the file's own name scores
//! above one spread over its directories. Case is ignored unless the
//! query has a capital.

/// A path the query matched, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct Matched {
    pub score: f64,
    /// The matched characters' indices in the path (Unicode scalars).
    pub positions: Vec<usize>,
}

const GAP_LEADING: f64 = -0.005;
const GAP_TRAILING: f64 = -0.005;
const GAP_INNER: f64 = -0.01;
const CONSECUTIVE: f64 = 1.0;
const AFTER_SLASH: f64 = 0.9;
const AFTER_WORD: f64 = 0.8;
const CAPITAL: f64 = 0.7;
const AFTER_DOT: f64 = 0.6;
/// Matching within the file's name rather than across its directories.
const IN_NAME: f64 = 1.5;

/// Longer queries or paths are not scored (a path that long is not typed).
const MOST_QUERY: usize = 128;
const MOST_PATH: usize = 2048;

/// `path` scored for `query`, or nothing if it does not match. An empty
/// query matches everything equally.
#[must_use]
pub fn rank(query: &str, path: &str) -> Option<Matched> {
    let needle: Vec<char> = query.chars().collect();
    let hay: Vec<char> = path.chars().collect();
    if needle.is_empty() {
        return Some(Matched {
            score: 0.0,
            positions: Vec::new(),
        });
    }
    if needle.len() > MOST_QUERY || hay.len() > MOST_PATH {
        return None;
    }
    let exact_case = needle.iter().any(|c| c.is_uppercase());
    let fold = |c: char| {
        if exact_case {
            c
        } else {
            c.to_lowercase().next().unwrap_or(c)
        }
    };
    let needle: Vec<char> = needle.into_iter().map(fold).collect();
    let folded: Vec<char> = hay.iter().copied().map(fold).collect();
    if !subsequence(&needle, &folded) {
        return None;
    }
    let whole = score(&needle, &folded, &hay, 0);
    // The file's own name, when the query does not name directories.
    let name_at = hay.iter().rposition(|c| *c == '/').map_or(0, |i| i + 1);
    let in_name = (name_at > 0
        && !needle.contains(&'/')
        && subsequence(&needle, &folded[name_at..]))
    .then(|| {
        let mut m = score(&needle, &folded[name_at..], &hay[name_at..], name_at);
        m.score += IN_NAME;
        m
    });
    Some(match in_name {
        Some(name) if name.score >= whole.score => name,
        _ => whole,
    })
}

fn subsequence(needle: &[char], hay: &[char]) -> bool {
    let mut rest = hay.iter();
    needle.iter().all(|n| rest.any(|h| h == n))
}

/// How well `hay[i]` starts something, from the character before it.
fn bonus(prev: Option<char>, cur: char) -> f64 {
    if !cur.is_alphanumeric() {
        return 0.0;
    }
    match prev {
        None | Some('/' | '\\') => AFTER_SLASH,
        Some('-' | '_' | ' ') => AFTER_WORD,
        Some('.') => AFTER_DOT,
        Some(p) if p.is_lowercase() && cur.is_uppercase() => CAPITAL,
        Some(_) => 0.0,
    }
}

/// fzy's scoring over `folded` (compared) and `original` (for word
/// boundaries), its positions offset by `shift`.
#[expect(
    clippy::float_cmp,
    reason = "the walk back compares a score with the very sums it was made of"
)]
fn score(needle: &[char], folded: &[char], original: &[char], shift: usize) -> Matched {
    let (n, m) = (needle.len(), folded.len());
    if n == m {
        return Matched {
            score: f64::INFINITY,
            positions: (shift..shift + m).collect(),
        };
    }
    let bonuses: Vec<f64> = (0..m)
        .map(|j| bonus(j.checked_sub(1).map(|p| original[p]), original[j]))
        .collect();
    // d: best ending with needle[i] at hay[j]; best: best of needle[..=i] in hay[..=j].
    let mut d = vec![vec![f64::NEG_INFINITY; m]; n];
    let mut best = vec![vec![f64::NEG_INFINITY; m]; n];
    for i in 0..n {
        let gap = if i + 1 == n { GAP_TRAILING } else { GAP_INNER };
        let mut running = f64::NEG_INFINITY;
        for j in 0..m {
            if needle[i] == folded[j] {
                let here = if i == 0 {
                    #[expect(clippy::cast_precision_loss, reason = "a path is at most 2048 long")]
                    let lead = j as f64 * GAP_LEADING;
                    lead + bonuses[j]
                } else if j > 0 {
                    (best[i - 1][j - 1] + bonuses[j]).max(d[i - 1][j - 1] + CONSECUTIVE)
                } else {
                    f64::NEG_INFINITY
                };
                d[i][j] = here;
                running = here.max(running + gap);
            } else {
                running += gap;
            }
            best[i][j] = running;
        }
    }
    // Back from the end: where each character of the needle was taken.
    let mut positions = vec![0; n];
    let mut must_match = false;
    let mut j = m;
    for i in (0..n).rev() {
        while j > 0 {
            j -= 1;
            let take = d[i][j] > f64::NEG_INFINITY && (must_match || d[i][j] == best[i][j]);
            if take {
                // A run continues into this match only if that is what scored.
                must_match = i > 0 && j > 0 && d[i][j] == d[i - 1][j - 1] + CONSECUTIVE;
                positions[i] = shift + j;
                break;
            }
        }
    }
    Matched {
        score: best[n - 1][m - 1],
        positions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order<'a>(query: &str, paths: &[&'a str]) -> Vec<&'a str> {
        let mut found: Vec<(f64, &str)> = paths
            .iter()
            .filter_map(|p| rank(query, p).map(|m| (m.score, *p)))
            .collect();
        found.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
        found.into_iter().map(|(_, p)| p).collect()
    }

    #[test]
    fn the_files_own_name_comes_before_its_directories() {
        assert_eq!(
            order(
                "main",
                &["src/main/lib.rs", "crates/x/src/main.rs", "README.md"]
            ),
            ["crates/x/src/main.rs", "src/main/lib.rs"]
        );
    }

    #[test]
    fn word_starts_and_runs_beat_scattered_letters() {
        assert_eq!(
            order(
                "bulk",
                &["docs/bundle-lookup.md", "crates/core-schema/src/bulk.rs"]
            ),
            ["crates/core-schema/src/bulk.rs", "docs/bundle-lookup.md"]
        );
        assert_eq!(
            order(
                "cs/bu",
                &["crates/core-schema/src/bulk.rs", "docs/build.md"]
            ),
            ["docs/build.md", "crates/core-schema/src/bulk.rs"]
        );
    }

    #[test]
    fn positions_are_where_it_matched() {
        let m = rank("lib", "src/lib.rs").unwrap();
        assert_eq!(m.positions, [4, 5, 6]);
        let m = rank("srs", "src/lib.rs").unwrap();
        assert_eq!(m.positions.len(), 3);
        assert_eq!(m.positions[0], 0);
    }

    #[test]
    fn case_matters_only_when_asked_for() {
        assert!(rank("readme", "README.md").is_some());
        assert!(rank("README", "readme.md").is_none());
        assert!(rank("Readme", "Readme.md").is_some());
    }

    #[test]
    fn what_does_not_match_is_nothing() {
        assert!(rank("xyz", "src/lib.rs").is_none());
        assert_eq!(rank("", "anything").unwrap().score, 0.0);
    }
}
