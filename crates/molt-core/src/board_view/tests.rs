use super::*;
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
            "tasks": [{"id": id(2), "title": "t", "details": "", "human": true}]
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
fn show_takes_everything_and_human_only_for_now() {
    assert_eq!(Show::parse("everything"), Ok(Show::Everything));
    assert_eq!(Show::parse("human"), Ok(Show::Human));
    assert!(Show::parse("mine").is_err());
    assert!(Show::parse("problem").is_err());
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
