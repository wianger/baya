//! An engine reads its terminal as the runtime says the terminal is: the
//! cell size programs are told, and whether a grapheme cluster is one
//! character, from the start and after a full reset.

use core_ports::{TermProfile, VtEngine as _};
use core_schema::ids::TermId;
use core_schema::term::CellPx;
use term_vt::{Config, GhosttyEngine};

/// A family emoji, three people joined: one character as a cluster, three
/// otherwise.
const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";

/// The cursor's column after the family, before and after a full reset.
fn columns(profile: TermProfile) -> (u16, u16, CellPx) {
    let mut vt = GhosttyEngine::new(TermId(1), 20, 2, Config::new(profile));
    vt.watch(true);
    vt.feed(FAMILY.as_bytes());
    let before = vt.snapshot().cursor.col;
    vt.feed(b"\x1bc");
    vt.feed(FAMILY.as_bytes());
    let snapshot = vt.snapshot();
    (before, snapshot.cursor.col, snapshot.cell_px)
}

#[test]
fn the_runtimes_profile_is_how_the_terminal_is_read() {
    let clusters = TermProfile {
        cell_px: CellPx {
            width: 9,
            height: 18,
        },
        grapheme_clusters: true,
    };
    let (before, after, cell) = columns(clusters);
    assert_eq!((before, after), (2, 2));
    assert_eq!(cell, clusters.cell_px);
    let apart = TermProfile {
        grapheme_clusters: false,
        ..clusters
    };
    let (before, after, _) = columns(apart);
    assert!(before > 2, "{before}");
    assert_eq!(after, before);
}
