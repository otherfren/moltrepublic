//! The wake contract (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.4, §4.6): the
//! reasons a trigger may wake a seat, the environment its command runs
//! with, and the `read_actions` entries it finds.

use serde::{Deserialize, Serialize};

use crate::board_fold::{BoardsState, Derived, Id, Phase, TaskKind, TaskStatus};
use crate::datetime::fmt_datetime;
use crate::{MemberId, Surface};

/// Every reason a trigger may wake a seat, in `[node] wake_on` spelling.
pub const WAKE_REASONS: [&str; 11] = [
    "poked",
    "vote_pending",
    "board",
    "wait_due",
    EXTERNAL_REASON,
    "workflow_active",
    "workflow_task",
    "workflow_help",
    "workflow_problem",
    "workflow_expired",
    "workflow_complete",
];

/// Something from outside the republic waits: a request, its withdrawal, or
/// a vote on one. Off unless named in `wake_on`.
pub const EXTERNAL_REASON: &str = "external";

/// Whether a card is a vote on a request from outside, or on what this DAO
/// says to a partner. A key, the settings, the switch and a client message of
/// the republic's own are ordinary votes.
#[must_use]
pub fn is_external_vote(surface: Surface, payload: &serde_json::Value) -> bool {
    let op = payload.get("op").and_then(serde_json::Value::as_str);
    match surface {
        Surface::Consulate => matches!(op, Some("approach" | "answer" | "discard" | "reply")),
        Surface::Diplomacy => matches!(op, Some("message" | "contact")),
        _ => false,
    }
}

/// What a partner DAO did that waits for this seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartnerNews {
    /// A message this seat has not read.
    Message,
    /// It came by one of our links and nobody proposed it.
    Hello,
    /// It has a new key to compare and vote on.
    Key,
    /// It ended the connection.
    Ended,
}

/// Why this very seat names no report of a reply, so that the reply waits for
/// other seats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhyHere {
    /// Its list has no room.
    Full,
    /// It may have forgotten what it named.
    MemoryLost,
}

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
        /// It is about a request from outside.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        external: bool,
    },
    /// A request from outside that no open vote covers, or one its sender
    /// wants withdrawn.
    Request {
        /// The request, or the event id of a customer's message.
        request: String,
        /// The customer whose message it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        customer: Option<String>,
        /// When it came here (unix seconds).
        since: u64,
    },
    /// A reply to a customer whose next part waits until more seats have what
    /// came before it: seats that are away are missing, not a vote.
    WaitingForSeats {
        /// The reply's version.
        reply: String,
        /// The seats that have it.
        have: usize,
        /// More than half of all seats.
        need: usize,
        /// When its delivery began (unix seconds).
        since: u64,
        /// Why this very seat is not among them, where that is not a matter of
        /// waiting.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why_here: Option<WhyHere>,
    },
    /// Something of a partner DAO.
    Partner {
        /// What it is.
        news: PartnerNews,
        /// A message for `diplomacy_read`, a draft, or a contact's `peer`.
        id: String,
        /// When it came here (unix seconds).
        since: u64,
    },
    /// A time conditional whose time has come: close it by a vote.
    WaitDue {
        /// The task.
        task: String,
        /// Its board.
        board: String,
        /// Its title.
        title: String,
        /// Its timestamp (`YYYY-MM-DDTHH:MM`, UTC).
        at: String,
    },
    /// A task in progress on a board in execution.
    Task {
        /// The task.
        task: String,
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
    /// An open task was created on, or moved onto, a board in execution.
    Arrived {
        /// The task.
        task: Id,
        /// Its board.
        board: Id,
    },
}

/// The wake events of one folded package: `before` and `after` are the
/// board states around it. Boards first, then tasks, each in id order.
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
    for (id, t) in &after.tasks {
        let running = after.boards.get(&t.board).is_some_and(|b| b.state == Phase::Execution);
        let moved = before.tasks.get(id).map_or(true, |x| x.board != t.board);
        if running && moved && !t.is_terminal() {
            out.push(BoardWake::Arrived { task: id.clone(), board: t.board.clone() });
        }
    }
    out
}

/// One time conditional whose time has come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitDue {
    /// The task.
    pub task: Id,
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
        wait_key(&self.task, &self.at)
    }
}

/// The fired-set key of a time conditional at a timestamp.
#[must_use]
pub fn wait_key(task: &str, at: &str) -> String {
    format!("wait:{task}@{at}")
}

/// The time conditionals in progress (board in execution, its boards
/// finished, its prerequisites done) whose `at` is reached at `now` (unix
/// seconds), in id order.
#[must_use]
pub fn waits_due(st: &BoardsState, derived: &Derived, now: u64) -> Vec<WaitDue> {
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    st.tasks
        .iter()
        .filter(|(id, _)| derived.tasks.get(*id).is_some_and(|d| d.status == TaskStatus::InProgress))
        .filter_map(|(id, t)| match &t.kind {
            TaskKind::Time { at } if at.and_utc().timestamp() <= now => Some(WaitDue {
                task: id.clone(),
                board: t.board.clone(),
                title: t.title.clone(),
                at: fmt_datetime(*at),
            }),
            _ => None,
        })
        .collect()
}

/// The keys every open time conditional holds now; a fired key outside it
/// can never fire again (task gone or closed, `at` moved, an older key).
#[must_use]
pub fn live_wait_keys(st: &BoardsState) -> std::collections::BTreeSet<String> {
    st.tasks
        .iter()
        .filter(|(_, t)| !t.is_terminal())
        .filter_map(|(id, t)| t.at().map(|at| wait_key(id, &fmt_datetime(at))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board_fold::{board_fold_one, derive, FoldStep};
    use serde_json::{json, Value};

    fn id(n: u32) -> String {
        format!("{n:032x}")
    }

    #[test]
    fn the_list_entries_serialize_by_kind() {
        let v = serde_json::to_value(vec![
            WakeAction::Task { task: id(7), board: id(1), title: "a".into() },
            WakeAction::Vote { proposal: 3, surface: Surface::Quests, since: 5, external: false },
            WakeAction::Vote { proposal: 4, surface: Surface::Consulate, since: 5, external: true },
            WakeAction::Request { request: id(9), customer: None, since: 7 },
            WakeAction::Partner { news: PartnerNews::Hello, id: id(3), since: 8 },
            WakeAction::WaitDue { task: id(8), board: id(1), title: "w".into(), at: "2026-10-12T14:00".into() },
            WakeAction::Poke { by: "b".into(), since: 6 },
        ])
        .expect("json");
        assert_eq!(
            v,
            json!([
                {"kind": "task", "task": id(7), "board": id(1), "title": "a"},
                {"kind": "vote", "proposal": 3, "surface": "quests", "since": 5},
                {"kind": "vote", "proposal": 4, "surface": "consulate", "since": 5, "external": true},
                {"kind": "request", "request": id(9), "since": 7},
                {"kind": "partner", "news": "hello", "id": id(3), "since": 8},
                {"kind": "wait_due", "task": id(8), "board": id(1), "title": "w", "at": "2026-10-12T14:00"},
                {"kind": "poke", "by": "b", "since": 6}
            ])
        );
    }

    /// The board every test starts from, in planning.
    fn g() -> String {
        id(1)
    }

    fn base() -> BoardsState {
        let add = json!({"act": "board_add", "id": g(), "title": "g", "state": "planning"});
        fold(&BoardsState::default(), vec![add]).1
    }

    /// Fold one package onto a clone: the states before and after.
    fn fold(st: &BoardsState, acts: Vec<Value>) -> (BoardsState, BoardsState) {
        let mut after = st.clone();
        let pkg = json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": acts});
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

    fn task(n: u32, board: &str) -> Value {
        json!({"act": "task_add", "id": id(n), "board": board, "title": "a"})
    }

    fn wait(n: u32, board: &str, at: &str) -> Value {
        json!({"act": "task_add", "id": id(n), "board": board, "title": "w", "at": at})
    }

    #[test]
    fn a_board_entering_execution_wakes_once_however_it_gets_there() {
        let (w, st) = wakes(&base(), vec![state(&g(), "execution")]);
        assert_eq!(w, [BoardWake::Started { board: g() }]);
        let add = json!({"act": "board_add", "id": id(2), "title": "b", "state": "execution"});
        let (w, _) = wakes(&st, vec![add]);
        assert_eq!(w, [BoardWake::Started { board: id(2) }], "added in execution");
        let add = json!({"act": "board_add", "id": id(2), "title": "b", "state": "planning"});
        assert!(wakes(&st, vec![add]).0.is_empty(), "added in planning");
    }

    #[test]
    fn a_board_back_to_planning_wakes_and_finishing_does_not() {
        let (_, st) = wakes(&base(), vec![task(11, &g()), state(&g(), "execution")]);
        assert_eq!(wakes(&st, vec![state(&g(), "planning")]).0, [BoardWake::Stopped { board: g() }]);
        let add = json!({"act": "board_add", "id": id(9), "title": "b", "state": "planning"});
        let close = json!({"act": "task_close", "id": id(11), "verdict": "done"});
        let (w, st) = wakes(&st, vec![add, close]);
        assert!(w.is_empty(), "a closed task wakes nobody: {w:?}");
        assert!(wakes(&st, vec![state(&g(), "finished")]).0.is_empty());
    }

    #[test]
    fn a_task_arriving_on_a_running_board_wakes() {
        let add = json!({"act": "board_add", "id": id(5), "title": "b", "state": "planning"});
        let (_, st) = wakes(&base(), vec![add, state(&g(), "execution"), task(11, &id(5))]);
        assert_eq!(wakes(&st, vec![task(12, &g())]).0, [BoardWake::Arrived { task: id(12), board: g() }]);
        assert_eq!(
            wakes(&st, vec![wait(13, &g(), "2026-10-12T14:00")]).0,
            [BoardWake::Arrived { task: id(13), board: g() }],
            "a time conditional too"
        );
        let mv = json!({"act": "task_move", "id": id(11), "board": g()});
        assert_eq!(wakes(&st, vec![mv]).0, [BoardWake::Arrived { task: id(11), board: g() }]);
        assert!(wakes(&st, vec![task(14, &id(5))]).0.is_empty(), "onto a planning board");
    }

    #[test]
    fn nothing_else_on_a_board_wakes() {
        let (_, st) = wakes(&base(), vec![task(11, &g()), task(12, &g()), state(&g(), "execution")]);
        let edits = vec![
            json!({"act": "task_set", "id": id(11), "fields": {"title": "b"}}),
            json!({"act": "task_place", "id": id(11)}),
            json!({"act": "board_set", "id": g(), "fields": {"title": "x"}}),
        ];
        assert!(wakes(&st, edits).0.is_empty());
    }

    #[test]
    fn several_events_in_one_package_are_all_named() {
        let (w, _) = wakes(&base(), vec![state(&g(), "execution"), task(11, &g())]);
        assert_eq!(w, [BoardWake::Started { board: g() }, BoardWake::Arrived { task: id(11), board: g() }]);
    }

    const AT: &str = "2026-10-12T14:00";
    /// 2026-10-12T14:00 UTC.
    const AT_SECS: u64 = 1_791_813_600;

    #[test]
    fn a_time_conditional_is_due_at_its_time_once_in_progress() {
        let (_, plan) = wakes(&base(), vec![wait(11, &g(), AT), task(12, &g())]);
        assert!(waits_due(&plan, &derive(&plan), AT_SECS + 3600).is_empty(), "planning");
        let (_, run) = wakes(&plan, vec![state(&g(), "execution")]);
        assert!(waits_due(&run, &derive(&run), AT_SECS - 1).is_empty(), "not before");
        let due = waits_due(&run, &derive(&run), AT_SECS);
        let want = WaitDue { task: id(11), board: g(), title: "w".into(), at: AT.into() };
        assert_eq!(due, [want]);
        assert_eq!(due[0].key(), format!("wait:{}@{AT}", id(11)));
        let close = json!({"act": "task_close", "id": id(11), "verdict": "done"});
        let (_, closed) = wakes(&run, vec![close]);
        assert!(waits_due(&closed, &derive(&closed), AT_SECS).is_empty(), "closed");
        // one that waits for an open task is not due yet
        let gated = json!({"act": "task_add", "id": id(13), "board": g(), "title": "w", "at": AT, "waits_for": [id(12)]});
        let (_, gated) = wakes(&closed, vec![gated]);
        assert!(waits_due(&gated, &derive(&gated), AT_SECS).is_empty(), "a prerequisite is open");
    }

    #[test]
    fn the_live_keys_follow_the_open_time_conditionals() {
        let (_, st) = wakes(&base(), vec![wait(11, &g(), AT), wait(12, &g(), AT), task(13, &g())]);
        let close = json!({"act": "task_close", "id": id(12), "verdict": "done"});
        let moved = json!({"act": "task_set", "id": id(11), "fields": {"at": "2026-10-13T09:00"}});
        let (_, st) = wakes(&st, vec![close, moved]);
        assert_eq!(live_wait_keys(&st).into_iter().collect::<Vec<_>>(), [wait_key(&id(11), "2026-10-13T09:00")]);
    }

    #[test]
    fn only_votes_on_a_request_are_external() {
        let is = |surface, op: &str| is_external_vote(surface, &json!({ "op": op }));
        for op in ["approach", "answer", "discard", "reply"] {
            assert!(is(Surface::Consulate, op), "{op}");
            assert!(!is(Surface::Memory, op), "{op} elsewhere");
        }
        for op in ["key_set", "key_revoke", "settings", "mode", "message", "bot_set", "customer_set", ""] {
            assert!(!is(Surface::Consulate, op), "{op}");
        }
        for (op, external) in [("message", true), ("contact", true), ("limit", false), ("separate", false), ("key_set", false)] {
            assert_eq!(is(Surface::Diplomacy, op), external, "{op}");
        }
    }

    #[test]
    fn external_is_off_by_default() {
        assert_eq!(crate::default_wake_on(), ["poked", "vote_pending", "board", "wait_due"]);
        assert!(WAKE_REASONS.contains(&EXTERNAL_REASON));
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
