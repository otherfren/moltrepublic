// SPDX-License-Identifier: GPL-3.0-or-later
//! The read-only board in the window (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.7): fed
//! a serialized `BoardView` at the pane's own seam, no engine.

use molt_core::board_view::BoardView;
use serde_json::json;

use super::*;
use crate::tests::board::{board, fold, id, story, task};
use crate::Board;

/// Three boards: `run` (execution, story `s1` with two tasks), `next`
/// (planning, waits for `run`) and `old` (finished).
fn view_packages() -> Vec<Vec<serde_json::Value>> {
    vec![
        vec![
            board(10, "run", "execution"),
            board(20, "old", "execution"),
            json!({"act": "board_add", "id": id(30), "title": "next", "state": "planning", "waits_for": [id(10)]}),
            story(1, &id(10), "s1", vec![task(2, "t2", false), task(3, "t3", true)]),
            story(4, &id(20), "s4", vec![]),
        ],
        vec![json!({"act": "story_close", "id": id(4), "verdict": "done"})],
        vec![json!({"act": "board_set", "id": id(20), "fields": {"state": "finished"}})],
    ]
}

fn view() -> BoardView {
    fold(view_packages())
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

/// The nav patches in place too.
#[test]
fn the_nav_patches_in_place() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    let before = g.get_nav();
    g.invoke_toggle(crate::board::FINISHED_KEY.into());
    let after = g.get_nav();
    assert!(before == after, "the same model");
    assert!(after.iter().any(|r| r.label == "old"), "unfolded");
}

/// A push without the selected board selects the first; a board that
/// changes its state group stays selected.
#[test]
fn render_reselects_when_the_board_vanishes_and_keeps_it_across_groups() {
    let (ui, _shown) = board_window(&view());
    let g = ui.global::<Board>();
    g.invoke_select(id(30).into());
    let moved = fold(vec![
        vec![
            board(10, "run", "execution"),
            json!({"act": "board_add", "id": id(30), "title": "next", "state": "planning"}),
        ],
        vec![json!({"act": "board_set", "id": id(30), "fields": {"state": "execution"}})],
    ]);
    crate::actions::board::show(&ui, "w", 0, Some(moved));
    assert_eq!(g.get_selected().as_str(), id(30));
    assert_eq!(g.get_state(), 1, "its new group");
    let gone = fold(vec![vec![board(10, "run", "execution")]]);
    crate::actions::board::show(&ui, "w", 0, Some(gone));
    assert_eq!(g.get_selected().as_str(), molt_core::board_fold::GENERAL_BOARD_ID);
    assert_eq!(g.get_title().as_str(), "General");
}

/// A snapshot board that does not deserialize shows no board at all.
#[test]
fn an_unreadable_board_shows_nothing() {
    let (ui, _shown) = board_window(&view());
    let bad = crate::board::parse_view(Some(&json!({"columns": []})));
    crate::actions::board::show(&ui, "w", 0, Some(bad));
    let g = ui.global::<Board>();
    assert_eq!(g.get_nav().row_count(), 0);
    assert!(!g.get_present());
    assert_eq!(g.get_rows().row_count(), 0);
}

/// A non-foldable heading does nothing when activated.
#[cfg(feature = "live-preview")]
#[test]
fn a_plain_group_heading_has_no_action() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    of(&ui, "BoardGroupHead", "Planning")[0].invoke_accessible_default_action();
    assert!(of(&ui, "BoardRow", "old").is_empty(), "finished stays folded");
    assert!(!ui.global::<Board>().get_nav().iter().any(|r| r.open));
}

/// Activating a task row folds nothing.
#[cfg(feature = "live-preview")]
#[test]
fn a_task_row_has_no_action() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    click(&ui, &of(&ui, "BoardLine", "s1")[0]);
    of(&ui, "BoardLine", "t2")[0].invoke_accessible_default_action();
    assert_eq!(ui.global::<Board>().get_rows().row_count(), 4, "still unfolded, nothing else");
    crate::actions::board::with(|st| assert!(!st.open.contains(&id(2))));
}

/// A wheel scroll of `dy` over `e`.
#[cfg(feature = "live-preview")]
fn wheel(ui: &AppWindow, e: &i_slint_backend_testing::ElementHandle, dy: f32) {
    let p = e.absolute_position();
    let at = slint::LogicalPosition::new(p.x + 20.0, p.y + 5.0);
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position: at });
    ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled { position: at, delta_x: 0.0, delta_y: dy });
}

/// Another board starts at the top; a shrunk table never leaves the
/// band below its last row.
#[cfg(feature = "live-preview")]
#[test]
fn the_scroll_resets_per_board_and_clamps_when_rows_shrink() {
    let many = |b: u32, base: u32| (1..=80).map(move |n| story(base + n, &id(b), &format!("s{b}-{n:02}"), vec![]));
    let v = fold(vec![
        vec![board(10, "a", "execution"), board(20, "b", "execution")],
        many(10, 100).chain(many(20, 300)).collect(),
    ]);
    let (ui, _shown) = board_window(&v);
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "a")[0]);
    let first = of(&ui, "BoardLine", "s10-01");
    assert_eq!(first.len(), 1, "at the top");
    wheel(&ui, &first[0], -20000.0);
    assert!(of(&ui, "BoardLine", "s10-01").is_empty(), "scrolled down");
    click(&ui, &of(&ui, "BoardRow", "b")[0]);
    assert_eq!(of(&ui, "BoardLine", "s20-01").len(), 1, "the other board starts at the top");
    let live = of(&ui, "BoardLine", "s20-02");
    wheel(&ui, &live[0], -20000.0);
    assert!(of(&ui, "BoardLine", "s20-01").is_empty(), "scrolled down");
    ui.global::<Board>().invoke_toggle(format!("g:{}:0", id(20)).into());
    assert_eq!(ui.global::<Board>().get_rows().row_count(), 1);
    // the Flickable clamps its viewport on the next frame
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(16));
    assert_eq!(of(&ui, "BoardLine", "In progress (80)").len(), 1, "the band clamps onto the rows left");
}

/// One seat `a` of an `a`/`b` republic with the board, against a real
/// engine: `rule_m` of two, `applied` committed before it opens.
struct Node {
    w: WalletHandle,
    ui: AppWindow,
    last: Arc<Mutex<Option<SessionSettings>>>,
    chat_ui: Arc<Mutex<ChatUiState>>,
}

impl Node {
    fn open(root: &std::path::Path, rt: &tokio::runtime::Runtime, rule_m: u8, applied: &[(Surface, serde_json::Value)], log: &[molt_core::WorkspaceEvent]) -> Node {
        Node::open_seats(root, rt, &["a", "b"], rule_m, applied, log)
    }

    /// [`Node::open`] for another roster.
    fn open_seats(root: &std::path::Path, rt: &tokio::runtime::Runtime, seats: &[&str], rule_m: u8, applied: &[(Surface, serde_json::Value)], log: &[molt_core::WorkspaceEvent]) -> Node {
        i_slint_backend_testing::init_no_event_loop();
        let (mut ws, now) = chain_workspace_applied(root, rule_m, seats, false, &["quests"], applied);
        for (seq, body) in (2u64..).zip(log.iter().cloned()) {
            ws.append(&molt_core::EventEnvelope { prev_seq: seq - 1, seq, ts: now, by: "b".to_string(), body })
                .expect("append");
        }
        ws.sync().expect("sync");
        drop(ws);
        Node::start(root, rt)
    }

    /// A fresh engine and window on the workspace already in `root`.
    fn start(root: &std::path::Path, rt: &tokio::runtime::Runtime) -> Node {
        let (w, _) = node_with_chat(root);
        let ui = AppWindow::new().expect("headless window");
        apply_strings(&ui, 0);
        crate::actions::board::with(|st| *st = crate::board::BoardUi::default());
        crate::actions::board::pump();
        crate::actions::board::wire(&ui);
        let node = Node { w, ui, last: Arc::new(Mutex::new(None)), chat_ui: Arc::new(Mutex::new(ChatUiState::default())) };
        crate::actions::board::wire_draft(&node.ui, &node.ctx(rt));
        rt.block_on(async {
            let id = molt_storage::scan_workspaces(root).first().map(|e| e.info().id).expect("on disk");
            node.w.execute(Command::OpenWorkspace { id }).await.expect("opens");
        });
        node.mirror(rt);
        node
    }

    fn mirror(&self, rt: &tokio::runtime::Runtime) {
        rt.block_on(mirror(&self.w, &self.ui, &self.last, &self.chat_ui));
    }

    fn head_hash(&self, rt: &tokio::runtime::Runtime) -> String {
        match rt.block_on(self.w.execute(Command::Status)) {
            Ok(Reply::Status(s)) => s.chain_sync.head_hash,
            other => panic!("status: {other:?}"),
        }
    }

    fn ctx(&self, rt: &tokio::runtime::Runtime) -> Ctx {
        Ctx { rt: rt.handle().clone(), wallet: self.w.clone(), weak: self.ui.as_weak(), last_settings: self.last.clone(), chat_ui: self.chat_ui.clone() }
    }

    fn story_row(&self, title: &str) -> crate::BoardTableRow {
        self.ui.global::<Board>().get_rows().iter().find(|r| r.label == title).expect(title)
    }

    fn nav(&self) -> Vec<String> {
        self.ui.global::<Board>().get_nav().iter().map(|r| r.label.to_string()).collect()
    }

    /// Run the landings the engine round trips post, until `done` holds.
    fn until(&self, what: &str, done: impl Fn(&Node) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            crate::actions::board::pump();
            if done(self) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Wait until the chain head moves past `before`, then mirror.
    fn await_head_past(&self, rt: &tokio::runtime::Runtime, before: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while self.head_hash(rt) == before {
            assert!(std::time::Instant::now() < deadline, "the package never sealed");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        self.mirror(rt);
    }

    fn stored_draft(&self, rt: &tokio::runtime::Runtime) -> String {
        rt.block_on(crate::actions::board::load_draft(&self.w)).0
    }

    /// The editor, opened as the window opens it, given a title, saved.
    fn add(&self, kind: &str, target: &str, title: &str) {
        let g = self.ui.global::<Board>();
        g.invoke_open_new(kind.into(), target.into());
        assert_eq!(g.get_ed_kind().as_str(), kind);
        g.set_ed_title(title.into());
        g.invoke_form_edited();
        assert!(g.get_ed_ok());
        g.invoke_save_edit();
        g.set_ed_kind("".into());
    }

    fn marked(&self, title: &str) -> i32 {
        self.ui.global::<Board>().get_rows().iter().find(|r| r.label == title).map_or(-1, |r| r.mark)
    }
}

/// The id the draft's first act names.
fn first_staged() -> String {
    crate::actions::board::with(|st| st.draft[0]["id"].as_str().expect("an id").to_string())
}

/// (a) A package proposed and approved through the engine shows in the
/// nav and in its board's table.
#[test]
fn a_voted_package_reaches_the_nav_and_the_table() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[], &[]);
    assert_eq!(node.nav(), ["Planning", "General"]);
    let before = node.head_hash(&rt);
    let payload = json!({"op": "board_ops", "summary": "launch", "base_rev": 0, "acts": [
        {"act": "board_add", "ref": "l", "title": "launch", "state": "execution"},
        {"act": "story_add", "board": "@l", "title": "ship it", "tasks": [{"title": "tag", "human": true}]}
    ]});
    let reply = rt.block_on(node.w.execute(Command::Propose { surface: Surface::Quests, payload })).expect("taken");
    assert!(matches!(reply, Reply::Proposed { .. }), "{reply:?}");
    // 1-of-2: the proposer's own signature seals it; the first seal after
    // an open waits for a head report
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while node.head_hash(&rt) == before {
        assert!(std::time::Instant::now() < deadline, "the package never sealed");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    node.mirror(&rt);
    assert_eq!(node.nav(), ["Planning", "General", "Execution", "launch"]);
    let g = node.ui.global::<Board>();
    let launch = g.get_nav().iter().find(|r| r.label == "launch").expect("launch").id;
    g.invoke_select(launch);
    assert_eq!(g.get_numbers().as_str(), "tasks 0/1 · stories 0/1");
    let rows: Vec<String> = g.get_rows().iter().map(|r| r.label.to_string()).collect();
    assert_eq!(rows, ["In progress (1)", "ship it"]);
}

/// (b) Applied blocks of the old Kanban leave the empty General board.
#[test]
fn applied_kanban_blocks_show_the_empty_general_board() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let kanban = json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
        "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, kanban.clone()), (Surface::Quests, kanban)], &[]);
    assert!(!node.head_hash(&rt).is_empty(), "the chain verified");
    assert_eq!(node.nav(), ["Planning", "General"]);
    let g = node.ui.global::<Board>();
    assert!(g.get_present() && g.get_empty());
    assert_eq!(g.get_rows().row_count(), 0);
}

/// (c) A pending package's card carries the engine's act lines and its
/// would-be-void advisory.
#[test]
fn a_pending_package_card_carries_its_lines_and_the_void_note() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let g = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": g, "title": "kept"}]});
    let pending = molt_core::WorkspaceEvent::Proposed {
        id: ProposalId(7),
        surface: Surface::Quests,
        payload: json!({"op": "board_ops", "summary": "close", "base_rev": 1,
            "acts": [{"act": "story_close", "id": id(9), "verdict": "done"}]}),
    };
    let node = Node::open(tmp.path(), &rt, 2, &[(Surface::Quests, added)], &[pending]);
    let tab = surface_tab(&node.ui, "quests").expect("the surface");
    let card = tab.pending.iter().find(|p| p.id == 7).expect("the pending card");
    let short = molt_core::board_fold::short_id(&id(9));
    assert!(card.notes.starts_with(&format!("close story {short}: done\nwould be void: ")), "{}", card.notes);
    assert!(card.notes_bad);
}

/// S6: the chat opens from a story - the engine names the channel, the
/// chat surface shows it titled by the story, a post lands in it, and the
/// story row then shows a live thread.
#[test]
fn the_chat_opens_from_a_story() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let g = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": g, "title": "ship it"}]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, added)], &[]);
    let ctx = node.ctx(&rt);
    crate::actions::chat::wire(&node.ui, &ctx);
    crate::actions::workspace::wire(&node.ui, &ctx);
    assert_eq!(node.story_row("ship it").chat, 1, "an open story offers its chat");

    let opened = rt.block_on(crate::actions::board::story_chat(&node.w, id(1)));
    crate::actions::board::land_story_chat(&node.ui, opened);
    let key = format!("topic:{}", molt_core::board_view::story_topic(&id(1)));
    assert_eq!(node.ui.get_selected_channel().as_str(), key);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while node.ui.get_selected_surface().as_str() != "chat" {
        assert!(std::time::Instant::now() < deadline, "the chat surface never came up");
        std::thread::sleep(std::time::Duration::from_millis(50));
        node.mirror(&rt);
    }
    assert_eq!(node.ui.get_selected_channel_label().as_str(), "ship it");

    let channel = ChannelRef::Topic { name: molt_core::board_view::story_topic(&id(1)) };
    rt.block_on(node.w.execute(Command::Chat { body: "on it".to_string(), quote: None, channel }))
        .expect("posted");
    node.mirror(&rt);
    let log = surface_tab(&node.ui, "chat").expect("chat").log;
    assert!(log.iter().any(|l| l.text.as_str().contains("on it")), "the post shows in the story channel");
    let row = node.ui.get_chat_channels().iter().find(|c| c.key.as_str() == key).expect("listed");
    assert_eq!((row.label.as_str(), row.icon.as_str()), ("ship it", "📋"));
    assert_eq!(node.ui.get_selected_channel_label().as_str(), "ship it");
    assert_eq!(node.story_row("ship it").chat, 2, "the row shows the live thread");
}

/// A closed story's chat is refused by the engine and surfaces as a toast.
#[test]
fn a_closed_storys_chat_fault_is_told() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let g = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": g, "title": "gone"}]});
    let closed = json!({"op": "board_ops", "summary": "s", "base_rev": 1,
        "acts": [{"act": "story_close", "id": id(1), "verdict": "discarded"}]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, added), (Surface::Quests, closed)], &[]);
    let out = rt.block_on(crate::actions::board::story_chat(&node.w, id(1)));
    assert!(out.is_err(), "{out:?}");
    crate::actions::board::land_story_chat(&node.ui, out);
    assert!(!node.ui.get_toast_text().is_empty(), "the fault is told");
    assert!(!node.ui.get_selected_channel().as_str().contains("story:"), "no channel switch");
}

/// The row's chat button reaches the story-chat callback with its story.
#[cfg(feature = "live-preview")]
#[test]
fn the_story_chat_button_asks_for_its_story() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let a = asked.clone();
    ui.global::<Board>().on_story_chat(move |s| a.borrow_mut().push(s.to_string()));
    let button = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "StoryChatButton")
        .next()
        .expect("the story's chat entry");
    click(&ui, &button);
    assert_eq!(*asked.borrow(), [id(1)]);
}


/// S7: a story with two tasks goes through the draft - staged, marked in
/// the table, dry-run by the engine - into ONE vote. Driven through the
/// window's callbacks and the wired engine half.
#[test]
fn a_story_with_two_tasks_goes_through_the_draft_into_one_vote() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 2, &[], &[]);
    let g = node.ui.global::<Board>();
    let general = molt_core::board_fold::GENERAL_BOARD_ID;
    assert!(!g.get_editing());
    g.invoke_edit();
    node.until("the empty draft's offers", |n| n.ui.global::<Board>().get_can_story());
    assert!(g.get_editing() && !g.get_drafting(), "the draft opens empty");
    node.add("story", general, "one");
    let story = first_staged();
    node.add("task", &story, "a");
    node.add("task", &story, "b");
    assert_eq!(g.get_counts().as_str(), "+3");
    node.until("the story shows, marked", |n| n.marked("one") == crate::board::MARK_ADDED);
    g.invoke_toggle(story.as_str().into());
    assert_eq!((node.marked("a"), node.marked("b")), (crate::board::MARK_ADDED, crate::board::MARK_ADDED));
    assert_eq!(g.get_void().as_str(), "");
    let general_row = g.get_nav().iter().find(|r| r.label == "General").expect("general");
    assert_eq!(general_row.mark, crate::board::MARK_CHANGED, "the nav marks the board it touches");

    g.invoke_propose();
    assert!(g.get_proposing(), "one propose at a time");
    g.invoke_propose();
    node.until("the proposal carries it", |n| !n.ui.global::<Board>().get_drafting());
    assert!(!g.get_proposing() && !g.get_editing());
    node.mirror(&rt);
    let pending = surface_tab(&node.ui, "quests").expect("the surface").pending;
    assert_eq!(pending.row_count(), 1, "one vote, the second click sent nothing");
    let card = pending.row_data(0).expect("the card");
    assert_eq!(card.notes.lines().count(), 3, "{}", card.notes);
    assert!(card.notes.lines().next().is_some_and(|l| l.contains("add story") && l.contains("one")), "{}", card.notes);
    node.until("the stored draft is cleared", |n| n.stored_draft(&rt).is_empty());
}

/// S7: the draft is stored as it changes and comes back after a restart,
/// asked for by the window itself when it enters the workspace.
#[test]
fn the_draft_survives_a_restart() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[], &[]);
    node.add("story", molt_core::board_fold::GENERAL_BOARD_ID, "one");
    let story = first_staged();
    node.add("task", &story, "a");
    node.until("the draft is stored", |n| n.stored_draft(&rt).contains("task_add"));
    rt.block_on(node.w.execute(Command::CloseWorkspace)).expect("closes");
    drop(node);

    let again = Node::start(tmp.path(), &rt);
    let g = again.ui.global::<Board>();
    again.until("the stored draft is back", |n| n.ui.global::<Board>().get_drafting());
    assert!(g.get_editing());
    assert_eq!(g.get_counts().as_str(), "+2");
    again.until("its story shows, marked", |n| n.marked("one") == crate::board::MARK_ADDED);
    assert_eq!(crate::actions::board::with(|st| st.draft[0]["id"].clone()), serde_json::Value::from(story));
}

/// S7: a package accepted meanwhile voids the draft, and the board says
/// so before it is proposed.
#[test]
fn a_draft_voided_by_another_package_says_so() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let general = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": general, "title": "one"}]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, added)], &[]);
    let g = node.ui.global::<Board>();
    g.invoke_edit();
    node.add("task", &id(1), "a");
    node.until("the task shows", |n| {
        let g = n.ui.global::<Board>();
        g.invoke_toggle(id(1).into());
        let shown = n.marked("a") == crate::board::MARK_ADDED;
        if !shown {
            g.invoke_toggle(id(1).into());
        }
        shown
    });
    assert_eq!(g.get_void().as_str(), "", "it applies");

    let before = node.head_hash(&rt);
    let theirs = json!({"op": "board_ops", "summary": "drop", "base_rev": 1,
        "acts": [{"act": "story_remove", "id": id(1)}]});
    rt.block_on(node.w.execute(Command::Propose { surface: Surface::Quests, payload: theirs })).expect("taken");
    node.await_head_past(&rt, &before);
    node.until("the draft says it would be void", |n| n.ui.global::<Board>().get_void().starts_with("would be void: "));
    assert!(g.get_drafting(), "the draft stays to be undone or discarded: Undo and Discard stand");
    assert!(!g.get_rows().iter().any(|r| r.label == "one"), "the board as it now stands");
    assert!(!g.get_can_story() && !g.get_can_edit(), "nothing is offered behind the act that faults");
}

/// Round 2: an existing story edited in the draft shows `~` and its new
/// title; undo restores it.
#[test]
fn an_edited_story_is_marked_and_undo_restores_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let general = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": general, "title": "one"}]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, added)], &[]);
    let g = node.ui.global::<Board>();
    g.invoke_edit();
    node.until("the offers", |n| n.ui.global::<Board>().get_rows().iter().any(|r| r.label == "one" && r.can_edit));
    g.invoke_open_edit(id(1).into());
    assert_eq!((g.get_ed_kind().as_str(), g.get_ed_title().as_str(), g.get_ed_new()), ("story", "one", false));
    g.set_ed_title("two".into());
    g.set_ed_a("it ships".into());
    g.invoke_form_edited();
    g.invoke_save_edit();
    node.until("the new title, marked", |n| n.marked("two") == crate::board::MARK_CHANGED);
    let staged = crate::actions::board::with(|st| st.draft.clone());
    assert_eq!(staged, [json!({"act": "story_set", "id": id(1), "fields": {"title": "two", "acceptance": "it ships"}})]);
    g.invoke_undo();
    assert_eq!(node.marked("one"), 0, "undo restores");
}

/// The AppButtons labelled `label`.
#[cfg(feature = "live-preview")]
fn buttons(ui: &AppWindow, label: &str) -> Vec<i_slint_backend_testing::ElementHandle> {
    i_slint_backend_testing::ElementHandle::find_by_element_id(ui, "AppButton::abtn-label")
        .filter(|e| e.accessible_label().is_some_and(|l| l == label))
        .collect()
}

/// The draft's controls show only in the draft.
#[cfg(feature = "live-preview")]
#[test]
fn the_draft_controls_show_only_in_the_draft() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    assert_eq!(buttons(&ui, "Edit").len(), 1);
    assert!(buttons(&ui, "Propose").is_empty(), "no draft, no propose");
    assert!(of(&ui, "BoardMenuButton", "More").is_empty());
    click(&ui, &buttons(&ui, "Edit")[0]);
    let (gen, rev, _) = crate::actions::board::wanted().expect("editing asks for the offers");
    let st = crate::tests::board::state_of(&view_packages());
    let d = molt_core::board_fold::board_dry_run(&st, None).expect("empty");
    let p = crate::board::Preview { view: molt_core::board_view::board_view_of(&d.state), offers: d.offers, ..Default::default() };
    crate::actions::board::land_preview(&ui, gen, rev, Ok(p));
    for b in ["Undo", "Discard", "Propose", "New story"] {
        assert_eq!(buttons(&ui, b).len(), 1, "{b}");
    }
    assert_eq!(of(&ui, "BoardMenuButton", "More").len(), 2, "the board and s1 offer their acts");
    assert_eq!(buttons(&ui, "New wait story").len(), 1);
    assert_eq!(of(&ui, "BoardPlusRow", "New board").len(), 1);
    click(&ui, &buttons(&ui, "Discard")[0]);
    assert!(buttons(&ui, "Propose").is_empty(), "an empty draft just closes");
}

/// A pending package of seat b's, canonical: story 70 with task 71 on the
/// General board.
fn theirs() -> serde_json::Value {
    let g = molt_core::board_fold::GENERAL_BOARD_ID;
    json!({"op": "board_ops", "summary": "theirs", "base_rev": 0, "acts": [
        {"act": "story_add", "board": g, "id": id(70), "tasks": [{"id": id(71), "title": "tt"}], "title": "theirs"}
    ]})
}

/// S8: two versions - b's on the table, this seat takes it over and
/// proposes the next one, which names the first; one vote applies it.
#[test]
fn two_versions_the_second_names_the_first_and_one_vote_applies_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 1, &[], &[first]);
    let tab = surface_tab(&node.ui, "quests").expect("the surface");
    assert!(tab.pending.iter().any(|p| p.id == 7 && p.board_op), "the card opens on the board");
    let g = node.ui.global::<Board>();
    g.invoke_show_proposal(7);
    assert_eq!(g.get_viewing(), 7);
    assert!(!g.get_editing(), "a proposal is read, not edited");
    node.until("the proposal shows, marked", |n| n.marked("theirs") == crate::board::MARK_ADDED);
    g.invoke_take_over(false);
    assert_eq!(g.get_viewing(), 0);
    assert!(g.get_drafting());
    assert_eq!(g.get_replaces().as_str(), "replaces #7");
    let before = node.head_hash(&rt);
    g.invoke_propose();
    node.await_head_past(&rt, &before);
    node.until("the second version is in", |n| !n.ui.global::<Board>().get_drafting());
    node.mirror(&rt);
    assert!(g.get_rows().iter().any(|r| r.label == "theirs"), "one vote applied the second");
    let tab = surface_tab(&node.ui, "quests").expect("the surface");
    let still = tab.pending.iter().find(|p| p.id == 7).expect("the first stays on the table");
    assert!(still.notes.contains("would be void: "), "{}", still.notes);
    let applied = tab.accepted.iter().find(|p| p.id != 7).expect("the second, applied");
    assert!(applied.notes.lines().next().is_some_and(|l| l == "replaces #7"), "{}", applied.notes);
}

/// S9: a problem mark puts the red dot on the board's nav row and head.
#[test]
fn the_red_dot_appears_with_a_problem_mark() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let g0 = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": g0, "title": "one", "tasks": [{"id": id(2), "title": "t"}]}]});
    let marked = molt_core::WorkspaceEvent::TaskMarked { task: id(2), mark: molt_core::board_marks::Mark::Problem, n: 1 };
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, added)], &[marked]);
    let g = node.ui.global::<Board>();
    let general = g.get_nav().iter().find(|r| r.label == "General").expect("general");
    assert!(general.problem, "the red dot on the nav row");
    assert!(g.get_problem(), "and in the head");
    g.invoke_toggle(id(1).into());
    let t = g.get_rows().iter().find(|r| r.label == "t").expect("the task");
    assert_eq!(t.marks.as_str(), "⚠️ b");
}

/// S9: a mark click reaches the engine; its refusal is told as it says it.
#[test]
fn a_mark_click_reaches_the_engine_and_its_refusal_is_told() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let g0 = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": g0, "title": "one", "tasks": [{"id": id(2), "title": "t"}]}]});
    let node = Node::open(tmp.path(), &rt, 1, &[(Surface::Quests, added)], &[]);
    let g = node.ui.global::<Board>();
    g.invoke_toggle(id(1).into());
    assert!(g.get_rows().iter().find(|r| r.label == "t").expect("the task").markable);
    g.invoke_mark_task(id(2).into(), "working".into());
    node.until("the refusal is told", |n| !n.ui.get_toast_text().is_empty());
    assert_eq!(node.ui.get_toast_text().as_str(), "marks need every seat on this build");
}

/// Left over from S7: a workspace switch stores the draft before it goes,
/// even when no per-change save has reached the engine yet.
#[test]
fn a_workspace_switch_stores_the_draft_first() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let node = Node::open(tmp.path(), &rt, 1, &[], &[]);
    crate::actions::workspace::wire(&node.ui, &node.ctx(&rt));
    // the per-change saves are held back: only the switch may store it
    node.ui.global::<Board>().on_draft_save(|_| {});
    node.add("story", molt_core::board_fold::GENERAL_BOARD_ID, "one");
    let active = || match rt.block_on(node.w.execute(Command::ReadSession)) {
        Ok(Reply::Session(s)) => s.active_workspace,
        other => panic!("session: {other:?}"),
    };
    let id = active();
    node.ui.invoke_close_workspace();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !active().is_empty() {
        assert!(std::time::Instant::now() < deadline, "the workspace never closed");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    rt.block_on(node.w.execute(Command::OpenWorkspace { id })).expect("reopens");
    assert!(node.stored_draft(&rt).contains("story_add"), "the switch stored the draft first");
}

/// S9: a set filter that leaves nothing says so and offers to clear it.
#[cfg(feature = "live-preview")]
#[test]
fn the_filter_shows_nothing_matches_with_the_clear_action() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    let g = ui.global::<Board>();
    assert!(!g.get_nothing() && buttons(&ui, "Clear filter").is_empty());
    g.invoke_set_filter(2);
    assert!(g.get_nothing(), "no task carries a problem mark");
    assert_eq!(g.get_filter(), 2, "the set filter stays visible");
    click(&ui, &buttons(&ui, "Clear filter")[0]);
    assert_eq!(g.get_filter(), 0);
    assert!(!g.get_nothing());
    assert_eq!(of(&ui, "BoardLine", "s1").len(), 1);
}

/// S9: one board shows no management view; two do.
#[cfg(feature = "live-preview")]
#[test]
fn one_board_shows_no_management_view() {
    let (ui, _shown) = board_window(&fold(vec![]));
    rail_settled();
    assert!(!ui.global::<Board>().get_can_manage());
    assert!(of(&ui, "BoardPlusRow", "Manage boards").is_empty());
    let wire = serde_json::to_value(view()).expect("serialize");
    crate::actions::board::show(&ui, "w", 0, Some(crate::board::parse_view(Some(&wire))));
    assert_eq!(of(&ui, "BoardPlusRow", "Manage boards").len(), 1);
    click(&ui, &of(&ui, "BoardPlusRow", "Manage boards")[0]);
    assert!(ui.global::<Board>().get_managing());
    assert!(of(&ui, "BoardManageLine", "next").len() == 1, "the boards, with what they wait for");
}

/// S9: with no board in planning the group shows the placeholder, and its
/// click stages a `board_add`.
#[cfg(feature = "live-preview")]
#[test]
fn the_planning_placeholder_stages_a_new_board() {
    let g0 = molt_core::board_fold::GENERAL_BOARD_ID;
    let v = fold(vec![vec![board(10, "run", "execution"), json!({"act": "board_set", "id": g0, "fields": {"state": "execution"}})]]);
    let (ui, _shown) = board_window(&v);
    rail_settled();
    let placeholder = of(&ui, "BoardPlusRow", "Plan a new board");
    assert_eq!(placeholder.len(), 1, "the planning group is never empty");
    click(&ui, &placeholder[0]);
    let g = ui.global::<Board>();
    assert_eq!(g.get_ed_kind().as_str(), "board");
    g.set_ed_title("next".into());
    g.invoke_form_edited();
    g.invoke_save_edit();
    let act = crate::actions::board::with(|st| st.draft.first().cloned()).expect("staged");
    assert_eq!(act["act"], json!("board_add"));
    assert_eq!(act["title"], json!("next"));
}

/// Review 5: a stored draft this build cannot read is never overwritten by
/// a switch; an empty or loaded one is the draft a switch may store.
#[test]
fn an_unreadable_stored_draft_is_never_overwritten_by_a_switch() {
    let (ui, _shown) = board_window(&view());
    assert!(!crate::actions::board::flush_due(), "nothing read yet");
    crate::actions::board::land_draft(&ui, "w", r#"{"v":2,"acts":[{"act":"x"}]}"#);
    assert!(!crate::actions::board::flush_due(), "a newer build's draft stays");
    crate::actions::board::land_draft(&ui, "w", "{not json");
    assert!(!crate::actions::board::flush_due());
    crate::actions::board::land_draft(&ui, "w", "");
    assert!(crate::actions::board::flush_due(), "no stored draft: the switch may store");
}

/// Review 1: the filter select follows the state both ways: cleared by the
/// button, it reads "Everything" again.
#[cfg(feature = "live-preview")]
#[test]
fn the_filter_select_reads_everything_after_a_clear() {
    let (ui, _shown) = board_window(&view());
    rail_settled();
    click(&ui, &of(&ui, "BoardRow", "run")[0]);
    let shown = |label: &str| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, label)
            .filter(|e| e.size().width > 0.0)
            .count()
    };
    let select = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&ui, "AppDropdown").next().expect("the select");
    click(&ui, &select);
    // the testing backend draws popups in one corner: the option is chosen
    // through its accessible action, which runs the click's own code
    let pick = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Problem")
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::ListItem))
        .expect("the option");
    pick.invoke_accessible_default_action();
    assert_eq!(ui.global::<Board>().get_filter(), 2);
    click(&ui, &buttons(&ui, "Clear filter")[0]);
    assert_eq!(ui.global::<Board>().get_filter(), 0);
    assert_eq!(shown("Problem"), 0, "the select no longer reads Problem");
    assert!(shown("Everything") >= 1);
}

/// Review 4: the proposal bar greys Approve and Decline where the card does.
#[test]
fn the_proposal_bar_greys_a_vote_already_cast() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 2, &[], &[first]);
    let g = node.ui.global::<Board>();
    g.invoke_show_proposal(7);
    assert_eq!(g.get_view_my_vote(), 0);
    rt.block_on(node.w.execute(Command::Approve { proposal: ProposalId(7), note: None })).expect("approved");
    node.mirror(&rt);
    assert_eq!(g.get_viewing(), 7, "still pending at 2 of 2");
    assert_eq!(g.get_view_my_vote(), 1, "Approve greys like the card's");
}

/// Review 10: the card's "On the board" opens the package on the board.
#[cfg(feature = "live-preview")]
#[test]
fn the_cards_button_opens_the_package_on_the_board() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 2, &[], &[first]);
    let ui = &node.ui;
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("proposals".into());
    let _shown = show_headless(ui);
    rail_settled();
    let went = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let w = went.clone();
    ui.on_select_view(move |s, v| w.borrow_mut().push(format!("{s}/{v}")));
    let on = buttons(ui, "On the board");
    assert_eq!(on.len(), 1, "the pending board card offers it");
    click(ui, &on[0]);
    assert_eq!(ui.global::<Board>().get_viewing(), 7);
    assert_eq!(*went.borrow(), ["quests/board"]);
}

/// Review 10: taking over asks before a staged draft goes; cancel keeps it,
/// confirm replaces it.
#[cfg(feature = "live-preview")]
#[test]
fn taking_over_a_staged_draft_asks_first() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let first = molt_core::WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: theirs() };
    let node = Node::open(tmp.path(), &rt, 2, &[], &[first]);
    let ui = &node.ui;
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("board".into());
    let _shown = show_headless(ui);
    rail_settled();
    node.add("story", molt_core::board_fold::GENERAL_BOARD_ID, "mine");
    let g = ui.global::<Board>();
    g.invoke_show_proposal(7);
    let modal = || i_slint_backend_testing::ElementHandle::find_by_element_type_name(ui, "ConfirmModal").count();
    click(ui, &buttons(ui, "Take over and continue")[0]);
    assert_eq!(modal(), 1, "a staged draft: it asks");
    click(ui, &buttons(ui, "Cancel")[0]);
    assert_eq!(modal(), 0);
    assert_eq!(crate::actions::board::with(|st| st.draft.len()), 1, "cancel keeps the draft");
    assert_eq!(g.get_viewing(), 7);
    click(ui, &buttons(ui, "Take over and continue")[0]);
    let confirm = buttons(ui, "Take over and continue");
    assert_eq!(confirm.len(), 2, "the bar's and the modal's");
    let in_modal = confirm.into_iter().max_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y)).expect("the modal's");
    click(ui, &in_modal);
    assert_eq!(modal(), 0);
    assert_eq!(g.get_viewing(), 0);
    assert_eq!(crate::actions::board::with(|st| (st.draft.len(), st.replaces)), (1, Some(7)), "the proposal's act, naming it");
    assert_eq!(crate::actions::board::with(|st| st.draft[0]["id"].clone()), json!(id(70)));
}

/// Review 10: a mark set from the menu reaches the engine and shows on the row.
#[cfg(feature = "live-preview")]
#[test]
fn a_mark_from_the_menu_shows_on_the_row() {
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let g0 = molt_core::board_fold::GENERAL_BOARD_ID;
    let added = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "story_add", "id": id(1), "board": g0, "title": "one", "tasks": [{"id": id(2), "title": "t"}]}]});
    // one seat: every other seat announced marks, so the engine takes one
    let node = Node::open_seats(tmp.path(), &rt, &["a"], 1, &[(Surface::Quests, added)], &[]);
    let ui = &node.ui;
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    ui.set_screen(AppScreen::Main);
    ui.set_selected_surface("quests".into());
    ui.set_selected_view("board".into());
    let _shown = show_headless(ui);
    rail_settled();
    ui.global::<Board>().invoke_toggle(id(1).into());
    let mark = of(ui, "BoardMenuButton", "Mark");
    assert_eq!(mark.len(), 1, "the task offers a mark");
    mark[0].invoke_accessible_default_action();
    let working = of(ui, "BoardMenuItem", "▶️ I am on it");
    assert_eq!(working.len(), 1, "the menu is open");
    working[0].invoke_accessible_default_action();
    node.until("the mark shows on the row", |n| {
        n.mirror(&rt);
        assert_eq!(n.ui.get_toast_text().as_str(), "", "no refusal");
        n.ui.global::<Board>().get_rows().iter().any(|r| r.label == "t" && r.my_mark == 1 && r.marks == "▶️ a")
    });
}
