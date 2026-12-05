// SPDX-License-Identifier: GPL-3.0-or-later
//! The read-only board in the window (`docs/06_robo_scrum.md` §4.7): fed
//! a serialized `BoardView` at the pane's own seam, no engine.

use molt_core::board_view::BoardView;
use serde_json::json;

use super::*;
use crate::tests::board::{board, fold, id, story, task};
use crate::Board;

/// Three boards: `run` (execution, story `s1` with two tasks), `next`
/// (planning, waits for `run`) and `old` (finished).
fn view() -> BoardView {
    fold(vec![
        vec![
            board(10, "run", "execution"),
            board(20, "old", "execution"),
            json!({"act": "board_add", "id": id(30), "title": "next", "state": "planning", "waits_for": [id(10)]}),
            story(1, &id(10), "s1", vec![task(2, "t2", false), task(3, "t3", true)]),
            story(4, &id(20), "s4", vec![]),
        ],
        vec![json!({"act": "story_close", "id": id(4), "verdict": "done"})],
        vec![json!({"act": "board_set", "id": id(20), "fields": {"state": "finished"}})],
    ])
}

/// The main screen on the Robo-Scrum surface, wired and fed `v` the way
/// the mirror feeds it (through the serialized snapshot value).
fn board_window(v: &BoardView) -> (AppWindow, Shown) {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("headless window");
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    apply_strings(&ui, 0);
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("board".into());
    let views = ["board", "proposals"]
        .iter()
        .map(|k| ViewItem { key: (*k).into(), name: (*k).into(), ..ViewItem::default() })
        .collect::<Vec<_>>();
    ui.set_surfaces(ModelRc::new(VecModel::from(vec![SurfaceTab {
        key: "quests".into(),
        gated: true,
        views: ModelRc::new(VecModel::from(views)),
        ..SurfaceTab::default()
    }])));
    crate::actions::board::with(|st| *st = crate::board::BoardUi::default());
    crate::actions::board::wire(&ui);
    let wire = serde_json::to_value(v).expect("serialize");
    crate::actions::board::show(&ui, "w", 0, Some(crate::board::parse_view(Some(&wire))));
    let shown = show_headless(&ui);
    (ui, shown)
}

/// A fold through the callback replaces no model: the rows patch in place.
#[test]
fn a_fold_patches_the_rows_in_place() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(10).into());
    let before = g.get_rows();
    assert_eq!(before.row_count(), 2, "the heading and s1, folded");
    g.invoke_toggle(id(1).into());
    let after = g.get_rows();
    assert!(before == after, "the same model");
    let labels: Vec<String> = after.iter().map(|r| r.label.to_string()).collect();
    assert_eq!(labels, ["In progress (1)", "s1", "t2", "t3"]);
    assert_eq!(g.get_numbers().as_str(), "tasks 0/2 · stories 0/1");
}

/// The elements of component `ty` labelled `label`.
#[cfg(feature = "live-preview")]
fn of(ui: &AppWindow, ty: &str, label: &str) -> Vec<i_slint_backend_testing::ElementHandle> {
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, ty)
        .filter(|e| e.accessible_label().is_some_and(|l| l == label))
        .collect()
}

#[cfg(feature = "live-preview")]
#[test]
fn the_nav_shows_the_boards_in_their_groups() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    for head in ["Planning", "Execution", "Finished (1)"] {
        assert_eq!(of(&ui, "BoardGroupHead", head).len(), 1, "{head}");
    }
    for row in ["General", "next", "run"] {
        assert_eq!(of(&ui, "BoardRow", row).len(), 1, "{row}");
    }
    assert!(of(&ui, "BoardRow", "old").is_empty(), "the finished group starts folded");
    click(&ui, &of(&ui, "BoardGroupHead", "Finished (1)")[0]);
    assert_eq!(of(&ui, "BoardRow", "old").len(), 1, "unfolded");
}

#[cfg(feature = "live-preview")]
#[test]
fn selecting_a_board_shows_its_table() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    let g = ui.global::<Board>();
    assert_eq!(g.get_title().as_str(), "General", "the first board");
    assert!(g.get_empty());
    assert!(of(&ui, "BoardLine", "s1").is_empty());
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    assert_eq!(g.get_selected().as_str(), id(10));
    assert_eq!(g.get_title().as_str(), "run");
    assert_eq!(of(&ui, "BoardLine", "s1").len(), 1, "its story");
    assert_eq!(ui.get_selected_view().as_str(), "board");
}

#[cfg(feature = "live-preview")]
#[test]
fn a_story_row_unfolds_to_its_tasks_on_a_click() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    assert!(of(&ui, "BoardLine", "t2").is_empty());
    click(&ui, &of(&ui, "BoardLine", "s1")[0]);
    assert_eq!(of(&ui, "BoardLine", "t2").len(), 1);
    assert_eq!(of(&ui, "BoardLine", "t3").len(), 1);
}

/// Only the rows in view exist as element trees.
#[cfg(feature = "live-preview")]
#[test]
fn the_table_windows_its_rows() {
    let stories = (1..=80).map(|n| story(100 + n, &id(10), &format!("s{n:02}"), vec![])).collect();
    let v = fold(vec![vec![board(10, "run", "execution")], stories]);
    let (ui, _shown) = board_window(&v);
    rail_settled();
    ui.global::<Board>().invoke_select(id(10).into());
    assert_eq!(ui.global::<Board>().get_rows().row_count(), 81);
    let live = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "BoardLine").count();
    assert!(live > 5 && live < 60, "{live} rows built");
}
