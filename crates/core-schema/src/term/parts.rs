//! Snapshots too large for one frame, as parts.
//!
//! A row is bounded (at most [`MAX_DIM`](super::MAX_DIM) cells of at most
//! [`MAX_CELL_TEXT`](super::MAX_CELL_TEXT) bytes, links of at most
//! [`MAX_URI`](super::MAX_URI) bytes, its styles), well within a frame, so
//! parts of whole rows always fit; a whole screen of them need not.

use std::collections::{BTreeMap, BTreeSet};

use super::{Row, StyleEntry, TermFrame, TermLines, TermSnapshot};
use crate::codec;
use crate::ids::StyleId;

/// What a part costs past its rows and styles, at most.
const PART_HEAD: usize = 64;

impl TermSnapshot {
    /// The snapshot as frames of about `budget` bytes each: itself if it
    /// fits, else [`TermFrame::Lines`] parts of its first rows, each of at
    /// least one row, then the snapshot with the rows that fit beside the
    /// rest of it. Each style goes with the first part whose rows use it.
    #[must_use]
    pub fn into_parts(self, budget: usize) -> Vec<TermFrame> {
        if codec::encode(&self).len() <= budget {
            return vec![TermFrame::Snapshot(self)];
        }
        let mut snapshot = self;
        let lines = std::mem::take(&mut snapshot.lines);
        let table: BTreeMap<StyleId, StyleEntry> = std::mem::take(&mut snapshot.styles)
            .into_iter()
            .map(|entry| (entry.id, entry))
            .collect();
        let cost = |row: &Row| {
            codec::encode(row).len()
                + used(row)
                    .filter_map(|id| table.get(&id))
                    .map(|entry| codec::encode(entry).len())
                    .sum::<usize>()
        };
        let costs: Vec<usize> = lines.iter().map(cost).collect();
        // The rows that stay with the snapshot are as many of the last as
        // fit beside its other fields; those before them go in parts.
        let mut room = budget.saturating_sub(codec::encode(&snapshot).len());
        let mut parted = lines.len();
        while parted > 0 && costs[parted - 1] <= room {
            room -= costs[parted - 1];
            parted -= 1;
        }
        let mut lines = lines;
        let tail = lines.split_off(parted);
        let mut sent = BTreeSet::new();
        let mut frames = Vec::new();
        let mut part = Vec::new();
        let mut size = PART_HEAD;
        let mut close = |part: Vec<Row>, frames: &mut Vec<TermFrame>| {
            frames.push(TermFrame::Lines(TermLines {
                term_id: snapshot.term_id,
                frame_no: snapshot.frame_no,
                styles: first_used(&part, &table, &mut sent),
                lines: part,
            }));
        };
        for (row, cost) in lines.into_iter().zip(costs) {
            if !part.is_empty() && size + cost > budget {
                close(std::mem::take(&mut part), &mut frames);
                size = PART_HEAD;
            }
            size += cost;
            part.push(row);
        }
        if !part.is_empty() {
            close(part, &mut frames);
        }
        snapshot.lines = tail;
        snapshot.styles = first_used(&snapshot.lines, &table, &mut sent);
        frames.push(TermFrame::Snapshot(snapshot));
        frames
    }
}

fn used(row: &Row) -> impl Iterator<Item = StyleId> + '_ {
    row.runs.iter().map(|run| run.cell.style)
}

/// The styles `rows` use that are not in `sent`, now in it.
fn first_used(
    rows: &[Row],
    table: &BTreeMap<StyleId, StyleEntry>,
    sent: &mut BTreeSet<StyleId>,
) -> Vec<StyleEntry> {
    rows.iter()
        .flat_map(used)
        .filter(|id| sent.insert(*id))
        .filter_map(|id| table.get(&id).cloned())
        .collect()
}
