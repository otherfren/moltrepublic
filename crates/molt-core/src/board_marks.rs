//! Task marks (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.5, C§2.2): each seat holds
//! one combined flag set per task, set without a vote. Per `(task, seat)` the
//! higher `n` (a monotone wall-clock stamp in ms) wins; nodes may briefly
//! differ (C§2.2). Pure.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board_fold::{BoardsState, Id};

/// The capability a seat announces when its build reads `TaskMarked`; a
/// mark is emitted only once every seat announced it (D1). A build below
/// it cannot open a log holding a mark.
pub const TASK_MARKS_CAP: &str = "molt-task-marks-v2";

/// One day in ms.
pub const DAY_MS: u64 = 86_400_000;

/// A mark on a task this node does not know goes this long after it
/// arrived here (compaction).
pub const ORPHAN_TTL_MS: u64 = 14 * DAY_MS;

/// How far ahead of this node's clock a stamp counts; a later one is
/// clamped, so a fast clock freezes a seat's marks ten minutes at most.
pub const AHEAD_MS: u64 = 10 * 60 * 1000;

/// Marks one seat may hold here; beyond it the lowest stamps go, so
/// invented ids cannot grow the dump.
pub const MARKS_PER_SEAT: usize = 4096;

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
    /// Personal workflow flags: working_help_problem.
    WorkingHelpProblem,
    /// Personal workflow flags: help_problem.
    HelpProblem,
    /// Personal workflow flags: working_problem.
    WorkingProblem,
    /// Personal workflow flags: working_help.
    WorkingHelp,
    /// Personal workflow flags: help_requested.
    HelpRequested,
}

impl Mark {
    /// Each seat transmits its complete flag set under the existing LWW stamp.
    pub const FLAGS: [Self; 8] = [
        Self::None,
        Self::Working,
        Self::HelpRequested,
        Self::WorkingHelp,
        Self::Problem,
        Self::WorkingProblem,
        Self::HelpProblem,
        Self::WorkingHelpProblem,
    ];
    /// Bits for working, help and problem, respectively.
    pub fn bits(self) -> usize {
        Self::FLAGS.iter().position(|&x| x == self).unwrap_or_default()
    }

    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Mark::None => "none",
            Mark::Working => "working",
            Mark::Done => "done",
            Mark::Problem => "problem",
            Mark::WorkingHelpProblem => "working_help_problem",
            Mark::HelpProblem => "help_problem",
            Mark::WorkingProblem => "working_problem",
            Mark::WorkingHelp => "working_help",
            Mark::HelpRequested => "help_requested",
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
            "working_help_problem" => Some(Mark::WorkingHelpProblem),
            "help_problem" => Some(Mark::HelpProblem),
            "working_problem" => Some(Mark::WorkingProblem),
            "working_help" => Some(Mark::WorkingHelp),
            "help_requested" => Some(Mark::HelpRequested),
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
    /// The stamp as it counts here: clamped to [`AHEAD_MS`] past this
    /// node's clock at arrival.
    #[serde(default)]
    pub eff: u64,
    /// When it arrived here (ms, this node's clock); local, never sent.
    #[serde(default)]
    pub at: u64,
}

impl MarkEntry {
    /// What decides between two marks of one seat: the clamped stamp, then
    /// the sender's own order.
    #[must_use]
    pub fn order(&self) -> (u64, u64) {
        (self.eff, self.n)
    }
}

/// A mark stamped `n` arriving at `now_ms`.
#[must_use]
pub fn arrived(mark: Mark, n: u64, now_ms: u64) -> MarkEntry {
    MarkEntry { mark, n, eff: n.min(now_ms.saturating_add(AHEAD_MS)), at: now_ms }
}

/// Every mark: task id, then seat.
pub type BoardMarks = BTreeMap<Id, BTreeMap<String, MarkEntry>>;

/// Whether `e` would replace what `seat` holds on `task`.
#[must_use]
pub fn is_newer(marks: &BoardMarks, task: &str, seat: &str, e: &MarkEntry) -> bool {
    e.n > 0 && marks.get(task).and_then(|m| m.get(seat)).map_or(true, |s| e.order() > s.order())
}

/// Set `seat`'s mark on `task` if it is newer; returns whether it did.
pub fn set_mark(marks: &mut BoardMarks, task: &str, seat: &str, e: MarkEntry) -> bool {
    if !is_newer(marks, task, seat, &e) {
        return false;
    }
    marks.entry(task.to_string()).or_default().insert(seat.to_string(), e);
    true
}

/// [`set_mark`] for this seat's own mark at `now_ms`: it also replaces an
/// own stamp beyond [`AHEAD_MS`] of the clock (the clock was corrected).
pub fn set_own_mark(marks: &mut BoardMarks, task: &str, seat: &str, e: MarkEntry, now_ms: u64) -> bool {
    let stale = marks
        .get(task)
        .and_then(|m| m.get(seat))
        .is_some_and(|s| s.n > now_ms.saturating_add(AHEAD_MS));
    if stale && e.n > 0 {
        marks.entry(task.to_string()).or_default().insert(seat.to_string(), e);
        return true;
    }
    set_mark(marks, task, seat, e)
}

/// `Some(true)` for an open task, `Some(false)` for a closed one, `None`
/// for an unknown task.
#[must_use]
pub fn task_open(st: &BoardsState, task: &str) -> Option<bool> {
    st.tasks.get(task).map(|t| !t.is_terminal())
}

/// Whether `task` takes a mark now: an open work task; a time conditional
/// never does. `None` for an unknown task.
#[must_use]
pub fn task_markable(st: &BoardsState, task: &str) -> Option<bool> {
    st.tasks.get(task).map(|t| !t.is_terminal() && !t.is_time())
}

/// Compaction, once the closing blocks are final: drop the marks of
/// closed tasks. Returns how many tasks lost theirs.
pub fn prune_terminal(marks: &mut BoardMarks, st: &BoardsState) -> usize {
    let before = marks.len();
    marks.retain(|task, _| task_open(st, task) != Some(false));
    before - marks.len()
}

/// Compaction: drop marks on tasks the board does not hold that arrived
/// more than [`ORPHAN_TTL_MS`] before `now_ms`. Returns how many.
pub fn expire_orphans(marks: &mut BoardMarks, st: &BoardsState, now_ms: u64) -> usize {
    expire_unknown(marks, now_ms, |task| st.tasks.contains_key(task))
}

/// Apply the same orphan window to a workflow task index.
pub fn expire_unknown(marks: &mut BoardMarks, now_ms: u64, known: impl Fn(&str) -> bool) -> usize {
    let mut gone = 0;
    marks.retain(|task, by| {
        if !known(task) {
            let before = by.len();
            by.retain(|_, e| e.at.saturating_add(ORPHAN_TTL_MS) >= now_ms);
            gone += before - by.len();
        }
        !by.is_empty()
    });
    gone
}

/// Keep at most [`MARKS_PER_SEAT`] of `seat`'s marks, the highest stamps.
/// Returns how many went.
pub fn cap_seat(marks: &mut BoardMarks, seat: &str) -> usize {
    let mut held: Vec<((u64, u64), Id)> =
        marks.iter().filter_map(|(t, by)| by.get(seat).map(|e| (e.order(), t.clone()))).collect();
    if held.len() <= MARKS_PER_SEAT {
        return 0;
    }
    held.sort();
    let cut = held.len() - MARKS_PER_SEAT;
    for (_, t) in held.into_iter().take(cut) {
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

/// C§7: an open task counts finished with a done mark and no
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
