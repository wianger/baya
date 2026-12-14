//! The engine against the shared `VtEngine` contract.

use core_schema::ids::TermId;
use term_vt::GhosttyEngine;

#[test]
fn ghostty_engine_meets_the_contract() {
    testkit::contract::vt_engine(|cols, rows| {
        GhosttyEngine::new(
            TermId(1),
            cols,
            rows,
            term_vt::Config::new(testkit::TERM_PROFILE),
        )
    });
}
