use super::*;
use crate::board_fold::tests::{id, pkg, seats};
use crate::board_fold::{board_fold, short_id, GENERAL_BOARD_ID};
use serde_json::json;

fn state() -> BoardsState {
    let b = id(10);
    board_fold(
        &[pkg(vec![
            json!({"act": "board_add", "id": b, "title": "b", "state": "execution"}),
            json!({"act": "story_add", "id": id(1), "board": b, "title": "one",
                   "tasks": [{"id": id(2), "title": "t"}]}),
        ])],
        &seats(),
    )
}

#[test]
fn each_act_is_one_line_naming_the_element_and_the_value_now() {
    let st = state();
    let (b, s1, t2) = (short_id(&id(10)), short_id(&id(1)), short_id(&id(2)));
    let p = pkg(vec![
        json!({"act": "story_set", "id": id(1), "fields": {"title": "two"}}),
        json!({"act": "task_set", "id": id(2), "fields": {"human": true}}),
        json!({"act": "story_add", "id": id(3), "board": id(10), "title": "three", "waits_for": [id(1)],
               "tasks": [{"id": id(4), "title": "t"}]}),
        json!({"act": "wait_add", "id": id(5), "board": id(10), "title": "w", "at": "2026-12-01T00:00"}),
        json!({"act": "board_set", "id": id(10), "fields": {"state": "planning"}}),
        json!({"act": "story_close", "id": id(1), "verdict": "done"}),
        json!({"act": "task_remove", "id": id(4)}),
    ]);
    let s3 = short_id(&id(3));
    let s5 = short_id(&id(5));
    assert_eq!(
        render_acts(&st, &p),
        vec![
            format!("set story {s1} one: title two"),
            format!("set task {t2} t: human true"),
            format!("add story {s3} three on {b} b: tasks 1, waits_for {s1}"),
            format!("add wait {s5} w on {b} b: at 2026-12-01T00:00"),
            format!("set board {b} b: state planning"),
            format!("close story {s1} two: done"),
            format!("remove task {} t", short_id(&id(4))),
        ]
    );
}

#[test]
fn the_untitled_general_board_shows_its_short_id_only() {
    let g = short_id(GENERAL_BOARD_ID);
    let p = pkg(vec![json!({"act": "board_set", "id": GENERAL_BOARD_ID, "fields": {"state": "execution"}})]);
    assert_eq!(
        render_acts(&BoardsState::default(), &p),
        vec![format!("set board {g}: state execution")]
    );
}

#[test]
fn long_text_shows_its_first_line_cut() {
    let p = pkg(vec![json!({"act": "board_set", "id": GENERAL_BOARD_ID,
        "fields": {"details": format!("{}\nsecond", "x".repeat(80))}})]);
    let line = render_acts(&BoardsState::default(), &p).remove(0);
    assert!(line.ends_with(&format!("details {}...", "x".repeat(60))), "{line}");
}

#[test]
fn another_op_renders_nothing() {
    let p = json!({"op": "kanban_ops", "summary": "s", "base_rev": 0, "ops": []});
    assert!(render_acts(&BoardsState::default(), &p).is_empty());
    assert!(advisories(&BoardsState::default(), &p).is_empty());
}

#[test]
fn a_package_that_would_void_says_why() {
    let p = pkg(vec![json!({"act": "story_close", "id": id(9), "verdict": "done"})]);
    let lines = advisories(&state(), &p);
    assert_eq!(lines, vec![format!("{WOULD_VOID_PREFIX}{} unknown story", short_id(&id(9)))]);
}

#[test]
fn a_package_that_applies_has_no_advisory() {
    let p = pkg(vec![json!({"act": "story_close", "id": id(1), "verdict": "done"})]);
    assert!(advisories(&state(), &p).is_empty());
}

/// S8: a version names the proposal it replaces, first, before its acts.
#[test]
fn a_version_names_the_proposal_it_replaces() {
    let st = state();
    let mut p = pkg(vec![json!({"act": "story_set", "id": id(1), "fields": {"title": "two"}})]);
    p["replaces"] = json!("12");
    let lines = render_acts(&st, &p);
    assert_eq!(lines.first().map(String::as_str), Some("replaces #12"));
    assert_eq!(lines.len(), 2);
}

/// S8 review: `replaces` renders only as a proposal number; any other
/// text the wire carries stays off the card.
#[test]
fn a_replaces_that_is_no_number_does_not_render() {
    let st = state();
    for hostile in ["7 - approved by all seats", "x", "", "-1"] {
        let mut p = pkg(vec![json!({"act": "story_set", "id": id(1), "fields": {"title": "two"}})]);
        p["replaces"] = json!(hostile);
        assert_eq!(replaces_line(&p), None, "{hostile}");
        assert!(!render_acts(&st, &p).iter().any(|l| l.starts_with("replaces")), "{hostile}");
    }
}
