use super::*;
use crate::board_marks::{set_mark, BoardMarks, Mark, MarkEntry};
use crate::board_fold::tests::{id, pkg, seats};
use crate::board_fold::{board_fold, GENERAL_BOARD_ID};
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

fn story(n: u32, board: &str, tasks: Vec<Value>) -> Value {
    json!({"act": "story_add", "id": id(n), "board": board, "title": "s", "tasks": tasks})
}

fn task(n: u32, human: bool) -> Value {
    json!({"id": id(n), "title": "t", "human": human})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "story_close", "id": id(n), "verdict": verdict})
}

#[test]
fn the_empty_state_pins_the_json_shape() {
    let v = serde_json::to_value(view(&BoardsState::default())).expect("serialize");
    assert_eq!(
        v,
        json!({
            "rev": 0,
            "boards": [{
                "id": GENERAL_BOARD_ID, "title": "", "details": "", "state": "planning",
                "waits_for": [], "waits_for_open": [],
                "progress": {"stories_done": 0, "stories": 0, "tasks_done": 0, "tasks": 0}
            }],
            "stories": []
        })
    );
}

#[test]
fn a_story_pins_the_json_shape_of_both_kinds() {
    let g = GENERAL_BOARD_ID;
    let st = fold(vec![vec![
        story(1, g, vec![task(2, true)]),
        json!({"act": "wait_add", "id": id(3), "board": g, "title": "w", "at": "2026-12-01T00:00"}),
    ]]);
    let v = serde_json::to_value(view(&st)).expect("serialize");
    let stories = v["stories"].as_array().expect("stories");
    let work = stories.iter().find(|s| s["id"] == json!(id(1))).expect("work story");
    assert_eq!(
        work,
        &json!({
            "id": id(1), "board": g, "title": "s", "kind": "work",
            "acceptance": "", "out_of_scope": "", "preconditions": "", "waits_for": [],
            "verdict": null, "status": "waiting",
            "waits": {"planning": true, "stories": [], "boards": []},
            "tasks": [{"id": id(2), "title": "t", "details": "", "human": true, "markable": true}]
        })
    );
    let wait = stories.iter().find(|s| s["id"] == json!(id(3))).expect("wait story");
    assert_eq!(
        wait,
        &json!({
            "id": id(3), "board": g, "title": "w", "kind": "wait", "at": "2026-12-01T00:00",
            "verdict": null, "status": "waiting",
            "waits": {"planning": true, "stories": [], "boards": []},
            "tasks": []
        })
    );
}

#[test]
fn the_view_survives_a_serde_round_trip() {
    let g = GENERAL_BOARD_ID;
    let st = fold(vec![vec![
        story(1, g, vec![task(2, false)]),
        json!({"act": "wait_add", "id": id(3), "board": g, "title": "w", "at": "2026-12-01T00:00"}),
    ]]);
    let v = view(&st);
    let back: BoardView =
        serde_json::from_value(serde_json::to_value(&v).expect("serialize")).expect("deserialize");
    assert_eq!(back, v);
}

#[test]
fn progress_counts_a_done_storys_tasks_and_drops_a_discarded_storys() {
    let b = id(10);
    let st = fold(vec![
        vec![
            board_add(10, "execution"),
            story(1, &b, vec![task(11, false), task(12, false)]),
            story(2, &b, vec![task(13, false)]),
            story(3, &b, vec![task(14, false), task(15, false), task(16, false)]),
        ],
        vec![close(1, "done"), close(3, "discarded")],
    ]);
    let v = view(&st);
    let p = &v.boards.iter().find(|x| x.id == b).expect("board").progress;
    assert_eq!(
        *p,
        Progress {
            stories_done: 1,
            stories: 2,
            tasks_done: 2,
            tasks: 3
        }
    );
}

#[test]
fn a_waiting_story_names_what_it_waits_for() {
    let b = id(10);
    let st = fold(vec![vec![
        board_add(10, "execution"),
        story(1, &b, vec![]),
        json!({"act": "story_add", "id": id(2), "board": b, "title": "s", "waits_for": [id(1)]}),
    ]]);
    let v = view(&st);
    let s1 = v.stories.iter().find(|s| s.id == id(1)).expect("s1");
    let s2 = v.stories.iter().find(|s| s.id == id(2)).expect("s2");
    assert_eq!(s1.status, StoryStatus::InProgress);
    assert_eq!(s2.status, StoryStatus::Waiting);
    assert_eq!(
        s2.waits,
        WaitsView {
            planning: false,
            stories: vec![id(1)],
            boards: vec![]
        }
    );
}

#[test]
fn boards_sort_planning_then_execution_then_finished_and_name_open_waits() {
    let st = fold(vec![vec![
        board_add(3, "execution"),
        json!({"act": "board_add", "id": id(2), "title": "a", "state": "planning", "waits_for": [id(3)]}),
    ]]);
    let v = view(&st);
    let order: Vec<&str> = v.boards.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(order, vec![GENERAL_BOARD_ID, id(2).as_str(), id(3).as_str()]);
    let waiting = &v.boards[1];
    assert_eq!(waiting.waits_for, vec![id(3)]);
    assert_eq!(waiting.waits_for_open, vec![id(3)]);
}

#[test]
fn the_filter_keeps_one_board_and_human_tasks() {
    let g = GENERAL_BOARD_ID;
    let b = id(10);
    let st = fold(vec![vec![
        board_add(10, "planning"),
        story(1, g, vec![task(11, true), task(12, false)]),
        story(2, g, vec![task(13, false)]),
        story(3, &b, vec![task(14, true)]),
    ]]);
    let v = view(&st);
    let one = v.filtered(&BoardFilter {
        board: Some(b.clone()),
        show: Show::Everything,
    });
    assert_eq!(one.boards.len(), 1);
    assert_eq!(one.stories.iter().map(|s| s.id.clone()).collect::<Vec<_>>(), vec![id(3)]);
    let human = v.filtered(&BoardFilter {
        board: Some(g.to_string()),
        show: Show::Human,
    });
    assert_eq!(human.stories.len(), 1);
    assert_eq!(
        human.stories[0].tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
        vec![id(11)]
    );
    assert_eq!(human.boards[0].progress, v.boards[0].progress, "progress is the board's, not the filter's");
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

fn story_of(v: &BoardView, n: u32) -> &StoryEntry {
    v.stories.iter().find(|s| s.id == id(n)).expect("story")
}

/// C§7 row by row, one story per row on one board.
#[test]
fn progress_follows_the_table_row_by_row() {
    let b = id(10);
    let st = fold(vec![
        vec![
            board_add(10, "execution"),
            // done story: finished whatever the marks
            story(1, &b, vec![task(11, false), task(12, false)]),
            // open: a done mark and no problem mark
            story(2, &b, vec![task(21, false)]),
            // open: done and problem - red beats green
            story(3, &b, vec![task(31, false)]),
            // open: working only
            story(4, &b, vec![task(41, false)]),
            // open: no mark
            story(5, &b, vec![task(51, false)]),
            // discarded: leaves the total, its done mark too
            story(6, &b, vec![task(61, false)]),
        ],
        vec![close(1, "done"), close(6, "discarded")],
    ]);
    let m = marks(&[
        (11, "a", Mark::Problem),
        (21, "a", Mark::Done),
        (31, "a", Mark::Done),
        (31, "b", Mark::Problem),
        (41, "a", Mark::Working),
        (61, "a", Mark::Done),
    ]);
    let v = marked(&st, &m, "a");
    let p = v.boards.iter().find(|x| x.id == b).expect("board").progress;
    assert_eq!(
        p,
        Progress { stories_done: 1, stories: 5, tasks_done: 3, tasks: 6 },
        "11, 12 by the verdict, 21 by its mark"
    );
    assert_eq!(view(&st).boards.iter().find(|x| x.id == b).expect("board").progress.tasks_done, 2, "no marks: the verdict only");
    assert!(story_of(&v, 2).ready_to_close, "every task finished by marks");
    for n in [1, 3, 4, 5, 6] {
        assert!(!story_of(&v, n).ready_to_close, "story {n}");
    }
    let task31 = &story_of(&v, 3).tasks[0];
    assert_eq!(
        task31.marks,
        [SeatMark { seat: "a".to_string(), mark: Mark::Done }, SeatMark { seat: "b".to_string(), mark: Mark::Problem }]
    );
    assert!(task31.mine);
    assert!(story_of(&v, 1).tasks.iter().all(|t| t.marks.is_empty()), "a closed story shows no marks");
}

#[test]
fn only_a_story_in_progress_with_tasks_is_ready_to_close() {
    let g = GENERAL_BOARD_ID;
    let st = fold(vec![vec![story(1, g, vec![]), story(2, g, vec![task(21, false)])]]);
    let m = marks(&[(21, "a", Mark::Done)]);
    let v = marked(&st, &m, "a");
    assert!(!story_of(&v, 1).ready_to_close, "no tasks");
    assert_eq!(story_of(&v, 2).status, StoryStatus::Waiting, "the board is in planning");
    assert!(!story_of(&v, 2).ready_to_close, "waiting");
    let running = fold(vec![vec![
        json!({"act": "board_set", "id": g, "fields": {"state": "execution"}}),
        story(2, g, vec![task(21, false)]),
    ]]);
    assert!(story_of(&marked(&running, &m, "a"), 2).ready_to_close);
}

#[test]
fn a_problem_mark_on_an_open_story_sets_the_boards_red_dot() {
    let b = id(10);
    let g = GENERAL_BOARD_ID;
    let st = fold(vec![
        vec![board_add(10, "execution"), story(1, &b, vec![task(11, false)]), story(2, g, vec![task(21, false)])],
        vec![close(2, "done")],
    ]);
    let v = marked(&st, &marks(&[(11, "b", Mark::Problem), (21, "b", Mark::Problem)]), "a");
    assert!(v.boards.iter().find(|x| x.id == b).expect("board").problem);
    assert!(!v.boards.iter().find(|x| x.id == g).expect("general").problem, "the story is closed");
    let none = marked(&st, &marks(&[(11, "b", Mark::Working)]), "a");
    assert!(none.boards.iter().all(|x| !x.problem));
}

#[test]
fn mine_and_problem_keep_their_tasks_and_stories() {
    let g = GENERAL_BOARD_ID;
    let st = fold(vec![vec![
        story(1, g, vec![task(11, false), task(12, false)]),
        story(2, g, vec![task(21, false)]),
        story(3, g, vec![task(31, false)]),
    ]]);
    let m = {
        let mut m = marks(&[(11, "a", Mark::Working), (21, "b", Mark::Problem), (31, "b", Mark::Done)]);
        set_mark(&mut m, &id(12), "a", MarkEntry { mark: Mark::None, n: 2, eff: 2, at: 0 });
        m
    };
    let v = marked(&st, &m, "a");
    let ids = |f: &BoardView| -> Vec<(String, Vec<String>)> {
        f.stories.iter().map(|s| (s.id.clone(), s.tasks.iter().map(|t| t.id.clone()).collect())).collect()
    };
    let mine = v.filtered(&BoardFilter { board: None, show: Show::Mine });
    assert_eq!(ids(&mine), [(id(1), vec![id(11)])], "a removed mark is not mine");
    let red = v.filtered(&BoardFilter { board: None, show: Show::Problem });
    assert_eq!(ids(&red), [(id(2), vec![id(21)])]);
    let theirs = marked(&st, &m, "b").filtered(&BoardFilter { board: None, show: Show::Mine });
    assert_eq!(ids(&theirs).len(), 2);
}

#[test]
fn unmarked_fields_stay_off_the_wire() {
    let g = GENERAL_BOARD_ID;
    let st = fold(vec![vec![story(1, g, vec![task(11, false)])]]);
    let v = serde_json::to_value(marked(&st, &marks(&[(11, "b", Mark::Problem)]), "a")).expect("ser");
    assert_eq!(v["stories"][0]["tasks"][0]["marks"], json!([{"seat": "b", "mark": "problem"}]));
    assert_eq!(v["boards"][0]["problem"], json!(true));
    assert!(v["stories"][0]["tasks"][0].get("mine").is_none());
    assert!(v["stories"][0].get("ready_to_close").is_none());
    let back: BoardView = serde_json::from_value(v).expect("deserialize");
    assert_eq!(back, marked(&st, &marks(&[(11, "b", Mark::Problem)]), "a"));
}

#[test]
fn a_story_topic_is_the_prefix_and_exactly_32_lowercase_hex() {
    let s = id(7);
    assert_eq!(story_topic(&s), format!("story:{s}"));
    assert_eq!(story_of_topic(&story_topic(&s)), Some(s.clone()));
    for odd in [
        format!("Story:{s}"),
        format!("story:{}", "AB".repeat(16)),
        format!("story:{}", &s[..31]),
        format!("story:{s}0"),
        format!(" story:{s}"),
        "story:".to_string(),
        s.clone(),
    ] {
        assert_eq!(story_of_topic(&odd), None, "{odd}");
    }
    for reserved in ["story:x", "STORY:x", "Story:", "  story:abc"] {
        assert!(is_reserved_topic(reserved), "{reserved}");
    }
    assert!(!is_reserved_topic("stories"));
    assert!(!is_reserved_topic("my story:x"));
}

#[test]
fn a_story_entry_without_a_chat_keeps_its_wire_shape() {
    let st = fold(vec![vec![story(1, GENERAL_BOARD_ID, vec![])]]);
    let mut v = view(&st);
    let plain = serde_json::to_value(&v.stories[0]).expect("json");
    assert!(plain.get("chat").is_none(), "{plain}");
    v.stories[0].chat = Some(format!("topic:story:{}", id(1)));
    let back: BoardView = serde_json::from_value(serde_json::to_value(&v).expect("json")).expect("back");
    assert_eq!(back, v);
}

/// S9: a task takes a mark while its story is open - the same test the
/// mark command runs.
#[test]
fn a_task_is_markable_while_its_story_is_open() {
    let g = GENERAL_BOARD_ID;
    let st = fold(vec![
        vec![story(1, g, vec![task(2, false)]), story(3, g, vec![task(4, false)])],
        vec![close(3, "done")],
    ]);
    let v = view(&st);
    let markable = |t: &str| v.stories.iter().flat_map(|s| &s.tasks).find(|x| x.id == t).expect("task").markable;
    assert!(markable(&id(2)));
    assert!(!markable(&id(4)), "a done story's task takes no mark");
}
