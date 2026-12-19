//! The IDs the worker writes for what an agent names, kept apart by
//! origin so that none can stand for another, whatever an agent calls
//! things:
//!
//! - an agent's own: `a:<n>:<child>:<id>`, `<child>` the subagent's
//!   session it came from (`n` bytes, empty for the session's own);
//! - one an adapter made where the agent named nothing (a message it
//!   streamed without an ID, the plan of an agent without plan IDs):
//!   `m:<n>:<child>:<id>`;
//! - one the worker gave in place of an agent's ID reused from an earlier
//!   turn: `g:<turn>:<the ID it replaces>`.
//!
//! Each starts with its origin, and the child is counted out, so each
//! string reads back one way only.

/// What an agent named `id`, in `child`'s session or the session's own.
#[must_use]
pub fn agent(child: Option<&str>, id: &str) -> String {
    of('a', child, id)
}

/// What an adapter named `id` where the agent named nothing.
#[must_use]
pub fn minted(child: Option<&str>, id: &str) -> String {
    of('m', child, id)
}

/// What the worker names, in `turn`, an ID written by an earlier turn
/// that the agent used again.
#[must_use]
pub fn generated(turn: u32, reused: &str) -> String {
    format!("g:{turn}:{reused}")
}

fn of(origin: char, child: Option<&str>, id: &str) -> String {
    let child = child.unwrap_or_default();
    format!("{origin}:{}:{child}:{id}", child.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IDs of different origins, children or turns are never the same
    /// string, however the agent's IDs are spelled.
    #[test]
    fn no_two_origins_meet() {
        let tricky = [
            "m",
            "m@turn2",
            "g:2:a:0::m",
            "a:0::m",
            "x/m",
            ":",
            "",
            "1:x",
        ];
        let mut all = Vec::new();
        for id in tricky {
            for child in [None, Some("x"), Some("x:1"), Some("")] {
                all.push(agent(child, id));
                all.push(minted(child, id));
            }
            all.push(generated(2, &agent(None, id)));
            all.push(generated(3, &agent(None, id)));
        }
        // `Some("")` and `None` are both the session's own.
        let mut seen = std::collections::BTreeSet::new();
        for id in &all {
            seen.insert(id.clone());
        }
        let distinct = tricky.len() * (3 * 2 + 2);
        assert_eq!(seen.len(), distinct, "{all:#?}");
    }
}
