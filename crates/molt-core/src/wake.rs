//! The wake contract (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.4, §4.6): the
//! reasons a trigger may wake a seat, the environment its command runs
//! with, and the `read_actions` entries it finds.

use serde::{Deserialize, Serialize};

use crate::board_fold::{BoardsState, Derived, Id, Phase, StoryKind, StoryStatus};
use crate::datetime::fmt_datetime;
use crate::{MemberId, Surface};

/// Every reason a trigger may wake a seat, in `[node] wake_on` spelling.
pub const WAKE_REASONS: [&str; 4] = ["poked", "vote_pending", "board", "wait_due"];

/// The current name of a `wake_on` reason; a Kanban-era name maps on (D6).
#[must_use]
pub fn wake_reason_name(name: &str) -> &str {
    match name {
        "kanban" => "board",
        "task_start" => "wait_due",
        other => other,
    }
}

/// The reason a chain divergence that did not heal carries
/// (`chain_divergence_plan.md` S4); never switched off by `wake_on`.
pub const CHAIN_STUCK_REASON: &str = "chain_stuck";

/// The reason a test wake carries; never switched off by `wake_on`.
pub const TEST_REASON: &str = "test";

/// The environment a wake command runs with: why, who poked, the
/// workspace, pending votes and the `read_actions` length.
pub const WAKE_ENV: [&str; 5] = [
    "MOLT_WAKE_REASON",
    "MOLT_WAKE_BY",
    "MOLT_WAKE_WORKSPACE",
    "MOLT_WAKE_PENDING",
    "MOLT_WAKE_ACTIONS",
];

/// One entry of the `read_actions` list: only what the seat can act on now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeAction {
    /// A proposal waits for this seat's vote.
    Vote {
        /// The proposal.
        proposal: u64,
        /// Its surface.
        surface: Surface,
        /// When it was proposed (unix seconds; 0 = unknown).
        since: u64,
    },
    /// A wait story whose time has come: close it by a vote.
    WaitDue {
        /// The story.
        story: String,
        /// Its board.
        board: String,
        /// Its title.
        title: String,
        /// Its timestamp (`YYYY-MM-DDTHH:MM`, UTC).
        at: String,
    },
    /// A story in progress on a board in execution.
    Story {
        /// The story.
        story: String,
        /// Its board.
        board: String,
        /// Its title.
        title: String,
    },
    /// A member poked this seat and the chat was not read since.
    Poke {
        /// The poker.
        by: MemberId,
        /// When the first unread poke arrived (unix seconds).
        since: u64,
    },
}

/// One voted board event that wakes every seat (C§8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardWake {
    /// A board entered execution, added so or set so.
    Started {
        /// The board.
        board: Id,
    },
    /// A board went back from execution to planning.
    Stopped {
        /// The board.
        board: Id,
    },
    /// An open story was created on, or moved onto, a board in execution.
    Arrived {
        /// The story.
        story: Id,
        /// Its board.
        board: Id,
    },
}

/// The wake events of one folded package: `before` and `after` are the
/// board states around it. Boards first, then stories, each in id order.
#[must_use]
pub fn board_wakes(before: &BoardsState, after: &BoardsState) -> Vec<BoardWake> {
    let mut out = Vec::new();
    for (id, b) in &after.boards {
        let was = before.boards.get(id).map(|x| x.state);
        match (was, b.state) {
            (Some(Phase::Execution), Phase::Planning) => out.push(BoardWake::Stopped { board: id.clone() }),
            (w, Phase::Execution) if w != Some(Phase::Execution) => {
                out.push(BoardWake::Started { board: id.clone() });
            }
            _ => {}
        }
    }
    for (id, s) in &after.stories {
        let running = after.boards.get(&s.board).is_some_and(|b| b.state == Phase::Execution);
        let moved = before.stories.get(id).map_or(true, |x| x.board != s.board);
        if running && moved && !s.is_terminal() {
            out.push(BoardWake::Arrived { story: id.clone(), board: s.board.clone() });
        }
    }
    out
}

/// One wait story whose time has come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitDue {
    /// The story.
    pub story: Id,
    /// Its board.
    pub board: Id,
    /// Its title.
    pub title: String,
    /// Its timestamp, canonical.
    pub at: String,
}

impl WaitDue {
    /// The fired-set key: a moved `at` is a new key.
    #[must_use]
    pub fn key(&self) -> String {
        wait_key(&self.story, &self.at)
    }
}

/// The fired-set key of a wait story at a timestamp.
#[must_use]
pub fn wait_key(story: &str, at: &str) -> String {
    format!("wait:{story}@{at}")
}

/// The wait stories in progress (C§4: board in execution, its boards
/// finished) whose `at` is reached at `now` (unix seconds), in id order.
#[must_use]
pub fn waits_due(st: &BoardsState, derived: &Derived, now: u64) -> Vec<WaitDue> {
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    st.stories
        .iter()
        .filter(|(id, _)| derived.stories.get(*id).is_some_and(|d| d.status == StoryStatus::InProgress))
        .filter_map(|(id, s)| match &s.kind {
            StoryKind::Wait { at } if at.and_utc().timestamp() <= now => Some(WaitDue {
                story: id.clone(),
                board: s.board.clone(),
                title: s.title.clone(),
                at: fmt_datetime(*at),
            }),
            _ => None,
        })
        .collect()
}

/// The keys every open wait story holds now; a fired key outside it can
/// never fire again (story gone or closed, `at` moved, a Kanban-era key).
#[must_use]
pub fn live_wait_keys(st: &BoardsState) -> std::collections::BTreeSet<String> {
    st.stories
        .iter()
        .filter(|(_, s)| !s.is_terminal())
        .filter_map(|(id, s)| match &s.kind {
            StoryKind::Wait { at } => Some(wait_key(id, &fmt_datetime(*at))),
            StoryKind::Work { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board_fold::{board_fold_one, derive, FoldStep, GENERAL_BOARD_ID};
    use serde_json::{json, Value};

    fn id(n: u32) -> String {
        format!("{n:032x}")
    }

    #[test]
    fn the_list_entries_serialize_by_kind() {
        let v = serde_json::to_value(vec![
            WakeAction::Story { story: id(7), board: id(1), title: "a".into() },
            WakeAction::Vote { proposal: 3, surface: Surface::Quests, since: 5 },
            WakeAction::WaitDue { story: id(8), board: id(1), title: "w".into(), at: "2026-10-12T14:00".into() },
            WakeAction::Poke { by: "b".into(), since: 6 },
        ])
        .expect("json");
        assert_eq!(
            v,
            json!([
                {"kind": "story", "story": id(7), "board": id(1), "title": "a"},
                {"kind": "vote", "proposal": 3, "surface": "quests", "since": 5},
                {"kind": "wait_due", "story": id(8), "board": id(1), "title": "w", "at": "2026-10-12T14:00"},
                {"kind": "poke", "by": "b", "since": 6}
            ])
        );
    }

    fn g() -> String {
        GENERAL_BOARD_ID.to_string()
    }

    /// Fold one package onto a clone: the states before and after.
    fn fold(st: &BoardsState, acts: Vec<Value>) -> (BoardsState, BoardsState) {
        let mut after = st.clone();
        let pkg = json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts});
        assert_eq!(board_fold_one(&mut after, &pkg, &Default::default()), FoldStep::Applied);
        (st.clone(), after)
    }

    fn wakes(st: &BoardsState, acts: Vec<Value>) -> (Vec<BoardWake>, BoardsState) {
        let (before, after) = fold(st, acts);
        (board_wakes(&before, &after), after)
    }

    fn state(board: &str, state: &str) -> Value {
        json!({"act": "board_set", "id": board, "fields": {"state": state}})
    }

    fn story(n: u32, board: &str) -> Value {
        json!({"act": "story_add", "id": id(n), "board": board, "title": "a"})
    }

    fn wait(n: u32, board: &str, at: &str) -> Value {
        json!({"act": "wait_add", "id": id(n), "board": board, "title": "w", "at": at})
    }

    #[test]
    fn a_board_entering_execution_wakes_once_however_it_gets_there() {
        let (w, st) = wakes(&BoardsState::default(), vec![state(&g(), "execution")]);
        assert_eq!(w, [BoardWake::Started { board: g() }]);
        let add = json!({"act": "board_add", "id": id(1), "title": "b", "state": "execution"});
        let (w, _) = wakes(&st, vec![add]);
        assert_eq!(w, [BoardWake::Started { board: id(1) }], "added in execution");
        let add = json!({"act": "board_add", "id": id(1), "title": "b", "state": "planning"});
        assert!(wakes(&st, vec![add]).0.is_empty(), "added in planning");
    }

    #[test]
    fn a_board_back_to_planning_wakes_and_finishing_does_not() {
        let (_, st) = wakes(&BoardsState::default(), vec![story(1, &g()), state(&g(), "execution")]);
        assert_eq!(wakes(&st, vec![state(&g(), "planning")]).0, [BoardWake::Stopped { board: g() }]);
        let add = json!({"act": "board_add", "id": id(9), "title": "b", "state": "planning"});
        let close = json!({"act": "story_close", "id": id(1), "verdict": "done"});
        let (w, st) = wakes(&st, vec![add, close]);
        assert!(w.is_empty(), "a closed story wakes nobody: {w:?}");
        assert!(wakes(&st, vec![state(&g(), "finished")]).0.is_empty());
    }

    #[test]
    fn a_story_arriving_on_a_running_board_wakes() {
        let add = json!({"act": "board_add", "id": id(5), "title": "b", "state": "planning"});
        let (_, st) = wakes(&BoardsState::default(), vec![add, state(&g(), "execution"), story(1, &id(5))]);
        assert_eq!(wakes(&st, vec![story(2, &g())]).0, [BoardWake::Arrived { story: id(2), board: g() }]);
        assert_eq!(
            wakes(&st, vec![wait(3, &g(), "2026-10-12T14:00")]).0,
            [BoardWake::Arrived { story: id(3), board: g() }],
            "a wait story too"
        );
        let mv = json!({"act": "story_move", "id": id(1), "board": g()});
        assert_eq!(wakes(&st, vec![mv]).0, [BoardWake::Arrived { story: id(1), board: g() }]);
        assert!(wakes(&st, vec![story(4, &id(5))]).0.is_empty(), "onto a planning board");
    }

    #[test]
    fn nothing_else_on_a_board_wakes() {
        let (_, st) = wakes(&BoardsState::default(), vec![story(1, &g()), state(&g(), "execution")]);
        let edits = vec![
            json!({"act": "story_set", "id": id(1), "fields": {"title": "b"}}),
            json!({"act": "task_add", "id": id(7), "story": id(1), "title": "t"}),
            json!({"act": "board_set", "id": g(), "fields": {"title": "x"}}),
        ];
        assert!(wakes(&st, edits).0.is_empty());
    }

    #[test]
    fn several_events_in_one_package_are_all_named() {
        let (w, _) = wakes(&BoardsState::default(), vec![state(&g(), "execution"), story(1, &g())]);
        assert_eq!(
            w,
            [BoardWake::Started { board: g() }, BoardWake::Arrived { story: id(1), board: g() }]
        );
    }

    const AT: &str = "2026-10-12T14:00";
    /// 2026-10-12T14:00 UTC.
    const AT_SECS: u64 = 1_791_813_600;

    #[test]
    fn a_wait_story_is_due_at_its_time_on_a_running_board_only() {
        let (_, plan) = wakes(&BoardsState::default(), vec![wait(1, &g(), AT), story(2, &g())]);
        assert!(waits_due(&plan, &derive(&plan), AT_SECS + 3600).is_empty(), "planning");
        let (_, run) = wakes(&plan, vec![state(&g(), "execution")]);
        assert!(waits_due(&run, &derive(&run), AT_SECS - 1).is_empty(), "not before");
        let due = waits_due(&run, &derive(&run), AT_SECS);
        let want = WaitDue { story: id(1), board: g(), title: "w".into(), at: AT.into() };
        assert_eq!(due, [want]);
        assert_eq!(due[0].key(), format!("wait:{}@{AT}", id(1)));
        let close = json!({"act": "story_close", "id": id(1), "verdict": "done"});
        let (_, closed) = wakes(&run, vec![close]);
        assert!(waits_due(&closed, &derive(&closed), AT_SECS).is_empty(), "closed");
    }

    #[test]
    fn the_live_keys_follow_the_open_wait_stories() {
        let (_, st) = wakes(&BoardsState::default(), vec![wait(1, &g(), AT), wait(2, &g(), AT), story(3, &g())]);
        let close = json!({"act": "story_close", "id": id(2), "verdict": "done"});
        let moved = json!({"act": "story_set", "id": id(1), "fields": {"at": "2026-10-13T09:00"}});
        let (_, st) = wakes(&st, vec![close, moved]);
        assert_eq!(
            live_wait_keys(&st).into_iter().collect::<Vec<_>>(),
            [wait_key(&id(1), "2026-10-13T09:00")]
        );
    }

    #[test]
    fn the_kanban_names_map_onto_the_new_reasons() {
        assert_eq!(wake_reason_name("kanban"), "board");
        assert_eq!(wake_reason_name("task_start"), "wait_due");
        for r in WAKE_REASONS {
            assert_eq!(wake_reason_name(r), r);
        }
        assert_eq!(wake_reason_name("bogus"), "bogus");
    }
}
