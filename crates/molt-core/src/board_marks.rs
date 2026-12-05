//! Task marks (`docs/06_robo_scrum.md` §4.5, C§2.2): each seat holds at
//! most one mark per task, set without a vote. Per `(task, seat)` the
//! higher `n` wins, so duplicated and reordered delivery converge. Pure.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board_fold::{BoardsState, Id};

/// The capability a seat announces when its build reads `TaskMarked`; a
/// mark is emitted only once every seat announced it (D1).
pub const TASK_MARKS_CAP: &str = "molt-task-marks-v1";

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

/// A seat's mark and the counter it was set at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkEntry {
    /// The mark (`none` = removed).
    pub mark: Mark,
    /// The seat's counter; the higher one wins.
    pub n: u64,
}

/// Every mark: task id, then seat.
pub type BoardMarks = BTreeMap<Id, BTreeMap<String, MarkEntry>>;

/// Whether a mark at `n` would replace what `seat` holds on `task`.
#[must_use]
pub fn is_newer(marks: &BoardMarks, task: &str, seat: &str, n: u64) -> bool {
    n > 0 && marks.get(task).and_then(|m| m.get(seat)).map_or(true, |e| n > e.n)
}

/// Set `seat`'s mark on `task` if `n` is newer; returns whether it did.
pub fn set_mark(marks: &mut BoardMarks, task: &str, seat: &str, mark: Mark, n: u64) -> bool {
    if !is_newer(marks, task, seat, n) {
        return false;
    }
    marks.entry(task.to_string()).or_default().insert(seat.to_string(), MarkEntry { mark, n });
    true
}

/// `Some(true)` for a task of an open story, `Some(false)` for one of a
/// terminal story, `None` for an unknown task.
#[must_use]
pub fn task_open(st: &BoardsState, task: &str) -> Option<bool> {
    let t = st.tasks.get(task)?;
    Some(st.stories.get(&t.story).is_some_and(|s| !s.is_terminal()))
}

/// Drop the marks of tasks of terminal stories, and with `unknown` those of
/// tasks the board does not hold. Returns how many tasks lost their marks.
pub fn prune(marks: &mut BoardMarks, st: &BoardsState, unknown: bool) -> usize {
    let before = marks.len();
    marks.retain(|task, _| match task_open(st, task) {
        Some(open) => open,
        None => !unknown,
    });
    before - marks.len()
}

/// The marks one fold step drops: a task `before` held that `after` lost,
/// or one whose story `after` closed.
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

/// Forget every mark of `seat` (a new device restarts its counter).
pub fn forget_seat(marks: &mut BoardMarks, seat: &str) -> bool {
    let mut any = false;
    marks.retain(|_, by| {
        any |= by.remove(seat).is_some();
        !by.is_empty()
    });
    any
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
