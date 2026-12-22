//! The boards as one read (`docs_archive/robo_scrum/board_graph.md` §3): the typed
//! contract the GUI and the `board_view` tool read. Built from the fold
//! state and its derivation only; field names are wire names.

use serde::{Deserialize, Serialize};

use crate::board_fold::{derive, is_hex32, BoardsState, Derived, Id, Phase, Task, TaskKind, TaskStatus, Verdict};
use crate::board_marks::{finished_by_marks, task_markable, visible, BoardMarks, Mark};
use crate::datetime::fmt_datetime;

/// Everything on every board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardView {
    /// The fold revision; a package's `base_rev`.
    pub rev: u64,
    /// Planning, then execution, then finished; by title, then id.
    pub boards: Vec<BoardEntry>,
    /// In board order, then by rank.
    pub tasks: Vec<TaskEntry>,
}

/// One board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardEntry {
    /// 32 hex.
    pub id: Id,
    /// One line.
    pub title: String,
    /// Free text.
    pub details: String,
    /// `planning | execution | finished`.
    pub state: Phase,
    /// Every board it waits for.
    pub waits_for: Vec<Id>,
    /// The boards of `waits_for` not finished yet.
    pub waits_for_open: Vec<Id>,
    /// The voted priority: every task of the board, closed ones too.
    pub order: Vec<Id>,
    /// Done tasks of the tasks not discarded.
    pub progress: Progress,
    /// An open task on it carries a problem mark (the red dot).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub problem: bool,
}

/// A board's progress: discarded tasks leave the total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Done by verdict, or open with a done mark and no problem mark.
    pub tasks_done: u32,
    /// Tasks not discarded.
    pub tasks: u32,
}

/// One task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEntry {
    /// 32 hex.
    pub id: Id,
    /// The board it belongs to.
    pub board: Id,
    /// One line.
    pub title: String,
    /// `kind: work | time` and the kind's fields.
    #[serde(flatten)]
    pub kind: TaskKindView,
    /// `done | discarded`, `null` while open.
    pub verdict: Option<Verdict>,
    /// `waiting | in_progress | done | discarded`.
    pub status: TaskStatus,
    /// What it waits for; all empty unless waiting.
    pub waits: WaitsView,
    /// Every task it waits for, done ones too: the graph's edges.
    pub waits_for: Vec<Id>,
    /// 1-based place in its board's order.
    pub rank: u32,
    /// The seats' marks, by seat; only while it takes marks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<SeatMark>,
    /// The reading seat marks it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
    /// It takes a mark now (`board_marks::task_markable`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub markable: bool,
    /// The channel key of its task chat while a thread of it is visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
}

impl TaskEntry {
    /// Tagged human.
    #[must_use]
    pub fn human(&self) -> bool {
        matches!(self.kind, TaskKindView::Work { human: true, .. })
    }
}

/// The reserved topic prefix of a task chat.
pub const TASK_TOPIC_PREFIX: &str = "task:";

/// The prefix story chats used; still reserved so no free topic takes it.
pub const STORY_TOPIC_PREFIX: &str = "story:";

/// The topic name of task `id`'s chat.
#[must_use]
pub fn task_topic(id: &str) -> String {
    format!("{TASK_TOPIC_PREFIX}{id}")
}

/// The task a topic name reserves: the exact prefix and 32 lowercase hex.
#[must_use]
pub fn task_of_topic(name: &str) -> Option<Id> {
    name.strip_prefix(TASK_TOPIC_PREFIX)
        .filter(|id| is_hex32(id))
        .map(str::to_string)
}

/// The prefix a request's discussion is named with.
pub const REQUEST_TOPIC_PREFIX: &str = "request:";

/// The topic name of the discussion of request `id` (64 lowercase hex).
#[must_use]
pub fn request_topic(id: &str) -> String {
    format!("{REQUEST_TOPIC_PREFIX}{}", id.get(..32).unwrap_or(id))
}

/// The first half of the request id a topic name reserves: the exact prefix
/// and 32 lowercase hex.
#[must_use]
pub fn request_of_topic(name: &str) -> Option<&str> {
    name.strip_prefix(REQUEST_TOPIC_PREFIX).filter(|id| is_hex32(id))
}

/// Whether a free topic name falls under the request prefix (any case).
#[must_use]
pub fn is_request_topic(name: &str) -> bool {
    has_prefix(name.trim(), REQUEST_TOPIC_PREFIX)
}

fn has_prefix(name: &str, prefix: &str) -> bool {
    name.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Whether a free topic name falls under a reserved prefix (any case).
#[must_use]
pub fn is_reserved_topic(name: &str) -> bool {
    let name = name.trim();
    [TASK_TOPIC_PREFIX, STORY_TOPIC_PREFIX].iter().any(|p| has_prefix(name, p))
}

/// A task's kind and the fields only that kind has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskKindView {
    /// An ordinary task.
    Work {
        /// Free text.
        details: String,
        /// When the task is done.
        acceptance: String,
        /// What is not part of it.
        out_of_scope: String,
        /// What must hold before work starts.
        preconditions: String,
        /// Needs a person.
        human: bool,
    },
    /// A time conditional: "not before" `at`.
    Time {
        /// UTC, `YYYY-MM-DDTHH:MM`.
        at: String,
    },
}

/// What a waiting task waits for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitsView {
    /// Its board is not in execution.
    pub planning: bool,
    /// Prerequisite tasks not done yet.
    pub tasks: Vec<Id>,
    /// Boards its board waits for that are not finished.
    pub boards: Vec<Id>,
}

/// One seat's mark on a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatMark {
    /// The seat.
    pub seat: String,
    /// `working | done | problem`.
    pub mark: Mark,
}

/// What `show` keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Show {
    /// Everything.
    #[default]
    Everything,
    /// Tasks tagged human.
    Human,
    /// Tasks the reading seat marked.
    Mine,
    /// Tasks with a problem mark.
    Problem,
}

impl Show {
    /// Parse the tool spelling.
    ///
    /// # Errors
    /// The accepted values.
    pub fn parse(s: &str) -> Result<Show, String> {
        match s {
            "everything" => Ok(Show::Everything),
            "human" => Ok(Show::Human),
            "mine" => Ok(Show::Mine),
            "problem" => Ok(Show::Problem),
            _ => Err("show: everything, mine, problem or human".to_string()),
        }
    }

    /// Whether the filter keeps task `t`.
    #[must_use]
    pub fn keeps(self, t: &TaskEntry) -> bool {
        match self {
            Show::Everything => true,
            Show::Human => t.human(),
            Show::Mine => t.mine,
            Show::Problem => t.marks.iter().any(|m| m.mark == Mark::Problem),
        }
    }
}

/// The `board_view` tool's narrowing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardFilter {
    /// One board only.
    pub board: Option<Id>,
    /// What to show.
    pub show: Show,
}

impl BoardView {
    /// The view narrowed by `f`; progress stays the whole board's.
    #[must_use]
    pub fn filtered(&self, f: &BoardFilter) -> BoardView {
        let on = |b: &str| f.board.as_deref().map_or(true, |want| want == b);
        BoardView {
            rev: self.rev,
            boards: self.boards.iter().filter(|b| on(&b.id)).cloned().collect(),
            tasks: self
                .tasks
                .iter()
                .filter(|t| on(&t.board) && f.show.keeps(t))
                .cloned()
                .collect(),
        }
    }
}

fn progress(st: &BoardsState, board: &str, marks: &BoardMarks) -> Progress {
    let mut p = Progress::default();
    for (tid, t) in st.tasks.iter().filter(|(_, t)| t.board == board) {
        if t.verdict == Some(Verdict::Discarded) {
            continue;
        }
        let marked = task_markable(st, tid) == Some(true) && finished_by_marks(marks, tid);
        p.tasks += 1;
        p.tasks_done += u32::from(t.verdict == Some(Verdict::Done) || marked);
    }
    p
}

fn task_entry(st: &BoardsState, d: &Derived, id: &str, t: &Task, marks: &BoardMarks, me: &str) -> TaskEntry {
    let kind = match &t.kind {
        TaskKind::Work {
            details,
            acceptance,
            out_of_scope,
            preconditions,
            human,
        } => TaskKindView::Work {
            details: details.clone(),
            acceptance: acceptance.clone(),
            out_of_scope: out_of_scope.clone(),
            preconditions: preconditions.clone(),
            human: *human,
        },
        TaskKind::Time { at } => TaskKindView::Time {
            at: fmt_datetime(*at),
        },
    };
    let (status, waits) = d.tasks.get(id).map_or((TaskStatus::Waiting, WaitsView::default()), |x| {
        (
            x.status,
            WaitsView {
                planning: x.waits.planning,
                tasks: x.waits.tasks.clone(),
                boards: x.waits.boards.clone(),
            },
        )
    });
    let markable = task_markable(st, id) == Some(true);
    let marks: Vec<SeatMark> = if markable {
        visible(marks, id).into_iter().map(|(seat, mark)| SeatMark { seat, mark }).collect()
    } else {
        Vec::new()
    };
    TaskEntry {
        id: id.to_string(),
        board: t.board.clone(),
        title: t.title.clone(),
        kind,
        verdict: t.verdict,
        status,
        waits,
        waits_for: t.waits_for.clone(),
        rank: st.rank(id).and_then(|r| u32::try_from(r).ok()).unwrap_or(u32::MAX),
        mine: marks.iter().any(|m| m.seat == me),
        markable,
        marks,
        chat: None,
    }
}

/// An open task on `board` carries a problem mark.
fn board_problem(st: &BoardsState, board: &str, marks: &BoardMarks) -> bool {
    marks.iter().any(|(task, by)| {
        task_markable(st, task) == Some(true)
            && st.tasks.get(task).is_some_and(|t| t.board == board)
            && by.values().any(|e| e.mark == Mark::Problem)
    })
}

fn build(st: &BoardsState, d: &Derived, marks: &BoardMarks, me: &str) -> BoardView {
    let mut boards: Vec<BoardEntry> = st
        .boards
        .iter()
        .map(|(id, b)| BoardEntry {
            id: id.clone(),
            title: b.title.clone(),
            details: b.details.clone(),
            state: b.state,
            waits_for: b.waits_for.clone(),
            waits_for_open: d.boards.get(id).cloned().unwrap_or_default(),
            order: b.order.clone(),
            progress: progress(st, id, marks),
            problem: board_problem(st, id, marks),
        })
        .collect();
    boards.sort_by(|a, b| (a.state, &a.title, &a.id).cmp(&(b.state, &b.title, &b.id)));
    let board_rank = |b: &str| boards.iter().position(|x| x.id == b).unwrap_or(usize::MAX);
    let mut tasks: Vec<TaskEntry> = st
        .tasks
        .iter()
        .map(|(id, t)| task_entry(st, d, id, t, marks, me))
        .collect();
    tasks.sort_by(|a, b| (board_rank(&a.board), a.rank, &a.id).cmp(&(board_rank(&b.board), b.rank, &b.id)));
    BoardView {
        rev: st.rev,
        boards,
        tasks,
    }
}

/// The boards as one read; `d` is `derive(st)`.
#[must_use]
pub fn board_view(st: &BoardsState, d: &Derived) -> BoardView {
    build(st, d, &BoardMarks::new(), "")
}

/// [`board_view`] with the task marks, read by seat `me`.
#[must_use]
pub fn board_view_marked(st: &BoardsState, d: &Derived, marks: &BoardMarks, me: &str) -> BoardView {
    build(st, d, marks, me)
}

/// [`board_view`] deriving on the spot.
#[must_use]
pub fn board_view_of(st: &BoardsState) -> BoardView {
    board_view(st, &derive(st))
}

#[cfg(test)]
mod tests;
