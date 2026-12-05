// SPDX-License-Identifier: GPL-3.0-or-later
//! The read-only board (`docs/06_robo_scrum.md` §4.7, C§7): the nav rows
//! and the table rows built from a `BoardView`.

use std::collections::BTreeSet;

use molt_core::board_fold::{board_fold_one, BoardsState, FoldStep, GENERAL_BOARD_ID};
use molt_core::board_view::{board_view_of, BoardView};
use serde_json::{json, Value};

use crate::board::{head, nav_rows, parse_view, resolve_selected, table_rows, BoardUi};
use crate::i18n::Lexicon;
use crate::{BoardNavRow, BoardTableRow};

pub(crate) fn id(n: u32) -> String {
    format!("{n:08x}{:024}", 0)
}

/// The boards after each package applies, in order.
pub(crate) fn fold(packages: Vec<Vec<Value>>) -> BoardView {
    let seats: BTreeSet<String> = ["a", "b"].into_iter().map(String::from).collect();
    let mut st = BoardsState::default();
    for acts in packages {
        let p = json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts});
        assert_eq!(board_fold_one(&mut st, &p, &seats), FoldStep::Applied, "the fixture applies");
    }
    board_view_of(&st)
}

pub(crate) fn board(n: u32, title: &str, state: &str) -> Value {
    json!({"act": "board_add", "id": id(n), "title": title, "state": state})
}

pub(crate) fn story(n: u32, board: &str, title: &str, tasks: Vec<Value>) -> Value {
    json!({"act": "story_add", "id": id(n), "board": board, "title": title, "tasks": tasks})
}

pub(crate) fn task(n: u32, title: &str, human: bool) -> Value {
    json!({"id": id(n), "title": title, "human": human})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "story_close", "id": id(n), "verdict": verdict})
}

fn labels(rows: &[BoardNavRow]) -> Vec<String> {
    rows.iter().map(|r| r.label.to_string()).collect()
}

fn table_labels(rows: &[BoardTableRow]) -> Vec<String> {
    rows.iter().map(|r| r.label.to_string()).collect()
}

/// Three boards: one finished, one running with two tasks, one planning
/// that waits for the running one.
fn three_boards() -> BoardView {
    fold(vec![
        vec![
            board(10, "run", "execution"),
            board(20, "old", "execution"),
            json!({"act": "board_add", "id": id(30), "title": "next", "state": "planning", "waits_for": [id(10)]}),
            story(1, &id(10), "s1", vec![task(2, "t2", false), task(3, "t3", true)]),
            story(4, &id(20), "s4", vec![]),
        ],
        vec![close(4, "done")],
        vec![json!({"act": "board_set", "id": id(20), "fields": {"state": "finished"}})],
    ])
}

#[test]
fn the_nav_groups_boards_by_state_and_the_finished_group_folds_with_its_count() {
    let l = Lexicon::en();
    let v = three_boards();
    let folded = nav_rows(&v, &l, false);
    assert_eq!(labels(&folded), ["Planning", "General", "next", "Execution", "run", "Finished (1)"]);
    let heads: Vec<bool> = folded.iter().map(|r| r.header).collect();
    assert_eq!(heads, [true, false, false, true, false, true]);
    assert!(!folded[5].open, "the finished group starts folded");
    let open = nav_rows(&v, &l, true);
    assert_eq!(labels(&open).last().map(String::as_str), Some("old"));
    assert!(open[5].open);
    assert_eq!(open[6].group, 2);
}

#[test]
fn a_group_without_a_board_shows_no_heading() {
    let l = Lexicon::en();
    let v = board_view_of(&BoardsState::default());
    assert_eq!(labels(&nav_rows(&v, &l, false)), ["Planning", "General"]);
    let de = Lexicon::de();
    assert_eq!(labels(&nav_rows(&v, &de, false)), ["Planung", "Allgemein"], "the general board is localized");
}

#[test]
fn a_waiting_board_names_its_open_prerequisite_boards() {
    let l = Lexicon::en();
    let rows = nav_rows(&three_boards(), &l, true);
    let next = rows.iter().find(|r| r.label == "next").expect("next");
    assert_eq!(next.waits, "waits for: run");
    let run = rows.iter().find(|r| r.label == "run").expect("run");
    assert_eq!(run.waits, "", "nothing open to wait for");
}

#[test]
fn nav_progress_counts_tasks_or_the_stories_of_a_board_without_tasks() {
    let l = Lexicon::en();
    let rows = nav_rows(&three_boards(), &l, true);
    let run = rows.iter().find(|r| r.label == "run").expect("run");
    assert_eq!((run.done, run.total, run.number.as_str()), (0, 2, "0/2"));
    let old = rows.iter().find(|r| r.label == "old").expect("old");
    assert_eq!((old.done, old.total, old.number.as_str()), (1, 1, "1/1"), "no tasks: the story number");
    let general = rows.iter().find(|r| r.label == "General").expect("general");
    assert_eq!((general.done, general.total, general.number.as_str()), (0, 0, "0/0"));
}

#[test]
fn the_head_carries_both_numbers_or_the_stories_only() {
    let l = Lexicon::en();
    let v = three_boards();
    let h = head(&v, &id(10), &l).expect("run");
    assert_eq!((h.title.as_str(), h.state, h.done, h.total), ("run", 1, 0, 2));
    assert_eq!(h.numbers, "tasks 0/2 · stories 0/1");
    let h = head(&v, &id(20), &l).expect("old");
    assert_eq!((h.state, h.done, h.total, h.numbers.as_str()), (2, 1, 1, "stories 1/1"));
    let h = head(&v, &id(30), &l).expect("next");
    assert_eq!(h.waits, "waits for: run");
    let h = head(&v, GENERAL_BOARD_ID, &Lexicon::de()).expect("general");
    assert_eq!((h.title.as_str(), h.empty), ("Allgemein", true));
}

#[test]
fn the_selection_survives_and_falls_back_to_the_first_board() {
    let v = three_boards();
    assert_eq!(resolve_selected(&v, &id(10)), id(10));
    assert_eq!(resolve_selected(&v, &id(99)), GENERAL_BOARD_ID, "a vanished board");
    assert_eq!(resolve_selected(&v, ""), GENERAL_BOARD_ID);
}

/// One board with a story in each group: done, discarded, in progress,
/// waiting on a story, plus a wait story.
fn grouped() -> BoardView {
    let b = id(10);
    fold(vec![
        vec![
            board(10, "b", "execution"),
            story(1, &b, "alpha", vec![task(2, "t-a", false), task(3, "t-b", true)]),
            story(4, &b, "done one", vec![task(5, "t-c", false)]),
            story(6, &b, "dropped", vec![]),
            json!({"act": "story_add", "id": id(7), "board": b, "title": "later", "waits_for": [id(1)]}),
            json!({"act": "wait_add", "id": id(8), "board": b, "title": "pause", "at": "2026-12-01T09:30"}),
        ],
        vec![close(4, "done"), close(6, "discarded")],
    ])
}

#[test]
fn the_table_groups_stories_by_status_and_folds_the_finished_group() {
    let l = Lexicon::en();
    let ui = BoardUi::default();
    let rows = table_rows(&grouped(), &id(10), &ui.open, &l);
    assert_eq!(
        table_labels(&rows),
        ["In progress (2)", "alpha", "pause", "Waiting (1)", "later", "Finished (2)"]
    );
    let kinds: Vec<i32> = rows.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [0, 1, 1, 0, 1, 0]);
    let mut open = ui.open.clone();
    open.insert(format!("g:{}:2", id(10)));
    let rows = table_rows(&grouped(), &id(10), &open, &l);
    let tail: Vec<(String, i32)> = rows[5..].iter().map(|r| (r.label.to_string(), r.status)).collect();
    assert_eq!(
        tail,
        [("Finished (2)".to_string(), 2), ("done one".to_string(), 2), ("dropped".to_string(), 3)]
    );
}

#[test]
fn a_story_unfolds_to_its_tasks_and_stays_open_across_a_refresh() {
    let l = Lexicon::en();
    let mut ui = BoardUi::default();
    ui.adopt("w", grouped());
    let alpha = |rows: &[BoardTableRow]| rows.iter().find(|r| r.label == "alpha").cloned().expect("alpha");
    let rows = table_rows(&ui.view, &id(10), &ui.open, &l);
    assert!(alpha(&rows).foldable && !alpha(&rows).open);
    ui.toggle(&id(1));
    let rows = table_rows(&ui.view, &id(10), &ui.open, &l);
    assert!(alpha(&rows).open);
    assert_eq!(table_labels(&rows)[1..4], ["alpha", "t-a", "t-b"]);
    assert!(rows[3].human && !rows[2].human, "the human tag rides the task");
    assert_eq!(rows[2].kind, 2);
    // a refresh with a new task keeps the fold
    let v = fold(vec![
        vec![
            board(10, "b", "execution"),
            story(1, &id(10), "alpha", vec![task(2, "t-a", false), task(3, "t-b", true), task(9, "t-c", false)]),
        ],
    ]);
    ui.adopt("w", v);
    let rows = table_rows(&ui.view, &id(10), &ui.open, &l);
    assert_eq!(table_labels(&rows), ["In progress (1)", "alpha", "t-a", "t-b", "t-c"]);
    ui.toggle(&id(1));
    assert_eq!(table_rows(&ui.view, &id(10), &ui.open, &l).len(), 2);
    ui.toggle(&format!("g:{}:0", id(10)));
    assert_eq!(table_labels(&table_rows(&ui.view, &id(10), &ui.open, &l)), ["In progress (1)"]);
}

#[test]
fn a_workspace_switch_resets_the_folds_and_the_selection() {
    let mut ui = BoardUi::default();
    ui.adopt("w1", grouped());
    ui.toggle(&id(1));
    ui.selected = id(10);
    ui.adopt("w1", grouped());
    assert!(ui.open.contains(&id(1)) && ui.selected == id(10));
    ui.adopt("w2", grouped());
    assert!(!ui.open.contains(&id(1)));
    assert_eq!(ui.selected, "");
}

/// The table groups fold per board.
#[test]
fn a_group_fold_belongs_to_its_board() {
    let l = Lexicon::en();
    let v = fold(vec![vec![
        board(10, "a", "execution"),
        board(20, "b", "execution"),
        story(1, &id(10), "s-a", vec![]),
        story(2, &id(20), "s-b", vec![]),
    ]]);
    let mut ui = BoardUi::default();
    ui.adopt("w", v);
    ui.toggle(&format!("g:{}:0", id(10)));
    assert_eq!(table_labels(&table_rows(&ui.view, &id(10), &ui.open, &l)), ["In progress (1)"]);
    assert_eq!(table_labels(&table_rows(&ui.view, &id(20), &ui.open, &l)), ["In progress (1)", "s-b"]);
}

/// Only what folds enters the fold set: a task or a task-less story
/// never does.
#[test]
fn only_a_foldable_key_toggles() {
    let mut ui = BoardUi::default();
    ui.adopt("w", grouped());
    let before = ui.open.clone();
    for key in [id(2), id(7), "junk".to_string()] {
        ui.toggle(&key);
        assert_eq!(ui.open, before, "{key}");
    }
    for key in [id(1), format!("g:{}:1", id(10)), crate::board::FINISHED_KEY.to_string()] {
        ui.toggle(&key);
        assert!(ui.open.contains(&key), "{key}");
    }
}

#[test]
fn a_story_without_tasks_does_not_fold() {
    let l = Lexicon::en();
    let rows = table_rows(&grouped(), &id(10), &BoardUi::default().open, &l);
    let later = rows.iter().find(|r| r.label == "later").expect("later");
    assert!(!later.foldable);
}

#[test]
fn a_waiting_story_names_planning_its_stories_and_the_boards() {
    let l = Lexicon::en();
    let rows = table_rows(&grouped(), &id(10), &BoardUi::default().open, &l);
    let later = rows.iter().find(|r| r.label == "later").expect("later");
    assert_eq!(later.note, "waits for: alpha");
    let b = id(10);
    let v = fold(vec![vec![
        board(20, "first", "execution"),
        json!({"act": "board_add", "id": b, "title": "b", "state": "planning", "waits_for": [id(20)]}),
        story(1, &b, "s", vec![]),
    ]]);
    let rows = table_rows(&v, &b, &BoardUi::default().open, &l);
    let s = rows.iter().find(|r| r.label == "s").expect("s");
    assert_eq!(s.note, "waits for: board in planning, first");
    let rows = table_rows(&v, &b, &BoardUi::default().open, &Lexicon::de());
    let s = rows.iter().find(|r| r.label == "s").expect("s");
    assert_eq!(s.note, "wartet auf: Board in Planung, first");
}

#[test]
fn a_wait_story_shows_its_time() {
    let l = Lexicon::en();
    let rows = table_rows(&grouped(), &id(10), &BoardUi::default().open, &l);
    let pause = rows.iter().find(|r| r.label == "pause").expect("pause");
    assert!(pause.wait);
    assert_eq!(pause.note, "not before 2026-12-01 09:30 UTC");
}

#[test]
fn the_rows_of_one_board_only() {
    let l = Lexicon::en();
    let v = three_boards();
    let rows = table_rows(&v, &id(10), &BoardUi::default().open, &l);
    assert_eq!(table_labels(&rows), ["In progress (1)", "s1"]);
    assert!(table_rows(&v, GENERAL_BOARD_ID, &BoardUi::default().open, &l).is_empty());
}

/// An absent board is the empty default; one that does not deserialize
/// shows no board at all rather than pass for a real empty one.
#[test]
fn a_board_that_does_not_deserialize_shows_no_board() {
    let l = Lexicon::en();
    assert_eq!(parse_view(None), board_view_of(&BoardsState::default()));
    let bad = parse_view(Some(&json!({"columns": []})));
    assert!(bad.boards.is_empty() && bad.stories.is_empty());
    assert!(nav_rows(&bad, &l, true).is_empty());
    assert_eq!(resolve_selected(&bad, ""), "");
    assert!(head(&bad, "", &l).is_none());
    let v = three_boards();
    let wire = serde_json::to_value(&v).expect("serialize");
    assert_eq!(parse_view(Some(&wire)), v);
}

/// A waits reference outside the view falls back to the short id.
#[test]
fn a_missing_waits_reference_reads_as_its_short_id() {
    let l = Lexicon::en();
    let mut v = grouped();
    let later = v.stories.iter_mut().find(|s| s.title == "later").expect("later");
    later.waits.stories = vec![id(77)];
    later.waits.boards = vec![id(88)];
    let rows = table_rows(&v, &id(10), &BoardUi::default().open, &l);
    let note = rows.iter().find(|r| r.label == "later").expect("later").note.to_string();
    let short = molt_core::board_fold::short_id;
    assert_eq!(note, format!("waits for: {}, {}", short(&id(77)), short(&id(88))));
    let mut v = three_boards();
    let next = v.boards.iter_mut().find(|b| b.title == "next").expect("next");
    next.waits_for_open = vec![id(99)];
    let row = nav_rows(&v, &l, false).into_iter().find(|r| r.label == "next").expect("next");
    assert_eq!(row.waits.as_str(), format!("waits for: {}", short(&id(99))));
}

/// Every board and notice string, in both languages.
#[test]
fn ui_strings_carry_no_em_dash() {
    let lex = include_str!("../i18n.rs");
    let lines: Vec<&str> = lex.lines().filter(|l| l.starts_with("    bd_") || l.starts_with("    nt_")).collect();
    assert!(lines.len() >= 16, "{} lines", lines.len());
    for line in lines {
        assert!(!line.contains('\u{2014}') && !line.contains("&mdash;"), "{line}");
    }
}

/// The chat entry: on every open story, on a closed one only while its
/// thread is alive; a live thread reads as such.
#[test]
fn a_story_offers_its_chat_while_open_or_alive() {
    let l = Lexicon::en();
    let mut open = BoardUi::default().open;
    open.insert(format!("g:{}:2", id(10)));
    let chat = |v: &BoardView, title: &str| {
        table_rows(v, &id(10), &open, &l).into_iter().find(|r| r.label == title).expect(title).chat
    };
    let mut v = grouped();
    assert_eq!((chat(&v, "alpha"), chat(&v, "done one"), chat(&v, "dropped")), (1, 0, 0));
    for s in v.stories.iter_mut().filter(|s| s.title == "alpha" || s.title == "done one") {
        s.chat = Some(format!("topic:story:{}", s.id));
    }
    assert_eq!((chat(&v, "alpha"), chat(&v, "done one")), (2, 2));
}

// ---- S7: the draft ----

use crate::board::{MARK_ADDED, MARK_CHANGED, MARK_MOVED, MARK_REMOVED};

/// The board the draft tests start from: `run` in execution with story
/// `s1` (tasks `t2`, `t3`) and `s4` waiting for it, `plan` in planning
/// with `s5`, and the General board.
fn before_acts() -> Vec<Value> {
    vec![
        board(10, "run", "execution"),
        board(20, "plan", "planning"),
        story(1, &id(10), "s1", vec![task(2, "t2", false), task(3, "t3", true)]),
        json!({"act": "story_add", "id": id(4), "board": id(10), "title": "s4", "waits_for": [id(1)]}),
        story(5, &id(20), "s5", vec![]),
    ]
}

/// A `BoardUi` on [`before_acts`] with `run` selected and its stories unfolded.
fn drafting() -> BoardUi {
    let mut ui = BoardUi::default();
    ui.adopt("w", fold(vec![before_acts()]));
    ui.selected = id(10);
    ui.toggle(&id(1));
    ui
}

/// What the engine's preview would answer for the draft: the fold of
/// the base plus the draft as one more package.
fn preview_of(ui: &mut BoardUi) {
    let payload = ui.preview_due().expect("a draft wants a preview");
    let after = fold(vec![before_acts(), payload["acts"].as_array().expect("acts").clone()]);
    ui.adopt_preview(ui.gen, after, Vec::new());
}

fn row<'a>(rows: &'a [BoardTableRow], label: &str) -> &'a BoardTableRow {
    rows.iter().find(|r| r.label == label).unwrap_or_else(|| panic!("no row {label}: {:?}", table_labels(rows)))
}

#[test]
fn staging_collects_acts_in_order_and_undo_takes_back_the_latest() {
    let mut ui = drafting();
    assert!(ui.draft.is_empty() && !ui.editing);
    let s = ui.stage_story(&id(10), "one");
    let t = ui.stage_task(&s, "a");
    ui.stage_task(&s, "b");
    assert!(ui.editing, "staging is the draft");
    let acts: Vec<&str> = ui.draft.iter().map(|a| a["act"].as_str().expect("act")).collect();
    assert_eq!(acts, ["story_add", "task_add", "task_add"]);
    assert_eq!(ui.draft[0]["board"], json!(id(10)));
    assert_eq!(ui.draft[1]["story"], json!(s));
    assert!(s.len() == 32 && t.len() == 32 && s != t, "ids minted here: {s} {t}");
    let gen = ui.gen;
    assert!(ui.undo());
    assert_eq!(ui.draft.len(), 2);
    assert!(ui.gen > gen, "an undo is a new draft");
    ui.discard();
    assert!(ui.draft.is_empty() && !ui.editing);
    assert!(!ui.undo(), "nothing to undo");
}

#[test]
fn the_package_carries_the_acts_the_base_rev_and_a_count_summary() {
    let mut ui = drafting();
    assert!(ui.package().is_none(), "no draft, no package");
    let s = ui.stage_story(&id(10), "one");
    ui.stage_task(&s, "a");
    ui.stage_close(&id(1), "done");
    ui.stage_remove(&id(2));
    ui.stage_move(&id(4), molt_core::board_fold::GENERAL_BOARD_ID);
    let p = ui.package().expect("a package");
    assert_eq!(p["op"], json!("board_ops"));
    assert_eq!(p["base_rev"], json!(ui.view.rev));
    assert_eq!(p["acts"].as_array().map(Vec::len), Some(5));
    assert_eq!(p["summary"], json!("+2 ~1 -1 →1"));
    assert!(molt_core::board_fold::validate_board_payload(&p).is_ok(), "{p}");
    assert_eq!(p["acts"][3], json!({"act": "task_remove", "id": id(2)}));
}

#[test]
fn the_state_badge_and_the_plus_stage_board_acts() {
    let mut ui = drafting();
    ui.stage_state(&id(10), 2);
    assert_eq!(ui.draft[0], json!({"act": "board_set", "id": id(10), "fields": {"state": "finished"}}));
    let b = ui.stage_board("next");
    assert_eq!(ui.draft[1], json!({"act": "board_add", "id": b, "title": "next", "state": "planning"}));
    assert_eq!(ui.selected, b, "the new board is selected");
    ui.stage_remove(&b);
    assert_eq!(ui.draft[2], json!({"act": "board_remove", "id": b}));
}

#[test]
fn the_draft_round_trips_through_its_stored_form() {
    let mut ui = drafting();
    assert_eq!(ui.draft_json(), "", "an empty draft stores nothing");
    let s = ui.stage_story(&id(10), "one");
    ui.stage_task(&s, "a");
    let stored = ui.draft_json();
    let mut again = drafting();
    assert!(again.load_draft("w", &stored));
    assert_eq!(again.draft, ui.draft);
    assert!(again.editing);
    assert!(!again.load_draft("other", &stored), "another workspace's answer");
    let mut bad = drafting();
    assert!(!bad.load_draft("w", "{not json"));
    assert!(bad.draft.is_empty());
}

#[test]
fn a_preview_is_asked_once_per_draft_and_board() {
    let mut ui = drafting();
    assert!(ui.preview_due().is_none(), "no draft");
    ui.stage_story(&id(10), "one");
    assert!(ui.preview_due().is_some());
    assert!(ui.preview_due().is_none(), "asked already");
    ui.stage_story(&id(10), "two");
    assert!(ui.preview_due().is_some(), "a new draft");
    ui.adopt("w", fold(vec![before_acts(), vec![story(9, &id(10), "theirs", vec![])]]));
    assert!(ui.preview_due().is_some(), "a new board");
    let stale = ui.gen - 1;
    ui.adopt_preview(stale, ui.view.clone(), vec!["would be void: x".into()]);
    assert!(ui.preview.is_none(), "an older draft's answer is dropped");
}

#[test]
fn the_table_shows_the_draft_marked() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let s = ui.stage_story(&id(10), "one");
    ui.stage_task(&s, "a");
    ui.stage_close(&id(1), "done");
    ui.stage_remove(&id(4));
    preview_of(&mut ui);
    ui.toggle(&s);
    let mut open = ui.open.clone();
    open.insert(format!("g:{}:2", id(10)));
    ui.open = open;
    let rows = ui.rows(&l);
    assert_eq!(row(&rows, "one").mark, MARK_ADDED);
    assert_eq!(row(&rows, "a").mark, MARK_ADDED);
    assert_eq!(row(&rows, "s1").mark, MARK_CHANGED);
    assert_eq!(row(&rows, "s1").status, 2, "shown after the package: done");
    assert_eq!(row(&rows, "s4").mark, MARK_REMOVED, "a removed story stays visible, marked");
    assert_eq!(row(&rows, "t2").mark, 0);
    let nav = ui.nav(&l);
    let run = nav.iter().find(|r| r.label == "run").expect("run");
    assert_eq!(run.mark, MARK_CHANGED, "the nav marks every board the draft touches");
    let general = nav.iter().find(|r| r.label == "General").expect("general");
    assert_eq!(general.mark, 0);
}

#[test]
fn a_move_and_a_removed_board_are_marked_and_offered_only_where_they_apply() {
    let l = Lexicon::en();
    let mut ui = drafting();
    let rows = ui.rows(&l);
    assert!(row(&rows, "s4").can_move, "a waiting story, another board exists");
    assert!(!row(&rows, "s1").can_move, "in progress does not move");
    assert!(row(&rows, "s1").can_task && row(&rows, "s1").can_done && row(&rows, "s1").can_remove);
    assert!(row(&rows, "t2").can_remove && !row(&rows, "t2").can_task);
    let (ids, labels) = ui.targets(&l);
    assert_eq!(ids, [molt_core::board_fold::GENERAL_BOARD_ID.to_string(), id(20)]);
    assert_eq!(labels, ["General", "plan"]);
    ui.stage_move(&id(5), &id(10));
    ui.stage_remove(&id(20));
    ui.stage_remove(&id(4));
    preview_of(&mut ui);
    let nav = ui.nav(&l);
    assert_eq!(nav.iter().find(|r| r.label == "plan").expect("plan").mark, MARK_REMOVED, "a removed board stays listed");
    assert_eq!(nav.iter().find(|r| r.label == "run").expect("run").mark, MARK_CHANGED, "it receives a story");
    let rows = ui.rows(&l);
    assert_eq!(row(&rows, "s5").mark, MARK_MOVED);
    assert_eq!(row(&rows, "s4").mark, MARK_REMOVED);
    assert!(!row(&rows, "s4").can_task && !row(&rows, "s4").can_remove && !row(&rows, "s4").can_done, "a removed row offers nothing");
    let (ids, _) = ui.targets(&l);
    assert_eq!(ids, [molt_core::board_fold::GENERAL_BOARD_ID.to_string()], "a removed board takes no story");
}

#[test]
fn a_void_draft_says_why_in_the_ui_language() {
    let mut ui = drafting();
    ui.stage_close(&id(1), "done");
    let base = ui.view.clone();
    let payload = ui.preview_due().expect("due");
    assert!(payload["acts"].is_array());
    ui.adopt_preview(ui.gen, base, vec!["would be void: 00000001 unknown story".to_string()]);
    assert_eq!(ui.void_line(&Lexicon::en()), "would be void: 00000001 unknown story");
    assert_eq!(ui.void_line(&Lexicon::de()), "wäre nichtig: 00000001 unknown story");
    ui.discard();
    assert_eq!(ui.void_line(&Lexicon::en()), "", "no draft, no void");
}
