use super::*;
use crate::board_fold::board_fold;
use crate::board_fold::tests::{id, pkg, seats};
use crate::board_marks::{set_mark, BoardMarks, Mark, MarkEntry};
use serde_json::{json, Value};

fn fold(packages: Vec<Vec<Value>>) -> BoardsState {
    let applied: Vec<Value> = packages.into_iter().map(pkg).collect();
    board_fold(&applied, &seats())
}

fn view(st: &BoardsState) -> BoardView {
    board_view(st, &derive(st))
}

fn board_add(n: u32, state: &str) -> Value {
    json!({"act": "board_add", "id": id(n), "title": "b", "state": state})
}

fn task(n: u32, board: u32, human: bool) -> Value {
    json!({"act": "task_add", "id": id(n), "board": id(board), "title": "t", "human": human})
}

fn time(n: u32, board: u32) -> Value {
    json!({"act": "task_add", "id": id(n), "board": id(board), "title": "w", "at": "2026-12-01T00:00"})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "task_close", "id": id(n), "verdict": verdict})
}

fn task_of(v: &BoardView, n: u32) -> &TaskEntry {
    v.tasks.iter().find(|t| t.id == id(n)).expect("task")
}

fn board_of(v: &BoardView, n: u32) -> &BoardEntry {
    v.boards.iter().find(|b| b.id == id(n)).expect("board")
}

#[test]
fn the_empty_state_pins_the_json_shape() {
    let v = serde_json::to_value(view(&BoardsState::default())).expect("serialize");
    assert_eq!(v, json!({"rev": 0, "boards": [], "tasks": []}));
}

#[test]
fn a_board_and_both_task_kinds_pin_the_json_shape() {
    let st = fold(vec![vec![
        board_add(1, "planning"),
        json!({"act": "task_add", "id": id(2), "board": id(1), "title": "t", "human": true,
               "details": "d", "acceptance": "a", "out_of_scope": "o", "preconditions": "p"}),
        json!({"act": "task_add", "id": id(3), "board": id(1), "title": "w", "at": "2026-12-01T00:00",
               "waits_for": [id(2)], "before": id(2)}),
    ]]);
    let v = serde_json::to_value(view(&st)).expect("serialize");
    assert_eq!(
        v["boards"],
        json!([{
            "id": id(1), "title": "b", "details": "", "state": "planning",
            "waits_for": [], "waits_for_open": [], "order": [id(3), id(2)],
            "progress": {"tasks_done": 0, "tasks": 2}
        }])
    );
    assert_eq!(
        v["tasks"],
        json!([
            {
                "id": id(3), "board": id(1), "title": "w", "kind": "time", "at": "2026-12-01T00:00",
                "verdict": null, "status": "waiting",
                "waits": {"planning": true, "tasks": [id(2)], "boards": []},
                "waits_for": [id(2)], "rank": 1
            },
            {
                "id": id(2), "board": id(1), "title": "t", "kind": "work",
                "details": "d", "acceptance": "a", "out_of_scope": "o", "preconditions": "p", "human": true,
                "verdict": null, "status": "waiting",
                "waits": {"planning": true, "tasks": [], "boards": []},
                "waits_for": [], "rank": 2, "markable": true
            }
        ])
    );
}

#[test]
fn the_view_survives_a_serde_round_trip() {
    let st = fold(vec![vec![board_add(1, "execution"), task(2, 1, false), time(3, 1)]]);
    let m = marks(&[(2, "a", Mark::Problem)]);
    let v = marked(&st, &m, "a");
    let back: BoardView =
        serde_json::from_value(serde_json::to_value(&v).expect("serialize")).expect("deserialize");
    assert_eq!(back, v);
}

#[test]
fn tasks_sort_by_board_then_rank_and_closed_tasks_keep_their_rank() {
    let st = fold(vec![
        vec![
            board_add(1, "execution"),
            json!({"act": "board_add", "id": id(5), "title": "a", "state": "planning"}),
            task(10, 1, false),
            task(11, 1, false),
            json!({"act": "task_add", "id": id(12), "board": id(1), "title": "t", "before": id(10)}),
            task(50, 5, false),
        ],
        vec![close(10, "done"), close(11, "discarded")],
    ]);
    let v = view(&st);
    let got: Vec<(Id, u32)> = v.tasks.iter().map(|t| (t.id.clone(), t.rank)).collect();
    assert_eq!(got, vec![(id(50), 1), (id(12), 1), (id(10), 2), (id(11), 3)], "planning board first, then by rank");
    assert_eq!(board_of(&v, 1).order, vec![id(12), id(10), id(11)]);
    assert_eq!(task_of(&v, 10).status, TaskStatus::Done);
}

#[test]
fn progress_counts_tasks_and_drops_discarded_ones() {
    let st = fold(vec![
        vec![board_add(10, "execution"), task(1, 10, false), task(2, 10, false), task(3, 10, false), time(4, 10)],
        vec![close(1, "done"), close(3, "discarded"), close(4, "done")],
    ]);
    assert_eq!(board_of(&view(&st), 10).progress, Progress { tasks_done: 2, tasks: 3 });
}

#[test]
fn a_waiting_task_names_what_it_waits_for() {
    let st = fold(vec![vec![
        board_add(10, "execution"),
        task(1, 10, false),
        json!({"act": "task_add", "id": id(2), "board": id(10), "title": "s", "waits_for": [id(1)]}),
    ]]);
    let v = view(&st);
    assert_eq!(task_of(&v, 1).status, TaskStatus::InProgress);
    assert_eq!(task_of(&v, 2).status, TaskStatus::Waiting);
    assert_eq!(task_of(&v, 2).waits, WaitsView { planning: false, tasks: vec![id(1)], boards: vec![] });
    assert_eq!(task_of(&v, 2).waits_for, vec![id(1)]);
    // the links stay once the blocker is done: the graph keeps its edge
    let done = fold(vec![
        vec![
            board_add(10, "execution"),
            task(1, 10, false),
            json!({"act": "task_add", "id": id(2), "board": id(10), "title": "s", "waits_for": [id(1)]}),
        ],
        vec![close(1, "done")],
    ]);
    let v = view(&done);
    assert_eq!(task_of(&v, 2).waits_for, vec![id(1)]);
    assert_eq!(task_of(&v, 2).waits, WaitsView::default());
}

#[test]
fn boards_sort_planning_then_execution_then_finished_and_name_open_waits() {
    let st = fold(vec![
        vec![
            board_add(3, "execution"),
            json!({"act": "board_add", "id": id(2), "title": "a", "state": "planning", "waits_for": [id(3)]}),
            board_add(4, "execution"),
        ],
        vec![json!({"act": "board_set", "id": id(4), "fields": {"state": "finished"}})],
    ]);
    let v = view(&st);
    let order: Vec<&str> = v.boards.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(order, vec![id(2).as_str(), id(3).as_str(), id(4).as_str()]);
    assert_eq!(v.boards[0].waits_for, vec![id(3)]);
    assert_eq!(v.boards[0].waits_for_open, vec![id(3)]);
}

#[test]
fn the_filter_keeps_one_board_and_human_tasks() {
    let st = fold(vec![vec![
        board_add(1, "planning"),
        board_add(10, "planning"),
        task(11, 1, true),
        task(12, 1, false),
        time(13, 1),
        task(14, 10, true),
    ]]);
    let v = view(&st);
    let ids = |f: &BoardView| f.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
    let one = v.filtered(&BoardFilter { board: Some(id(10)), show: Show::Everything });
    assert_eq!(one.boards.len(), 1);
    assert_eq!(ids(&one), vec![id(14)]);
    let human = v.filtered(&BoardFilter { board: Some(id(1)), show: Show::Human });
    assert_eq!(ids(&human), vec![id(11)]);
    assert_eq!(human.boards[0].progress, board_of(&v, 1).progress, "progress is the board's, not the filter's");
    let all = v.filtered(&BoardFilter::default());
    assert_eq!(all, v);
}

#[test]
fn show_takes_the_four_values() {
    assert_eq!(Show::parse("everything"), Ok(Show::Everything));
    assert_eq!(Show::parse("human"), Ok(Show::Human));
    assert_eq!(Show::parse("mine"), Ok(Show::Mine));
    assert_eq!(Show::parse("problem"), Ok(Show::Problem));
    assert!(Show::parse("red").is_err());
}

fn marks(set: &[(u32, &str, Mark)]) -> BoardMarks {
    let mut m = BoardMarks::new();
    for (t, seat, mark) in set {
        set_mark(&mut m, &id(*t), seat, MarkEntry { mark: *mark, n: 1, eff: 1, at: 0 });
    }
    m
}

fn marked(st: &BoardsState, m: &BoardMarks, me: &str) -> BoardView {
    board_view_marked(st, &derive(st), m, me)
}

/// C§7 row by row, one task per row on one board.
#[test]
fn progress_follows_the_table_row_by_row() {
    let st = fold(vec![
        vec![
            board_add(10, "execution"),
            // done: finished whatever the marks
            task(11, 10, false),
            // open: a done mark and no problem mark
            task(21, 10, false),
            // open: done and problem - red beats green
            task(31, 10, false),
            // open: working only
            task(41, 10, false),
            // open: no mark
            task(51, 10, false),
            // discarded: leaves the total, its done mark too
            task(61, 10, false),
            // a time conditional: a stray mark counts nothing
            time(71, 10),
        ],
        vec![close(11, "done"), close(61, "discarded")],
    ]);
    let m = marks(&[
        (11, "a", Mark::Problem),
        (21, "a", Mark::Done),
        (31, "a", Mark::Done),
        (31, "b", Mark::Problem),
        (41, "a", Mark::Working),
        (61, "a", Mark::Done),
        (71, "a", Mark::Done),
    ]);
    let v = marked(&st, &m, "a");
    assert_eq!(board_of(&v, 10).progress, Progress { tasks_done: 2, tasks: 6 }, "11 by the verdict, 21 by its mark");
    assert_eq!(board_of(&view(&st), 10).progress.tasks_done, 1, "no marks: the verdict only");
    let t31 = task_of(&v, 31);
    assert_eq!(
        t31.marks,
        [SeatMark { seat: "a".to_string(), mark: Mark::Done }, SeatMark { seat: "b".to_string(), mark: Mark::Problem }]
    );
    assert!(t31.mine);
    assert!(task_of(&v, 11).marks.is_empty() && !task_of(&v, 11).mine, "a closed task shows no marks");
    assert!(task_of(&v, 71).marks.is_empty(), "a time conditional shows no marks");
}

#[test]
fn a_problem_mark_on_an_open_task_sets_the_boards_red_dot() {
    let st = fold(vec![
        vec![board_add(10, "execution"), board_add(20, "execution"), task(11, 10, false), task(21, 20, false)],
        vec![close(21, "done")],
    ]);
    let v = marked(&st, &marks(&[(11, "b", Mark::Problem), (21, "b", Mark::Problem)]), "a");
    assert!(board_of(&v, 10).problem);
    assert!(!board_of(&v, 20).problem, "the task is closed");
    let none = marked(&st, &marks(&[(11, "b", Mark::Working)]), "a");
    assert!(none.boards.iter().all(|x| !x.problem));
}

#[test]
fn mine_and_problem_keep_their_tasks() {
    let st = fold(vec![vec![
        board_add(1, "planning"),
        task(11, 1, false),
        task(12, 1, false),
        task(21, 1, false),
        task(31, 1, false),
    ]]);
    let m = {
        let mut m = marks(&[(11, "a", Mark::Working), (21, "b", Mark::Problem), (31, "b", Mark::Done)]);
        set_mark(&mut m, &id(12), "a", MarkEntry { mark: Mark::None, n: 2, eff: 2, at: 0 });
        m
    };
    let v = marked(&st, &m, "a");
    let ids = |f: &BoardView| f.tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
    let mine = v.filtered(&BoardFilter { board: None, show: Show::Mine });
    assert_eq!(ids(&mine), [id(11)], "a removed mark is not mine");
    let red = v.filtered(&BoardFilter { board: None, show: Show::Problem });
    assert_eq!(ids(&red), [id(21)]);
    let theirs = marked(&st, &m, "b").filtered(&BoardFilter { board: None, show: Show::Mine });
    assert_eq!(ids(&theirs).len(), 2);
}

#[test]
fn unmarked_fields_stay_off_the_wire() {
    let st = fold(vec![vec![board_add(1, "planning"), task(11, 1, false)]]);
    let v = serde_json::to_value(marked(&st, &marks(&[(11, "b", Mark::Problem)]), "a")).expect("ser");
    assert_eq!(v["tasks"][0]["marks"], json!([{"seat": "b", "mark": "problem"}]));
    assert_eq!(v["boards"][0]["problem"], json!(true));
    assert!(v["tasks"][0].get("mine").is_none());
    assert!(v["tasks"][0].get("chat").is_none());
    assert!(v["tasks"][0].get("ready_to_close").is_none());
    let back: BoardView = serde_json::from_value(v).expect("deserialize");
    assert_eq!(back, marked(&st, &marks(&[(11, "b", Mark::Problem)]), "a"));
}

#[test]
fn a_task_topic_is_the_prefix_and_exactly_32_lowercase_hex() {
    let s = id(7);
    assert_eq!(task_topic(&s), format!("task:{s}"));
    assert_eq!(task_of_topic(&task_topic(&s)), Some(s.clone()));
    for odd in [
        format!("Task:{s}"),
        format!("task:{}", "AB".repeat(16)),
        format!("task:{}", &s[..31]),
        format!("task:{s}0"),
        format!(" task:{s}"),
        format!("story:{s}"),
        "task:".to_string(),
        s.clone(),
    ] {
        assert_eq!(task_of_topic(&odd), None, "{odd}");
    }
    for reserved in ["task:x", "TASK:x", "Task:", "  task:abc", "story:x", "STORY:x", "  story:abc"] {
        assert!(is_reserved_topic(reserved), "{reserved}");
    }
    for free in ["tasks", "my task:x", "stories", "my story:x"] {
        assert!(!is_reserved_topic(free), "{free}");
    }
}

#[test]
fn a_task_entry_with_a_chat_round_trips() {
    let st = fold(vec![vec![board_add(1, "planning"), task(11, 1, false)]]);
    let mut v = view(&st);
    v.tasks[0].chat = Some(format!("topic:task:{}", id(11)));
    let back: BoardView = serde_json::from_value(serde_json::to_value(&v).expect("json")).expect("back");
    assert_eq!(back, v);
}

/// The same test the mark command runs: an open work task takes a mark.
#[test]
fn a_task_is_markable_while_open_and_a_work_task() {
    let st = fold(vec![
        vec![board_add(1, "planning"), task(2, 1, false), task(4, 1, false), time(5, 1)],
        vec![close(4, "done")],
    ]);
    let v = view(&st);
    assert!(task_of(&v, 2).markable);
    assert!(!task_of(&v, 4).markable, "a done task takes no mark");
    assert!(!task_of(&v, 5).markable, "a time conditional takes no mark");
}

#[test]
fn a_request_topic_names_half_the_id() {
    let id = "0123456789abcdef".repeat(4);
    let name = request_topic(&id);
    assert_eq!(name, format!("request:{}", &id[..32]));
    assert_eq!(request_of_topic(&name), Some(&id[..32]));
    for odd in [name.to_uppercase(), format!("request:{id}"), "request:".to_string(), format!("Request:{}", &id[..32])] {
        assert_eq!(request_of_topic(&odd), None, "{odd}");
        assert!(is_request_topic(&odd) && !is_reserved_topic(&odd), "{odd}");
    }
    assert!(!is_request_topic("requests"));
}
