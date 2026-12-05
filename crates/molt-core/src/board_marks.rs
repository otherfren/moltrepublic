//! Task marks (`docs/06_robo_scrum.md` §4.5, C§2.2): each seat holds at
//! most one mark per task, set without a vote. Per `(task, seat)` the
//! higher `(inc, n)` wins, so duplicated and reordered delivery and a
//! seat's new device converge. Pure.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::board_fold::{BoardsState, Id};

/// The capability a seat announces when its build reads `TaskMarked`; a
/// mark is emitted only once every seat announced it (D1). A build below
/// it cannot open a log holding a mark.
pub const TASK_MARKS_CAP: &str = "molt-task-marks-v1";

/// Marks a seat may keep on tasks this node does not know yet; beyond it
/// the oldest go, so invented ids cannot grow the dump.
pub const ORPHANS_PER_SEAT: usize = 64;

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
    /// The seat's counter within its incarnation.
    pub n: u64,
    /// The seat's incarnation: the height of its latest `Restored` block.
    #[serde(default)]
    pub inc: u64,
    /// The sender's board revision when it marked: the task existed there.
    #[serde(default)]
    pub rev: u64,
}

impl MarkEntry {
    /// What decides between two marks of one seat.
    #[must_use]
    pub fn order(&self) -> (u64, u64) {
        (self.inc, self.n)
    }
}

/// Every mark: task id, then seat.
pub type BoardMarks = BTreeMap<Id, BTreeMap<String, MarkEntry>>;

/// A seat's marks on unknown tasks, by `(inc, n)`.
type Orphans = BTreeMap<String, Vec<((u64, u64), Id)>>;

/// Whether a mark at `(inc, n)` would replace what `seat` holds on `task`.
#[must_use]
pub fn is_newer(marks: &BoardMarks, task: &str, seat: &str, inc: u64, n: u64) -> bool {
    n > 0 && marks.get(task).and_then(|m| m.get(seat)).map_or(true, |e| (inc, n) > e.order())
}

/// Set `seat`'s mark on `task` if it is newer; returns whether it did.
pub fn set_mark(marks: &mut BoardMarks, task: &str, seat: &str, e: MarkEntry) -> bool {
    if !is_newer(marks, task, seat, e.inc, e.n) {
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

/// THE drop predicate: a mark stays on an open story's task, and on an
/// unknown task only while this board is behind the sender's (`rev`):
/// once it is not, the task was removed.
#[must_use]
pub fn keeps(st: &BoardsState, task: &str, rev: u64) -> bool {
    match task_open(st, task) {
        Some(open) => open,
        None => st.rev < rev,
    }
}

/// Apply [`keeps`] to every mark, then keep at most [`ORPHANS_PER_SEAT`]
/// marks per seat on unknown tasks (the highest `(inc, n)`). Returns how
/// many marks went.
pub fn prune(marks: &mut BoardMarks, st: &BoardsState) -> usize {
    let mut gone = 0;
    let mut orphans = Orphans::new();
    for (task, by) in marks.iter_mut() {
        let before = by.len();
        by.retain(|_, e| keeps(st, task, e.rev));
        gone += before - by.len();
        if !st.tasks.contains_key(task) {
            for (seat, e) in by.iter() {
                orphans.entry(seat.clone()).or_default().push((e.order(), task.clone()));
            }
        }
    }
    let mut excess: BTreeSet<(Id, String)> = BTreeSet::new();
    for (seat, mut list) in orphans {
        if list.len() > ORPHANS_PER_SEAT {
            list.sort();
            let cut = list.len() - ORPHANS_PER_SEAT;
            excess.extend(list.into_iter().take(cut).map(|(_, t)| (t, seat.clone())));
        }
    }
    for (task, seat) in &excess {
        if let Some(by) = marks.get_mut(task) {
            gone += usize::from(by.remove(seat).is_some());
        }
    }
    marks.retain(|_, by| !by.is_empty());
    gone
}

/// A `Restored` block at `height` gave `seat` a new device: its marks from
/// before go. Returns how many.
pub fn drop_below(marks: &mut BoardMarks, seat: &str, height: u64) -> usize {
    let mut gone = 0;
    marks.retain(|_, by| {
        if by.get(seat).is_some_and(|e| e.inc < height) {
            by.remove(seat);
            gone += 1;
        }
        !by.is_empty()
    });
    gone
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
