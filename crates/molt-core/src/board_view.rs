//! The boards as one read (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.6, C§7): the typed
//! contract the GUI and the `board_view` tool read. Built from the fold
//! state and its derivation only; field names are wire names.

use serde::{Deserialize, Serialize};

use crate::board_fold::{
    derive, is_hex32, BoardsState, Derived, Id, Phase, Story, StoryKind, StoryStatus, Verdict,
};
use crate::board_marks::{finished_by_marks, task_open, visible, BoardMarks, Mark};
use crate::datetime::fmt_datetime;

/// Everything on every board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardView {
    /// The fold revision; a package's `base_rev`.
    pub rev: u64,
    /// Planning, then execution, then finished; by title, then id.
    pub boards: Vec<BoardEntry>,
    /// In board order, then in progress, waiting, done, discarded; by title, then id.
    pub stories: Vec<StoryEntry>,
}

/// One board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardEntry {
    /// 32 hex; the general board is `GENERAL_BOARD_ID`.
    pub id: Id,
    /// Empty only on the untouched general board (the reader localizes it).
    pub title: String,
    /// Free text.
    pub details: String,
    /// `planning | execution | finished`.
    pub state: Phase,
    /// Every board it waits for.
    pub waits_for: Vec<Id>,
    /// The boards of `waits_for` not finished yet.
    pub waits_for_open: Vec<Id>,
    /// C§7.
    pub progress: Progress,
    /// A task of an open story on it carries a problem mark (the red dot).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub problem: bool,
}

/// A board's progress (C§7): discarded stories and their tasks leave the totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Done stories.
    pub stories_done: u32,
    /// Stories not discarded.
    pub stories: u32,
    /// Finished tasks: those of a done story, and those of an open story
    /// with a done mark and no problem mark.
    pub tasks_done: u32,
    /// Tasks of stories not discarded.
    pub tasks: u32,
}

/// One story.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoryEntry {
    /// 32 hex.
    pub id: Id,
    /// The board it belongs to.
    pub board: Id,
    /// One line.
    pub title: String,
    /// `kind: work | wait` and the kind's fields.
    #[serde(flatten)]
    pub kind: StoryKindView,
    /// `done | discarded`, `null` while open.
    pub verdict: Option<Verdict>,
    /// `waiting | in_progress | done | discarded`.
    pub status: StoryStatus,
    /// What it waits for; all empty unless waiting.
    pub waits: WaitsView,
    /// Its tasks, by title, then id; none on a wait story.
    pub tasks: Vec<TaskEntry>,
    /// The channel key of its story chat while a thread of it is visible (D2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// In progress, and every task finished by marks: a hint, it decides nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ready_to_close: bool,
}

/// The reserved topic prefix of a story chat (`docs_archive/robo_scrum/robo_scrum_plan.md` D2).
pub const STORY_TOPIC_PREFIX: &str = "story:";

/// The topic name of story `id`'s chat.
#[must_use]
pub fn story_topic(id: &str) -> String {
    format!("{STORY_TOPIC_PREFIX}{id}")
}

/// The story a topic name reserves: the exact prefix and 32 lowercase hex.
#[must_use]
pub fn story_of_topic(name: &str) -> Option<Id> {
    name.strip_prefix(STORY_TOPIC_PREFIX)
        .filter(|id| is_hex32(id))
        .map(str::to_string)
}

/// Whether a free topic name falls under the reserved prefix (any case).
#[must_use]
pub fn is_reserved_topic(name: &str) -> bool {
    name.trim()
        .get(..STORY_TOPIC_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(STORY_TOPIC_PREFIX))
}

/// A story's kind and the fields only that kind has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StoryKindView {
    /// An ordinary story.
    Work {
        /// When the story is done.
        acceptance: String,
        /// What is not part of it.
        out_of_scope: String,
        /// What must hold before work starts.
        preconditions: String,
        /// Stories of the same board that must be done first.
        waits_for: Vec<Id>,
    },
    /// "Not before" `at`.
    Wait {
        /// UTC, `YYYY-MM-DDTHH:MM`.
        at: String,
    },
}

/// What a waiting story waits for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitsView {
    /// Its board is not in execution.
    pub planning: bool,
    /// Prerequisite stories not done yet.
    pub stories: Vec<Id>,
    /// Boards its board waits for that are not finished.
    pub boards: Vec<Id>,
}

/// One task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEntry {
    /// 32 hex.
    pub id: Id,
    /// One line.
    pub title: String,
    /// Free text.
    pub details: String,
    /// Needs a person.
    pub human: bool,
    /// The seats' marks, by seat; only while its story is open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<SeatMark>,
    /// The reading seat marks it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
    /// It takes a mark now (`board_marks::task_open`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub markable: bool,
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
    /// Tasks tagged human, and the stories holding one.
    Human,
    /// Tasks the reading seat marked, and their stories.
    Mine,
    /// Tasks with a problem mark, and their stories.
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

    fn keeps(self, t: &TaskEntry) -> bool {
        match self {
            Show::Everything => true,
            Show::Human => t.human,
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
        let stories = self
            .stories
            .iter()
            .filter(|s| on(&s.board))
            .filter_map(|s| match f.show {
                Show::Everything => Some(s.clone()),
                show => {
                    let tasks: Vec<TaskEntry> = s.tasks.iter().filter(|t| show.keeps(t)).cloned().collect();
                    (!tasks.is_empty()).then(|| StoryEntry {
                        tasks,
                        ..s.clone()
                    })
                }
            })
            .collect();
        BoardView {
            rev: self.rev,
            boards: self.boards.iter().filter(|b| on(&b.id)).cloned().collect(),
            stories,
        }
    }
}

fn status_rank(s: StoryStatus) -> u8 {
    match s {
        StoryStatus::InProgress => 0,
        StoryStatus::Waiting => 1,
        StoryStatus::Done => 2,
        StoryStatus::Discarded => 3,
    }
}

fn progress(st: &BoardsState, board: &str, task_marked_done: &dyn Fn(&str) -> bool) -> Progress {
    let mut p = Progress::default();
    for (sid, s) in st.stories.iter().filter(|(_, s)| s.board == board) {
        if s.verdict == Some(Verdict::Discarded) {
            continue;
        }
        let done = s.verdict == Some(Verdict::Done);
        p.stories += 1;
        p.stories_done += u32::from(done);
        for (tid, _) in st.tasks.iter().filter(|(_, t)| t.story == *sid) {
            p.tasks += 1;
            p.tasks_done += u32::from(done || task_marked_done(tid));
        }
    }
    p
}

fn story_entry(st: &BoardsState, d: &Derived, id: &str, s: &Story, marks: &BoardMarks, me: &str) -> StoryEntry {
    let kind = match &s.kind {
        StoryKind::Work {
            acceptance,
            out_of_scope,
            preconditions,
            waits_for,
        } => StoryKindView::Work {
            acceptance: acceptance.clone(),
            out_of_scope: out_of_scope.clone(),
            preconditions: preconditions.clone(),
            waits_for: waits_for.clone(),
        },
        StoryKind::Wait { at } => StoryKindView::Wait {
            at: fmt_datetime(*at),
        },
    };
    let (status, waits) = d.stories.get(id).map_or((StoryStatus::Waiting, WaitsView::default()), |x| {
        (
            x.status,
            WaitsView {
                planning: x.waits.planning,
                stories: x.waits.stories.clone(),
                boards: x.waits.boards.clone(),
            },
        )
    });
    let mut tasks: Vec<TaskEntry> = st
        .tasks
        .iter()
        .filter(|(_, t)| t.story == id)
        .map(|(tid, t)| {
            let marks: Vec<SeatMark> = if s.is_terminal() {
                Vec::new()
            } else {
                visible(marks, tid).into_iter().map(|(seat, mark)| SeatMark { seat, mark }).collect()
            };
            TaskEntry {
                id: tid.clone(),
                title: t.title.clone(),
                details: t.details.clone(),
                human: t.human,
                mine: marks.iter().any(|m| m.seat == me),
                markable: task_open(st, tid) == Some(true),
                marks,
            }
        })
        .collect();
    tasks.sort_by(|a, b| (&a.title, &a.id).cmp(&(&b.title, &b.id)));
    let ready_to_close =
        status == StoryStatus::InProgress && !tasks.is_empty() && tasks.iter().all(|t| finished_by_marks(marks, &t.id));
    StoryEntry {
        id: id.to_string(),
        board: s.board.clone(),
        title: s.title.clone(),
        kind,
        verdict: s.verdict,
        status,
        waits,
        tasks,
        chat: None,
        ready_to_close,
    }
}

/// A task of an open story on `board` carries a problem mark.
fn board_problem(st: &BoardsState, board: &str, marks: &BoardMarks) -> bool {
    marks.iter().any(|(task, by)| {
        task_open(st, task) == Some(true)
            && st.tasks.get(task).and_then(|t| st.stories.get(&t.story)).is_some_and(|s| s.board == board)
            && by.values().any(|e| e.mark == Mark::Problem)
    })
}

fn build(st: &BoardsState, d: &Derived, marks: &BoardMarks, me: &str) -> BoardView {
    let task_marked_done = |t: &str| finished_by_marks(marks, t);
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
            progress: progress(st, id, &task_marked_done),
            problem: board_problem(st, id, marks),
        })
        .collect();
    boards.sort_by(|a, b| (a.state, &a.title, &a.id).cmp(&(b.state, &b.title, &b.id)));
    let board_rank = |b: &str| boards.iter().position(|x| x.id == b).unwrap_or(usize::MAX);
    let mut stories: Vec<StoryEntry> = st
        .stories
        .iter()
        .map(|(id, s)| story_entry(st, d, id, s, marks, me))
        .collect();
    stories.sort_by(|a, b| {
        (board_rank(&a.board), status_rank(a.status), &a.title, &a.id)
            .cmp(&(board_rank(&b.board), status_rank(b.status), &b.title, &b.id))
    });
    BoardView {
        rev: st.rev,
        boards,
        stories,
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
