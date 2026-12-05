//! Task marks (`docs/06_robo_scrum.md` §4.5, C§2.2): each seat holds at
//! most one mark per task, set without a vote. Per `(task, seat)` the
//! higher `n` (a monotone wall-clock stamp in ms) wins; nodes may briefly
//! differ (C§2.2). Pure.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board_fold::{BoardsState, Id};

/// The capability a seat announces when its build reads `TaskMarked`; a
/// mark is emitted only once every seat announced it (D1). A build below
/// it cannot open a log holding a mark.
pub const TASK_MARKS_CAP: &str = "molt-task-marks-v1";

/// One day in ms.
pub const DAY_MS: u64 = 86_400_000;

/// A mark on a task this node does not know goes after this long.
pub const ORPHAN_TTL_MS: u64 = 14 * DAY_MS;

/// How far ahead of this node's clock a stamp may be.
pub const MAX_AHEAD_MS: u64 = DAY_MS;

/// Orphans one seat may hold here; beyond it the oldest go, so invented
/// ids cannot grow the dump.
pub const ORPHANS_PER_SEAT: usize = 4096;

/// One seat's mark on a task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    /// No mark; stored as a tombstone so an older mark cannot come back.
    #[default]
    None,
    /// "I am on it" (blue).
    Working,
    /// Done (green).
    Done,
    /// A problem (red).
    Problem,
}

impl Mark {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Mark::None => "none",
            Mark::Working => "working",
            Mark::Done => "done",
            Mark::Problem => "problem",
        }
    }

    /// Parse the wire spelling.
    #[must_use]
    pub fn parse(s: &str) -> Option<Mark> {
        match s {
            "none" => Some(Mark::None),
            "working" => Some(Mark::Working),
            "done" => Some(Mark::Done),
            "problem" => Some(Mark::Problem),
            _ => None,
        }
    }
}

/// A seat's mark as stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkEntry {
    /// The mark (`none` = removed).
    pub mark: Mark,
    /// The sender's stamp: ms since the epoch, monotone per device.
    pub n: u64,
}

/// Every mark: task id, then seat.
pub type BoardMarks = BTreeMap<Id, BTreeMap<String, MarkEntry>>;

/// Whether a mark at `n` would replace what `seat` holds on `task`.
#[must_use]
pub fn is_newer(marks: &BoardMarks, task: &str, seat: &str, n: u64) -> bool {
    n > 0 && marks.get(task).and_then(|m| m.get(seat)).map_or(true, |e| n > e.n)
}

/// Set `seat`'s mark on `task` if it is newer; returns whether it did.
pub fn set_mark(marks: &mut BoardMarks, task: &str, seat: &str, e: MarkEntry) -> bool {
    if !is_newer(marks, task, seat, e.n) {
        return false;
    }
    marks.entry(task.to_string()).or_default().insert(seat.to_string(), e);
    true
}

/// `Some(true)` for a task of an open story, `Some(false)` for one of a
/// terminal story, `None` for an unknown task.
#[must_use]
pub fn task_open(st: &BoardsState, task: &str) -> Option<bool> {
    let t = st.tasks.get(task)?;
    Some(st.stories.get(&t.story).is_some_and(|s| !s.is_terminal()))
}

/// The marks a live fold step drops: a task `before` held that `after`
/// lost, or one whose story `after` closed. An unknown task stays.
#[must_use]
pub fn dropped_by_step(marks: &BoardMarks, before: &BoardsState, after: &BoardsState) -> Vec<Id> {
    marks
        .keys()
        .filter(|t| match task_open(after, t) {
            Some(open) => !open,
            None => before.tasks.contains_key(*t),
        })
        .cloned()
        .collect()
}

/// After a refold: drop the marks of closed stories only. Returns how many
/// tasks lost their marks.
pub fn prune_terminal(marks: &mut BoardMarks, st: &BoardsState) -> usize {
    let before = marks.len();
    marks.retain(|task, _| task_open(st, task) != Some(false));
    before - marks.len()
}

/// Whether an orphan stamped `n` is past [`ORPHAN_TTL_MS`] at `now_ms`.
#[must_use]
pub fn orphan_expired(n: u64, now_ms: u64) -> bool {
    n.saturating_add(ORPHAN_TTL_MS) < now_ms
}

/// Drop the expired marks on tasks the board does not hold. Returns how many.
pub fn expire_orphans(marks: &mut BoardMarks, st: &BoardsState, now_ms: u64) -> usize {
    let mut gone = 0;
    marks.retain(|task, by| {
        if !st.tasks.contains_key(task) {
            let before = by.len();
            by.retain(|_, e| !orphan_expired(e.n, now_ms));
            gone += before - by.len();
        }
        !by.is_empty()
    });
    gone
}

/// Keep at most [`ORPHANS_PER_SEAT`] of `seat`'s marks on unknown tasks,
/// the highest `n`. Returns how many went.
pub fn cap_orphans(marks: &mut BoardMarks, st: &BoardsState, seat: &str) -> usize {
    let mut orphans: Vec<(u64, Id)> = marks
        .iter()
        .filter(|(t, _)| !st.tasks.contains_key(*t))
        .filter_map(|(t, by)| by.get(seat).map(|e| (e.n, t.clone())))
        .collect();
    if orphans.len() <= ORPHANS_PER_SEAT {
        return 0;
    }
    orphans.sort();
    let cut = orphans.len() - ORPHANS_PER_SEAT;
    for (_, t) in orphans.into_iter().take(cut) {
        if let Some(by) = marks.get_mut(&t) {
            by.remove(seat);
            if by.is_empty() {
                marks.remove(&t);
            }
        }
    }
    cut
}

/// The visible marks on `task`, by seat; `none` tombstones left out.
#[must_use]
pub fn visible(marks: &BoardMarks, task: &str) -> Vec<(String, Mark)> {
    marks
        .get(task)
        .into_iter()
        .flatten()
        .filter(|(_, e)| e.mark != Mark::None)
        .map(|(s, e)| (s.clone(), e.mark))
        .collect()
}

/// C§7: a task of an open story counts finished with a done mark and no
/// problem mark (red beats green).
#[must_use]
pub fn finished_by_marks(marks: &BoardMarks, task: &str) -> bool {
    let v = visible(marks, task);
    v.iter().any(|(_, m)| *m == Mark::Done) && !v.iter().any(|(_, m)| *m == Mark::Problem)
}

/// A task id as the fold mints it: 32 lowercase hex.
#[must_use]
pub fn valid_task_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests;
