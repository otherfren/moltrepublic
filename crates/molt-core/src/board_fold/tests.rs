use super::*;
use serde_json::json;

/// Distinct short ids: the number leads, so `short_id` tells them apart.
pub(crate) fn id(n: u32) -> String {
    format!("{n:08x}{:024}", 0)
}

fn g() -> String {
    GENERAL_BOARD_ID.to_string()
}

pub(crate) fn seats() -> BTreeSet<String> {
    ["a", "b"].into_iter().map(String::from).collect()
}

pub(crate) fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

fn with(mut v: Value, extra: Value) -> Value {
    if let (Some(m), Some(e)) = (v.as_object_mut(), extra.as_object()) {
        for (k, x) in e {
            m.insert(k.clone(), x.clone());
        }
    }
    v
}

fn board_add(n: u32, state: &str) -> Value {
    json!({"act": "board_add", "id": id(n), "title": "a", "state": state})
}

fn story_add(n: u32, board: &str) -> Value {
    json!({"act": "story_add", "id": id(n), "board": board, "title": "a"})
}

fn wait_add(n: u32, board: &str, at: &str) -> Value {
    json!({"act": "wait_add", "id": id(n), "board": board, "title": "a", "at": at})
}

fn task_add(n: u32, story: u32) -> Value {
    json!({"act": "task_add", "id": id(n), "story": id(story), "title": "a"})
}

fn board_set(board: &str, fields: Value) -> Value {
    json!({"act": "board_set", "id": board, "fields": fields})
}

fn board_state(board: &str, state: &str) -> Value {
    board_set(board, json!({"state": state}))
}

fn story_set(n: u32, fields: Value) -> Value {
    json!({"act": "story_set", "id": id(n), "fields": fields})
}

fn task_set(n: u32, fields: Value) -> Value {
    json!({"act": "task_set", "id": id(n), "fields": fields})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "story_close", "id": id(n), "verdict": verdict})
}

fn mv(n: u32, board: &str) -> Value {
    json!({"act": "story_move", "id": id(n), "board": board})
}

fn rm(act: &str, which: &str) -> Value {
    json!({"act": act, "id": which})
}

fn ids(list: &[u32]) -> Value {
    Value::Array(list.iter().map(|n| Value::from(id(*n))).collect())
}

fn step(s: &mut BoardsState, acts: Vec<Value>) -> FoldStep {
    board_fold_one(s, &pkg(acts), &seats())
}

fn applied(s: &mut BoardsState, acts: Vec<Value>) {
    let st = step(s, acts);
    assert_eq!(st, FoldStep::Applied);
}

fn body(s: &BoardsState) -> String {
    let mut v = s.to_json();
    v.as_object_mut().expect("obj").remove("rev");
    serde_json::to_string(&v).expect("json")
}

fn void(s: &mut BoardsState, acts: Vec<Value>) -> String {
    let before = s.clone();
    match step(s, acts) {
        FoldStep::Void(r) => {
            assert_eq!(s.rev, before.rev + 1, "a void package still counts");
            assert_eq!(body(s), body(&before), "a void package changes nothing");
            r.0
        }
        other => panic!("expected void, got {other:?}"),
    }
}

fn status(s: &BoardsState, n: u32) -> StoryStatus {
    derive(s).stories.get(&id(n)).expect("story").status
}

/// General board in execution plus board 1 in planning; story 10 on the
/// general board.
fn two_boards() -> BoardsState {
    let mut s = BoardsState::default();
    applied(
        &mut s,
        vec![
            board_add(1, "planning"),
            board_state(&g(), "execution"),
            story_add(10, &g()),
        ],
    );
    s
}

#[test]
fn the_empty_state_holds_the_general_board_in_planning() {
    let s = BoardsState::default();
    assert_eq!(s.rev, 0);
    assert_eq!(s.boards.len(), 1);
    let b = s.boards.get(GENERAL_BOARD_ID).expect("general board");
    assert_eq!(b.state, Phase::Planning);
    assert_eq!(b.title, "");
    assert_eq!(GENERAL_BOARD_ID, "0".repeat(32));
    assert_eq!(
        serde_json::to_string(&s.to_json()).expect("json"),
        r#"{"boards":{"00000000000000000000000000000000":{"state":"planning","title":""}},"rev":0,"stories":{},"tasks":{}}"#
    );
    assert_eq!(board_fold(&[], &seats()), s);
}

#[test]
fn a_kanban_entry_and_any_other_op_are_skipped_without_a_rev() {
    let mut s = two_boards();
    let before = s.clone();
    let kanban = json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
        "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]});
    assert_eq!(board_fold_one(&mut s, &kanban, &seats()), FoldStep::Skipped);
    assert_eq!(
        board_fold_one(&mut s, &json!({"op": "wiki_patch"}), &seats()),
        FoldStep::Skipped
    );
    assert_eq!(s, before);
    // a board_ops package that is not canonical is void, deterministically
    let r = void(
        &mut s,
        vec![json!({"act": "board_add", "ref": "x", "title": "a", "state": "planning"})],
    );
    assert!(r.contains("id missing"), "{r}");
}

#[test]
fn fold_is_deterministic_one_by_one_all_at_once_and_from_a_cached_prefix() {
    let h = vec![
        pkg(vec![board_add(1, "execution"), story_add(10, &id(1))]),
        json!({"op": "kanban_ops", "summary": "s", "base_rev": 0, "ops": []}),
        pkg(vec![close(99, "done")]),
        pkg(vec![close(10, "done"), board_state(&id(1), "finished")]),
    ];
    let all = board_fold(&h, &seats());
    let mut one = BoardsState::default();
    for p in &h {
        board_fold_one(&mut one, p, &seats());
    }
    assert_eq!(one, all);
    for cut in 0..=h.len() {
        let mut cached = board_fold(&h[..cut], &seats());
        board_fold_onto(&mut cached, &h[cut..], &seats());
        assert_eq!(cached, all, "prefix {cut}");
    }
    assert_eq!(all.rev, 3, "two applied, one void, the kanban entry skipped");
    assert_eq!(all.boards[&id(1)].state, Phase::Finished);
}

#[test]
fn unknown_and_duplicate_ids_void() {
    let mut s = two_boards();
    let r = void(&mut s, vec![story_set(99, json!({"title": "x"}))]);
    assert!(r.contains("unknown story"), "{r}");
    let r = void(&mut s, vec![task_add(20, 99)]);
    assert!(r.contains("unknown story"), "{r}");
    let r = void(&mut s, vec![story_add(11, &id(99))]);
    assert!(r.contains("unknown board"), "{r}");
    let r = void(&mut s, vec![board_state(&id(99), "execution")]);
    assert!(r.contains("unknown board"), "{r}");
    let r = void(&mut s, vec![task_set(99, json!({"title": "x"}))]);
    assert!(r.contains("unknown task"), "{r}");
    let r = void(&mut s, vec![rm("task_remove", &id(99))]);
    assert!(r.contains("unknown task"), "{r}");
    let r = void(&mut s, vec![rm("story_remove", &id(99))]);
    assert!(r.contains("unknown story"), "{r}");
    let r = void(&mut s, vec![rm("board_remove", &id(99))]);
    assert!(r.contains("unknown board"), "{r}");
    let r = void(&mut s, vec![close(99, "done")]);
    assert!(r.contains("unknown story"), "{r}");
    let r = void(&mut s, vec![mv(99, &g())]);
    assert!(r.contains("unknown story"), "{r}");
    let r = void(
        &mut s,
        vec![with(story_add(11, &g()), json!({"waits_for": ids(&[99])}))],
    );
    assert!(r.contains("unknown story"), "{r}");
    let r = void(
        &mut s,
        vec![board_set(&id(1), json!({"waits_for": ids(&[99])}))],
    );
    assert!(r.contains("unknown board"), "{r}");
    // a story id is not a board
    let r = void(&mut s, vec![story_add(11, &id(10))]);
    assert!(r.contains("unknown board"), "{r}");
    // duplicates: against the state, inside the package, across kinds
    let r = void(&mut s, vec![story_add(10, &g())]);
    assert!(r.contains("already exists"), "{r}");
    let r = void(&mut s, vec![story_add(11, &g()), story_add(11, &g())]);
    assert!(r.contains("already exists"), "{r}");
    let r = void(&mut s, vec![board_add(10, "planning")]);
    assert!(r.contains("already exists"), "{r}");
    let r = void(
        &mut s,
        vec![with(
            story_add(11, &g()),
            json!({"tasks": [{"id": id(20), "title": "a"}, {"id": id(20), "title": "b"}]}),
        )],
    );
    assert!(r.contains("already exists"), "{r}");
}

#[test]
fn a_closed_target_voids_every_act_but_a_removal() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![
            board_add(2, "execution"),
            story_add(11, &g()),
            story_add(12, &g()),
            task_add(20, 11),
            task_add(21, 12),
            close(11, "done"),
            close(12, "discarded"),
            board_state(&id(2), "finished"),
        ],
    );
    let fin = id(2);
    for act in [
        story_add(13, &fin),
        wait_add(13, &fin, "2026-12-01T00:00"),
        board_set(&fin, json!({"title": "x"})),
        board_state(&fin, "execution"),
    ] {
        let r = void(&mut s, vec![act.clone()]);
        assert!(r.contains("board finished"), "{act}: {r}");
    }
    let r = void(&mut s, vec![mv(10, &fin)]);
    assert!(r.contains("board finished"), "{r}");
    for (n, t) in [(11, 20), (12, 21)] {
        for act in [
            task_add(22, n),
            task_set(t, json!({"title": "x"})),
            story_set(n, json!({"title": "x"})),
            close(n, "done"),
            close(n, "discarded"),
            rm("task_remove", &id(t)),
        ] {
            let r = void(&mut s, vec![act.clone()]);
            assert!(r.contains("story closed"), "{act}: {r}");
        }
    }
    // a done story never moves
    let r = void(&mut s, vec![mv(11, &id(1))]);
    assert!(r.contains("story closed"), "{r}");
    // removals apply in that same state
    let mut t = s.clone();
    applied(&mut t, vec![rm("story_remove", &id(12))]);
    assert!(!t.stories.contains_key(&id(12)) && !t.tasks.contains_key(&id(21)));
    applied(&mut s, vec![rm("board_remove", &fin)]);
    assert!(!s.boards.contains_key(&fin));
}

#[test]
fn removal_rules() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![
            story_add(11, &g()),
            story_add(12, &g()),
            task_add(20, 10),
            task_add(21, 11),
            task_add(22, 12),
            close(11, "done"),
            close(12, "discarded"),
        ],
    );
    let r = void(&mut s, vec![rm("story_remove", &id(11))]);
    assert!(r.contains("story done"), "{r}");
    // a task of an open story goes; the story stays
    applied(&mut s, vec![rm("task_remove", &id(20))]);
    assert!(!s.tasks.contains_key(&id(20)));
    assert!(s.stories.contains_key(&id(10)));
    // a discarded story goes with its tasks
    applied(&mut s, vec![rm("story_remove", &id(12))]);
    assert!(!s.stories.contains_key(&id(12)) && !s.tasks.contains_key(&id(22)));
    // an open story goes with its tasks
    applied(&mut s, vec![task_add(23, 10), rm("story_remove", &id(10))]);
    assert!(!s.stories.contains_key(&id(10)) && !s.tasks.contains_key(&id(23)));
    // a board goes with every story, done ones included, and their tasks
    applied(&mut s, vec![rm("board_remove", &g())]);
    assert!(s.stories.is_empty() && s.tasks.is_empty());
    assert_eq!(s.boards.keys().collect::<Vec<_>>(), vec![&id(1)]);
}

#[test]
fn only_a_waiting_story_moves_and_its_links_must_stay_inside_its_board() {
    let mut s = two_boards();
    // story 10 is in progress on the general board (execution)
    assert_eq!(status(&s, 10), StoryStatus::InProgress);
    let r = void(&mut s, vec![mv(10, &id(1))]);
    assert!(r.contains("not waiting"), "{r}");
    applied(
        &mut s,
        vec![
            story_add(11, &g()),
            with(story_add(12, &g()), json!({"waits_for": ids(&[11])})),
            with(story_add(13, &g()), json!({"waits_for": ids(&[12])})),
        ],
    );
    assert_eq!(status(&s, 12), StoryStatus::Waiting);
    // 12 waits for 11 which stays behind
    let r = void(&mut s, vec![mv(12, &id(1))]);
    assert!(r.contains("another board"), "{r}");
    // lifting it is not enough while 13, left behind, waits for 12
    let r = void(
        &mut s,
        vec![mv(12, &id(1)), story_set(12, json!({"waits_for": []}))],
    );
    assert!(r.contains("another board"), "{r}");
    // waiting when the package met it: move-then-lift and lift-then-move both apply
    let mut t = s.clone();
    applied(
        &mut t,
        vec![
            mv(12, &id(1)),
            story_set(12, json!({"waits_for": []})),
            story_set(13, json!({"waits_for": []})),
        ],
    );
    assert_eq!(t.stories[&id(12)].board, id(1));
    applied(
        &mut s,
        vec![
            story_set(12, json!({"waits_for": []})),
            story_set(13, json!({"waits_for": []})),
            mv(12, &id(1)),
        ],
    );
    assert_eq!(s.stories[&id(12)].board, id(1));
    // a story created earlier in the package counts as waiting
    applied(&mut s, vec![story_add(15, &g()), mv(15, &id(1))]);
    assert_eq!(s.stories[&id(15)].board, id(1));
    // a story waiting at package start still moves after its board starts running
    applied(&mut s, vec![story_add(14, &id(1))]);
    applied(
        &mut s,
        vec![board_state(&id(1), "execution"), mv(14, &g())],
    );
}

#[test]
fn an_in_progress_story_cannot_be_made_to_wait_inside_the_package() {
    let mut s = two_boards();
    assert_eq!(status(&s, 10), StoryStatus::InProgress);
    let r = void(
        &mut s,
        vec![
            board_state(&g(), "planning"),
            mv(10, &id(1)),
            board_state(&g(), "execution"),
        ],
    );
    assert!(r.contains("not waiting"), "{r}");
    let r = void(
        &mut s,
        vec![
            story_add(11, &id(1)),
            story_set(10, json!({"waits_for": ids(&[11])})),
            mv(10, &id(1)),
            story_set(10, json!({"waits_for": []})),
        ],
    );
    assert!(r.contains("not waiting"), "{r}");
}

#[test]
fn an_id_removed_in_a_package_is_not_free_again_in_it() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![
            story_add(11, &g()),
            with(story_add(12, &g()), json!({"waits_for": ids(&[11])})),
            task_add(20, 10),
            board_add(2, "planning"),
            board_set(&id(1), json!({"waits_for": ids(&[2])})),
        ],
    );
    let r = void(
        &mut s,
        vec![rm("story_remove", &id(11)), story_add(11, &g())],
    );
    assert!(r.contains("removed in this package"), "{r}");
    let r = void(
        &mut s,
        vec![rm("board_remove", &id(2)), board_add(2, "planning")],
    );
    assert!(r.contains("removed in this package"), "{r}");
    let r = void(&mut s, vec![rm("task_remove", &id(20)), task_add(20, 10)]);
    assert!(r.contains("removed in this package"), "{r}");
    // a task removed with its story counts too
    let r = void(
        &mut s,
        vec![rm("story_remove", &id(10)), story_add(30, &g()), task_add(20, 30)],
    );
    assert!(r.contains("removed in this package"), "{r}");
    // a later package may reuse the id
    applied(&mut s, vec![rm("task_remove", &id(20))]);
    applied(&mut s, vec![task_add(20, 10)]);
    applied(
        &mut s,
        vec![
            story_set(12, json!({"waits_for": []})),
            rm("story_remove", &id(11)),
        ],
    );
    applied(&mut s, vec![story_add(11, &g())]);
}

#[test]
fn a_padded_spelling_folds_to_the_canonical_state() {
    let canonical = pkg(vec![
        board_add(1, "execution"),
        with(
            story_add(10, &id(1)),
            json!({"tasks": [{"id": id(20), "title": "a"}]}),
        ),
        task_add(21, 10),
    ]);
    let padded = json!({
        "acts": [
            {"waits_for": [], "state": "execution", "details": "", "title": "a", "id": id(1), "act": "board_add"},
            {"waits_for": [], "tasks": [{"human": false, "title": "a", "details": "", "id": id(20)}],
             "preconditions": "", "out_of_scope": "", "acceptance": "", "title": "a", "board": id(1),
             "id": id(10), "act": "story_add"},
            {"human": false, "details": "", "title": "a", "story": id(10), "id": id(21), "act": "task_add"},
        ],
        "base_rev": 0, "summary": "s", "op": "board_ops"
    });
    assert!(validate_board_wire(&padded).is_ok());
    let a = board_fold(&[canonical], &seats());
    let b = board_fold(&[padded], &seats());
    assert_eq!(a, b);
    assert_eq!(
        serde_json::to_string(&a.to_json()).expect("json"),
        serde_json::to_string(&b.to_json()).expect("json")
    );
}

#[test]
fn a_board_finishes_only_when_every_story_on_it_is_terminal() {
    let mut s = two_boards();
    let r = void(&mut s, vec![board_state(&g(), "finished")]);
    assert!(r.contains("open story"), "{r}");
    // order inside the package counts
    let r = void(
        &mut s,
        vec![board_state(&g(), "finished"), close(10, "done")],
    );
    assert!(r.contains("open story"), "{r}");
    applied(
        &mut s,
        vec![close(10, "done"), board_state(&g(), "finished")],
    );
    // an empty board finishes
    applied(
        &mut s,
        vec![
            board_state(&id(1), "execution"),
            board_add(2, "execution"),
            board_state(&id(1), "finished"),
        ],
    );
}

#[test]
fn the_general_board_is_ordinary_but_one_open_board_always_exists() {
    let mut s = BoardsState::default();
    let r = void(&mut s, vec![rm("board_remove", &g())]);
    assert!(r.contains("no open board"), "{r}");
    let r = void(
        &mut s,
        vec![board_state(&g(), "execution"), board_state(&g(), "finished")],
    );
    assert!(r.contains("no open board"), "{r}");
    // a finished board does not count as open
    applied(
        &mut s,
        vec![
            board_add(1, "execution"),
            board_state(&id(1), "finished"),
        ],
    );
    let r = void(&mut s, vec![rm("board_remove", &g())]);
    assert!(r.contains("no open board"), "{r}");
    // with a second open board the general board finishes ...
    let mut f = s.clone();
    applied(
        &mut f,
        vec![
            board_add(2, "planning"),
            board_state(&g(), "execution"),
            board_state(&g(), "finished"),
        ],
    );
    assert_eq!(f.boards[&g()].state, Phase::Finished);
    // ... or goes
    applied(&mut s, vec![board_add(2, "planning"), rm("board_remove", &g())]);
    assert!(!s.boards.contains_key(&g()));
    // and the last open board stays
    let r = void(&mut s, vec![rm("board_remove", &id(2))]);
    assert!(r.contains("no open board"), "{r}");
}

#[test]
fn a_blocker_cannot_be_discarded_or_removed_while_something_open_waits() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![
            story_add(11, &g()),
            with(story_add(12, &g()), json!({"waits_for": ids(&[11])})),
        ],
    );
    let r = void(&mut s, vec![close(11, "discarded")]);
    assert!(r.contains("discarded"), "{r}");
    let r = void(&mut s, vec![rm("story_remove", &id(11))]);
    assert!(r.contains("removed"), "{r}");
    // an open story cannot start to wait for a discarded one
    applied(&mut s, vec![story_add(13, &g()), close(13, "discarded")]);
    let r = void(&mut s, vec![story_set(12, json!({"waits_for": ids(&[13])}))]);
    assert!(r.contains("discarded"), "{r}");
    // lifted in the same package: fine, in either order
    let mut t = s.clone();
    applied(
        &mut t,
        vec![close(11, "discarded"), story_set(12, json!({"waits_for": []}))],
    );
    // a terminal dependent no longer waits: its link to a removed story goes
    applied(
        &mut s,
        vec![close(12, "discarded"), rm("story_remove", &id(11))],
    );
    assert!(s.stories[&id(12)].waits_for().is_empty());
    // boards: an open board waiting for a removed open board voids
    applied(&mut s, vec![board_set(&id(1), json!({"waits_for": [g()]}))]);
    let mut t = s.clone();
    applied(&mut t, vec![board_add(2, "planning")]);
    let r = void(&mut t, vec![rm("board_remove", &g())]);
    assert!(r.contains("removed"), "{r}");
    // a finished dependent board drops the link
    applied(
        &mut s,
        vec![
            board_add(2, "planning"),
            board_state(&id(1), "execution"),
            board_state(&id(1), "finished"),
            rm("board_remove", &g()),
        ],
    );
    assert!(s.boards[&id(1)].waits_for.is_empty());
}

#[test]
fn a_removed_finished_board_leaves_no_trace_and_frees_nothing_new() {
    let mut s = BoardsState::default();
    applied(
        &mut s,
        vec![
            board_add(1, "execution"),
            story_add(10, &id(1)),
            task_add(20, 10),
            board_add(2, "execution"),
            story_add(11, &id(2)),
            with(story_add(12, &id(2)), json!({"waits_for": ids(&[11])})),
        ],
    );
    applied(
        &mut s,
        vec![
            close(10, "done"),
            board_state(&id(1), "finished"),
            board_set(&id(2), json!({"waits_for": ids(&[1])})),
            board_set(&g(), json!({"waits_for": ids(&[1])})),
        ],
    );
    let before = derive(&s);
    applied(&mut s, vec![rm("board_remove", &id(1))]);
    let after = derive(&s);
    let json = serde_json::to_string(&s.to_json()).expect("json");
    for gone in [id(1), id(10), id(20)] {
        assert!(!json.contains(&gone), "{gone} left a trace: {json}");
    }
    assert_eq!(after.stories[&id(11)], before.stories[&id(11)]);
    assert_eq!(after.stories[&id(12)], before.stories[&id(12)]);
    assert_eq!(status(&s, 11), StoryStatus::InProgress);
    assert_eq!(status(&s, 12), StoryStatus::Waiting);
    assert_eq!(after.boards[&id(2)], before.boards[&id(2)]);
}

#[test]
fn a_link_across_boards_voids() {
    let mut s = two_boards();
    applied(&mut s, vec![story_add(11, &id(1))]);
    let r = void(
        &mut s,
        vec![with(story_add(12, &g()), json!({"waits_for": ids(&[11])}))],
    );
    assert!(r.contains("another board"), "{r}");
    let r = void(&mut s, vec![story_set(10, json!({"waits_for": ids(&[11])}))]);
    assert!(r.contains("another board"), "{r}");
}

#[test]
fn cycles_void_among_stories_and_among_boards() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![
            story_add(11, &g()),
            with(story_add(12, &g()), json!({"waits_for": ids(&[11])})),
        ],
    );
    let r = void(&mut s, vec![story_set(11, json!({"waits_for": ids(&[12])}))]);
    assert!(r.contains("cycle"), "{r}");
    let r = void(
        &mut s,
        vec![
            with(story_add(13, &g()), json!({"waits_for": ids(&[14])})),
            with(story_add(14, &g()), json!({"waits_for": ids(&[13])})),
        ],
    );
    assert!(r.contains("cycle"), "{r}");
    // a forward link inside one package is fine
    applied(
        &mut s,
        vec![
            with(story_add(13, &g()), json!({"waits_for": ids(&[14])})),
            story_add(14, &g()),
        ],
    );
    applied(&mut s, vec![board_set(&id(1), json!({"waits_for": [g()]}))]);
    let r = void(&mut s, vec![board_set(&g(), json!({"waits_for": ids(&[1])}))]);
    assert!(r.contains("cycle"), "{r}");
    let r = void(
        &mut s,
        vec![
            with(board_add(2, "planning"), json!({"waits_for": ids(&[1])})),
            board_set(&g(), json!({"waits_for": ids(&[2])})),
        ],
    );
    assert!(r.contains("cycle"), "{r}");
}

#[test]
fn a_wait_story_has_no_tasks_no_criteria_and_closes_done_only() {
    let mut s = two_boards();
    applied(&mut s, vec![wait_add(11, &g(), "2026-12-01T00:00")]);
    let r = void(&mut s, vec![task_add(20, 11)]);
    assert!(r.contains("wait story"), "{r}");
    for f in [
        json!({"acceptance": "x"}),
        json!({"out_of_scope": "x"}),
        json!({"preconditions": "x"}),
        json!({"waits_for": ids(&[10])}),
    ] {
        let r = void(&mut s, vec![story_set(11, f.clone())]);
        assert!(r.contains("wait story"), "{f}: {r}");
    }
    let r = void(&mut s, vec![story_set(10, json!({"at": "2026-12-01T00:00"}))]);
    assert!(r.contains("wait story"), "{r}");
    let r = void(&mut s, vec![close(11, "discarded")]);
    assert!(r.contains("wait story"), "{r}");
    applied(
        &mut s,
        vec![story_set(11, json!({"title": "b", "at": "2027-01-01T08:30"}))],
    );
    match &s.stories[&id(11)].kind {
        StoryKind::Wait { at } => {
            assert_eq!(fmt_datetime(*at), "2027-01-01T08:30");
        }
        StoryKind::Work { .. } => panic!("a wait story"),
    }
    // a work story may wait for it; the fold reads no clock
    applied(
        &mut s,
        vec![story_set(10, json!({"waits_for": ids(&[11])})), close(11, "done")],
    );
    assert_eq!(status(&s, 11), StoryStatus::Done);
    assert_eq!(status(&s, 10), StoryStatus::InProgress);
}

#[test]
fn every_board_state_step_legal_and_illegal() {
    let all = [Phase::Planning, Phase::Execution, Phase::Finished];
    let legal = [
        (Phase::Planning, Phase::Execution),
        (Phase::Execution, Phase::Planning),
        (Phase::Execution, Phase::Finished),
        (Phase::Planning, Phase::Planning),
        (Phase::Execution, Phase::Execution),
    ];
    for from in all {
        for to in all {
            let mut s = BoardsState::default();
            let mut path = vec![board_add(1, "planning")];
            if from != Phase::Planning {
                path.push(board_state(&id(1), "execution"));
            }
            if from == Phase::Finished {
                path.push(board_state(&id(1), "finished"));
            }
            applied(&mut s, path);
            let st = step(&mut s, vec![board_state(&id(1), to.as_str())]);
            if legal.contains(&(from, to)) {
                assert_eq!(st, FoldStep::Applied, "{from:?} -> {to:?}");
                assert_eq!(s.boards[&id(1)].state, to);
            } else {
                assert!(matches!(st, FoldStep::Void(_)), "{from:?} -> {to:?}");
                assert_eq!(s.boards[&id(1)].state, from);
            }
        }
    }
    let r = validate_board_wire(&pkg(vec![board_add(1, "finished")])).expect_err("refused");
    assert!(r.contains("planning or execution"), "{r}");
}

#[test]
fn a_waiting_story_may_be_closed_done() {
    let mut s = BoardsState::default();
    applied(&mut s, vec![story_add(10, &g())]);
    assert_eq!(status(&s, 10), StoryStatus::Waiting);
    applied(&mut s, vec![close(10, "done")]);
    assert_eq!(status(&s, 10), StoryStatus::Done);
}

#[test]
fn derived_states_follow_board_story_deps_and_board_deps() {
    let mut s = BoardsState::default();
    applied(
        &mut s,
        vec![
            story_add(10, &g()),
            with(story_add(11, &g()), json!({"waits_for": ids(&[10])})),
            board_add(1, "execution"),
            story_add(12, &id(1)),
            board_add(2, "execution"),
            story_add(13, &id(2)),
            wait_add(14, &id(2), "2026-12-01T00:00"),
        ],
    );
    let d = derive(&s);
    // the general board plans: nothing on it runs
    assert_eq!(d.stories[&id(10)].status, StoryStatus::Waiting);
    assert!(d.stories[&id(10)].waits.planning);
    assert_eq!(d.stories[&id(11)].waits.stories, vec![id(10)]);
    assert_eq!(d.stories[&id(12)].status, StoryStatus::InProgress);
    assert_eq!(d.stories[&id(12)].waits, Waits::default());
    assert_eq!(d.stories[&id(14)].status, StoryStatus::InProgress);
    applied(&mut s, vec![board_state(&g(), "execution")]);
    assert_eq!(status(&s, 10), StoryStatus::InProgress);
    assert_eq!(status(&s, 11), StoryStatus::Waiting);
    applied(&mut s, vec![close(10, "done")]);
    assert_eq!(status(&s, 10), StoryStatus::Done);
    assert_eq!(status(&s, 11), StoryStatus::InProgress);
    // a new dependency sends an in-progress story back to waiting
    applied(
        &mut s,
        vec![story_add(15, &g()), story_set(11, json!({"waits_for": ids(&[10, 15])}))],
    );
    let d = derive(&s);
    assert_eq!(d.stories[&id(11)].status, StoryStatus::Waiting);
    assert_eq!(d.stories[&id(11)].waits.stories, vec![id(15)]);
    applied(&mut s, vec![close(15, "discarded"), story_set(11, json!({"waits_for": []}))]);
    assert_eq!(status(&s, 15), StoryStatus::Discarded);
    // board 2 waits for board 1: nothing on 2 runs before 1 is finished
    applied(&mut s, vec![board_set(&id(2), json!({"waits_for": ids(&[1])}))]);
    let d = derive(&s);
    assert_eq!(d.boards[&id(2)], vec![id(1)]);
    assert_eq!(d.stories[&id(13)].status, StoryStatus::Waiting);
    assert_eq!(d.stories[&id(13)].waits.boards, vec![id(1)]);
    assert_eq!(d.stories[&id(14)].status, StoryStatus::Waiting, "a wait story follows the rule");
    applied(
        &mut s,
        vec![close(12, "done"), board_state(&id(1), "finished")],
    );
    let d = derive(&s);
    assert!(d.boards[&id(2)].is_empty());
    assert_eq!(d.stories[&id(13)].status, StoryStatus::InProgress);
    assert_eq!(d.stories[&id(14)].status, StoryStatus::InProgress);
    // back to planning: the stop signal
    applied(&mut s, vec![board_state(&id(2), "planning")]);
    assert_eq!(status(&s, 13), StoryStatus::Waiting);
}

fn ten_acts() -> Vec<Value> {
    vec![
        board_add(2, "planning"),
        board_set(&id(2), json!({"details": "x"})),
        story_add(30, &id(2)),
        task_add(20, 30),
        task_set(20, json!({"human": true})),
        story_add(31, &id(2)),
        story_set(31, json!({"waits_for": ids(&[30])})),
        task_add(21, 31),
        rm("task_remove", &id(21)),
    ]
}

#[test]
fn a_package_of_ten_acts_applies_whole_or_not_at_all() {
    let mut s = two_boards();
    let mut acts = ten_acts();
    acts.push(close(30, "discarded"));
    assert_eq!(acts.len(), 10);
    let before = body(&s);
    void(&mut s, acts);
    assert_eq!(body(&s), before);
    let mut acts = ten_acts();
    acts.push(close(31, "discarded"));
    applied(&mut s, acts);
    assert_eq!(s.boards[&id(2)].details, "x");
    assert!(s.tasks[&id(20)].human);
    assert!(!s.tasks.contains_key(&id(21)));
}

#[test]
fn a_stale_base_rev_still_applies() {
    let mut s = two_boards();
    let mut p = pkg(vec![story_add(11, &g())]);
    p["base_rev"] = json!(99);
    assert_eq!(board_fold_one(&mut s, &p, &seats()), FoldStep::Applied);
    let mut p = pkg(vec![story_add(12, &g())]);
    p["replaces"] = json!("7");
    assert_eq!(board_fold_one(&mut s, &p, &seats()), FoldStep::Applied);
}

#[test]
fn precheck_is_the_fold_verdict_and_leaves_the_state() {
    let s = two_boards();
    let before = s.clone();
    let p = pkg(vec![close(10, "discarded"), story_add(10, &g())]);
    let f = board_precheck(&s, &p, &seats()).expect_err("void");
    assert!(f.reason.0.contains("already exists"), "{}", f.reason.0);
    assert_eq!(f.element, Some(id(10)));
    assert_eq!(s, before);
    let ok = pkg(vec![story_add(11, &g())]);
    let next = board_apply(&s, &ok, &seats()).expect("applies");
    let mut folded = s.clone();
    assert_eq!(board_fold_one(&mut folded, &ok, &seats()), FoldStep::Applied);
    assert_eq!(next, folded);
    let mut folded = s.clone();
    assert!(matches!(board_fold_one(&mut folded, &p, &seats()), FoldStep::Void(_)));
}

fn refused(v: &Value) -> String {
    validate_board_wire(v).expect_err("refused")
}

#[test]
fn the_wire_door_refuses() {
    let ok = story_add(10, &g());
    assert!(validate_board_wire(&pkg(vec![ok.clone()])).is_ok());
    assert!(refused(&json!([])).contains("not an object"));
    assert!(refused(&json!({"op": "kanban_ops"})).contains("board_ops"));
    assert!(refused(&pkg(vec![])).contains("at least one act"));
    let mut v = pkg(vec![ok.clone()]);
    v["extra"] = json!(1);
    assert!(refused(&v).contains("unknown field"));
    v = pkg(vec![ok.clone()]);
    v["summary"] = json!("two\nlines");
    assert!(refused(&v).contains("summary"));
    v = pkg(vec![ok.clone()]);
    v.as_object_mut().expect("obj").remove("base_rev");
    assert!(refused(&v).contains("base_rev"));
    v = pkg(vec![ok.clone()]);
    v["replaces"] = json!(7);
    assert!(refused(&v).contains("replaces"));
    let bad: Vec<(Value, &str)> = vec![
        (json!({"act": "story_split", "id": id(1)}), "unknown act"),
        (json!({"id": id(1)}), "act missing"),
        (with(ok.clone(), json!({"repeat": {"freq": "weekly"}})), "unknown field `repeat`"),
        (story_set(10, json!({"repeat": "weekly"})), "unknown field `repeat`"),
        (with(ok.clone(), json!({"colour": "red"})), "unknown field"),
        (task_set(20, json!({"state": "done"})), "unknown field"),
        (with(task_add(20, 10), json!({"waits_for": []})), "unknown field"),
        (story_add(10, "ABC"), "not an id"),
        (json!({"act": "story_add", "id": "0123", "board": g(), "title": "a"}), "not an id"),
        (json!({"act": "story_add", "id": id(10).to_uppercase(), "board": g(), "title": "a"}), "not an id"),
        (story_add(10, "@x"), "not an id"),
        (with(ok.clone(), json!({"waits_for": ["@x"]})), "not an id"),
        (with(ok.clone(), json!({"waits_for": ids(&[10])})), "itself"),
        (with(ok.clone(), json!({"waits_for": ids(&[11, 11])})), "twice"),
        (with(ok.clone(), json!({"title": ""})), "title"),
        (with(ok.clone(), json!({"title": "a\nb"})), "title"),
        (with(ok.clone(), json!({"acceptance": 3})), "acceptance"),
        (with(ok.clone(), json!({"tasks": [{"id": id(20), "title": "a", "human": "yes"}]})), "human"),
        (wait_add(11, &g(), "2026-12-01"), "at"),
        (wait_add(11, &g(), "2026-12-01T00:00:00"), "at"),
        (wait_add(11, &g(), "2026-12-1T00:00"), "at"),
        (wait_add(11, &g(), "2026-12-01T00:00Z"), "at"),
        (story_set(11, json!({"at": "2026-13-01T00:00"})), "at"),
        (with(wait_add(11, &g(), "2026-12-01T00:00"), json!({"waits_for": []})), "unknown field"),
        (with(wait_add(11, &g(), "2026-12-01T00:00"), json!({"tasks": []})), "unknown field"),
        (board_add(1, "finished"), "planning or execution"),
        (board_add(1, "done"), "planning or execution"),
        (board_state(&g(), "running"), "state"),
        (close(10, "success"), "verdict"),
        (story_set(10, json!({})), "names nothing"),
        (board_set(&g(), json!({"title": null})), "title"),
        (json!({"act": "story_add", "board": g(), "title": "a"}), "id missing"),
        (with(ok.clone(), json!({"ref": "x"})), "ref"),
        (json!({"act": "story_move", "id": id(10)}), "board missing"),
    ];
    for (act, want) in bad {
        let r = refused(&pkg(vec![act.clone()]));
        assert!(r.contains(want), "{act}: {r}");
    }
}

fn minter() -> impl FnMut() -> Result<Id, String> {
    let mut n = 100;
    move || {
        n += 1;
        Ok(id(n))
    }
}

#[test]
fn the_propose_door_mints_ids_and_resolves_refs() {
    let p = pkg(vec![
        json!({"act": "board_add", "ref": "hot", "title": "hot", "state": "planning"}),
        json!({"act": "story_add", "ref": "s1", "board": "@hot", "title": "one",
               "tasks": [{"ref": "t1", "title": "a"}, {"id": id(7), "title": "b"}]}),
        json!({"act": "story_add", "id": id(8), "board": GENERAL_BOARD_ID, "title": "two", "waits_for": ["@s1"]}),
        json!({"act": "task_set", "id": "@t1", "fields": {"human": true}}),
        json!({"act": "story_move", "id": "@s1", "board": GENERAL_BOARD_ID}),
        json!({"act": "board_set", "id": "@hot", "fields": {"waits_for": [GENERAL_BOARD_ID]}}),
    ]);
    assert!(validate_board_payload(&p).is_ok());
    assert!(validate_board_wire(&p).is_err());
    let c = board_canonicalize(&p, &mut minter()).expect("canonical");
    assert_eq!(c.minted, vec![id(101), id(102), id(103)], "act order, a story before its tasks");
    let acts = c.payload["acts"].as_array().expect("acts");
    assert_eq!(acts[0]["id"], json!(id(101)));
    assert_eq!(acts[1]["id"], json!(id(102)));
    assert_eq!(acts[1]["board"], json!(id(101)));
    assert_eq!(acts[1]["tasks"][0]["id"], json!(id(103)));
    assert_eq!(acts[1]["tasks"][1]["id"], json!(id(7)), "a supplied id stays");
    assert_eq!(acts[2]["waits_for"], json!([id(102)]));
    assert_eq!(acts[3]["id"], json!(id(103)));
    assert_eq!(acts[4]["id"], json!(id(102)));
    assert!(!c.payload.to_string().contains('@'), "nobody signs a placeholder");
    assert!(!c.payload.to_string().contains("\"ref\""));
    assert!(validate_board_wire(&c.payload).is_ok());
    let mut s = BoardsState::default();
    assert_eq!(board_fold_one(&mut s, &c.payload, &seats()), FoldStep::Applied);
    assert!(s.tasks[&id(103)].human);
    // refusals
    let e = board_canonicalize(&pkg(vec![story_set(10, json!({"waits_for": ["@x"]}))]), &mut minter())
        .expect_err("unresolved");
    assert!(e.contains("unresolved"), "{e}");
    let dup = pkg(vec![
        json!({"act": "story_add", "ref": "a", "board": g(), "title": "x"}),
        json!({"act": "task_add", "ref": "a", "story": "@a", "title": "y"}),
    ]);
    assert!(board_canonicalize(&dup, &mut minter()).expect_err("dup").contains("twice"));
    let bad_ref = pkg(vec![json!({"act": "story_add", "ref": "A B", "board": g(), "title": "x"})]);
    assert!(board_canonicalize(&bad_ref, &mut minter()).expect_err("ref").contains("ref"));
    let e = board_canonicalize(&pkg(vec![json!({"act": "story_add", "board": g(), "title": "x"})]), &mut || {
        Err("rng down".to_string())
    })
    .expect_err("no rng, no id");
    assert!(e.contains("rng down"), "{e}");
}

#[test]
fn the_canonical_bytes_of_a_package_are_pinned() {
    let p = json!({
        "summary": "plan", "base_rev": 3, "replaces": "12", "op": "board_ops",
        "acts": [
            {"state": "planning", "title": "b", "act": "board_add", "ref": "b", "waits_for": [], "details": ""},
            {"title": "one", "board": "@b", "act": "story_add", "ref": "s", "acceptance": "ok",
             "tasks": [{"title": "t", "human": true, "ref": "t"}, {"title": "u", "human": false, "details": "d"}]},
            {"act": "wait_add", "board": "@b", "title": "w", "at": "2026-12-01T09:00", "ref": "w"},
            {"act": "story_set", "id": "@s", "fields": {"waits_for": ["@w"], "title": "two"}},
            {"act": "story_close", "verdict": "done", "id": "@w"},
            {"act": "board_set", "id": GENERAL_BOARD_ID, "fields": {"state": "execution", "details": "x"}},
        ]
    });
    let c = board_canonicalize(&p, &mut minter()).expect("canonical");
    let got = serde_json::to_string(&c.payload).expect("json");
    let want = concat!(
        r#"{"acts":["#,
        r#"{"act":"board_add","id":"00000065000000000000000000000000","state":"planning","title":"b"},"#,
        r#"{"acceptance":"ok","act":"story_add","board":"00000065000000000000000000000000","id":"00000066000000000000000000000000","#,
        r#""tasks":[{"human":true,"id":"00000067000000000000000000000000","title":"t"},{"details":"d","id":"00000068000000000000000000000000","title":"u"}],"title":"one"},"#,
        r#"{"act":"wait_add","at":"2026-12-01T09:00","board":"00000065000000000000000000000000","id":"00000069000000000000000000000000","title":"w"},"#,
        r#"{"act":"story_set","fields":{"title":"two","waits_for":["00000069000000000000000000000000"]},"id":"00000066000000000000000000000000"},"#,
        r#"{"act":"story_close","id":"00000069000000000000000000000000","verdict":"done"},"#,
        r#"{"act":"board_set","fields":{"details":"x","state":"execution"},"id":"00000000000000000000000000000000"}"#,
        r#"],"base_rev":3,"op":"board_ops","replaces":"12","summary":"plan"}"#
    );
    assert_eq!(got, want);
    let s = board_fold(&[c.payload], &seats());
    let got = serde_json::to_string(&s.to_json()).expect("json");
    let want = concat!(
        r#"{"boards":{"00000000000000000000000000000000":{"details":"x","state":"execution","title":""},"#,
        r#""00000065000000000000000000000000":{"state":"planning","title":"b"}},"rev":1,"stories":{"#,
        r#""00000066000000000000000000000000":{"acceptance":"ok","board":"00000065000000000000000000000000","kind":"work","title":"two","waits_for":["00000069000000000000000000000000"]},"#,
        r#""00000069000000000000000000000000":{"at":"2026-12-01T09:00","board":"00000065000000000000000000000000","kind":"wait","title":"w","verdict":"done"}},"#,
        r#""tasks":{"00000067000000000000000000000000":{"human":true,"story":"00000066000000000000000000000000","title":"t"},"#,
        r#""00000068000000000000000000000000":{"details":"d","story":"00000066000000000000000000000000","title":"u"}}}"#
    );
    assert_eq!(got, want);
}

#[test]
fn a_terminal_story_drops_its_cross_board_link_an_open_one_voids() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![
            board_add(2, "planning"),
            story_add(11, &id(2)),
            with(story_add(12, &id(2)), json!({"waits_for": ids(&[11])})),
            close(12, "done"),
        ],
    );
    assert_eq!(status(&s, 11), StoryStatus::Waiting);
    applied(&mut s, vec![mv(11, &id(1))]);
    assert_eq!(s.stories[&id(11)].board, id(1));
    assert!(s.stories[&id(12)].waits_for().is_empty());
    // an open dependent left behind still voids
    applied(
        &mut s,
        vec![
            story_add(13, &id(2)),
            with(story_add(14, &id(2)), json!({"waits_for": ids(&[13])})),
        ],
    );
    let r = void(&mut s, vec![mv(13, &id(1))]);
    assert!(r.contains("another board"), "{r}");
}

#[test]
fn wait_closes_names_each_closed_wait_story_with_the_at_its_close_meets() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![wait_add(20, &g(), "2026-12-01T09:00"), wait_add(21, &g(), "2026-12-02T09:00")],
    );
    let at = |t: &str| parse_datetime(t).expect("at");
    let p = pkg(vec![
        close(10, "done"),
        story_set(20, json!({"at": "2026-12-05T10:00"})),
        close(20, "done"),
        close(21, "done"),
        wait_add(22, &g(), "2026-12-07T08:00"),
        close(22, "done"),
    ]);
    assert_eq!(
        wait_closes(&s, &p),
        vec![
            (id(20), at("2026-12-05T10:00")),
            (id(21), at("2026-12-02T09:00")),
            (id(22), at("2026-12-07T08:00")),
        ]
    );
    // a set after the close does not move the at it met
    let later = pkg(vec![close(21, "done"), story_set(21, json!({"at": "2027-01-01T00:00"}))]);
    assert_eq!(wait_closes(&s, &later), vec![(id(21), at("2026-12-02T09:00"))]);
    // pulled in: an existing wait story keeps its ratified at
    let pulled = pkg(vec![story_set(21, json!({"at": "2026-12-01T00:00"})), close(21, "done")]);
    assert_eq!(wait_closes(&s, &pulled), vec![(id(21), at("2026-12-02T09:00"))]);
    let fresh = pkg(vec![
        wait_add(23, &g(), "2026-12-09T00:00"),
        story_set(23, json!({"at": "2026-12-01T00:00"})),
        close(23, "done"),
    ]);
    assert_eq!(wait_closes(&s, &fresh), vec![(id(23), at("2026-12-01T00:00"))], "a new one: the at its close meets");
    assert!(wait_closes(&s, &json!({"op": "add_note"})).is_empty());
    assert!(wait_closes(&s, &pkg(vec![close(10, "done")])).is_empty());
}

// ---- the dry run and what each element offers (S7 review 4, 11) ----

fn st_of(packages: Vec<Vec<Value>>) -> BoardsState {
    let applied: Vec<Value> = packages.into_iter().map(pkg).collect();
    board_fold(&applied, &seats())
}

/// `run` in execution with story 1 (task 2) in progress and story 4
/// waiting for it; `plan` in planning with story 5; wait story 6 on `run`;
/// story 7 done and story 9 (task 12) discarded on `run`; `old` finished
/// (id 50) with story 8 (task 11) discarded.
fn offer_fixture() -> BoardsState {
    st_of(vec![
        vec![
            json!({"act": "board_add", "id": id(10), "title": "run", "state": "execution"}),
            json!({"act": "board_add", "id": id(20), "title": "plan", "state": "planning"}),
            json!({"act": "board_add", "id": id(50), "title": "old", "state": "execution"}),
            json!({"act": "story_add", "id": id(1), "board": id(10), "title": "s1", "tasks": [{"id": id(2), "title": "t2"}]}),
            json!({"act": "story_add", "id": id(4), "board": id(10), "title": "s4", "waits_for": [id(1)]}),
            json!({"act": "story_add", "id": id(5), "board": id(20), "title": "s5"}),
            json!({"act": "wait_add", "id": id(6), "board": id(10), "title": "w", "at": "2026-12-01T09:30"}),
            json!({"act": "story_add", "id": id(7), "board": id(10), "title": "s7"}),
            json!({"act": "story_add", "id": id(8), "board": id(50), "title": "s8", "tasks": [{"id": id(11), "title": "t11"}]}),
            json!({"act": "story_add", "id": id(9), "board": id(10), "title": "s9", "tasks": [{"id": id(12), "title": "t12"}]}),
        ],
        vec![
            json!({"act": "story_close", "id": id(7), "verdict": "done"}),
            json!({"act": "story_close", "id": id(8), "verdict": "discarded"}),
            json!({"act": "story_close", "id": id(9), "verdict": "discarded"}),
        ],
        vec![json!({"act": "board_set", "id": id(50), "fields": {"state": "finished"}})],
    ])
}

/// Every act kind on every element id, and on an unknown one, each with
/// the offer name it would answer to for an element of that kind.
fn candidates(st: &BoardsState) -> Vec<(Id, String, Value)> {
    let mut ids: Vec<Id> = st.boards.keys().chain(st.stories.keys()).chain(st.tasks.keys()).cloned().collect();
    ids.push(id(999));
    let mut out = Vec::new();
    for e in &ids {
        for s in ["planning", "execution", "finished"] {
            out.push((e.clone(), s.to_string(), json!({"act": "board_set", "id": e, "fields": {"state": s}})));
        }
        out.push((e.clone(), "set".into(), json!({"act": "board_set", "id": e, "fields": {"title": "x"}})));
        out.push((e.clone(), "remove".into(), json!({"act": "board_remove", "id": e})));
        out.push((e.clone(), "story_add".into(), json!({"act": "story_add", "id": id(998), "board": e, "title": "x"})));
        out.push((e.clone(), "story_add".into(), json!({"act": "wait_add", "id": id(997), "board": e, "title": "x", "at": "2026-12-01T09:30"})));
        out.push((e.clone(), "set".into(), json!({"act": "story_set", "id": e, "fields": {"title": "x"}})));
        for b in st.boards.keys().chain(std::iter::once(&id(999))) {
            out.push((e.clone(), format!("move {b}"), json!({"act": "story_move", "id": e, "board": b})));
        }
        out.push((e.clone(), "done".into(), json!({"act": "story_close", "id": e, "verdict": "done"})));
        out.push((e.clone(), "discarded".into(), json!({"act": "story_close", "id": e, "verdict": "discarded"})));
        out.push((e.clone(), "remove".into(), json!({"act": "story_remove", "id": e})));
        out.push((e.clone(), "task_add".into(), json!({"act": "task_add", "id": id(996), "story": e, "title": "x"})));
        out.push((e.clone(), "set".into(), json!({"act": "task_set", "id": e, "fields": {"title": "x"}})));
        out.push((e.clone(), "remove".into(), json!({"act": "task_remove", "id": e})));
    }
    out
}

/// Whether `cand`, appended to `draft`, passes its own act-local checks.
fn act_local_ok(st: &BoardsState, draft: &[Value], cand: &Value) -> bool {
    let mut w = Work::new(st);
    if !draft.is_empty() {
        for a in parse_package(&pkg(draft.to_vec()), Door::Canonical).expect("canonical").acts {
            assert!(w.apply(a).is_ok(), "the draft's acts apply");
        }
    }
    let act = parse_package(&pkg(vec![cand.clone()]), Door::Canonical).expect("canonical").acts.remove(0);
    w.check(&act).is_ok()
}

/// The kind of element `el` is after the draft: the act an offer name means.
fn kind_of(st: &BoardsState, el: &str) -> &'static str {
    if st.boards.contains_key(el) {
        "board"
    } else if st.stories.contains_key(el) {
        "story"
    } else {
        "task"
    }
}

/// Offers and the fold's own act checks agree both ways, and nothing the
/// fold would apply is hidden.
fn assert_offers_cover_the_fold(st: &BoardsState, draft: &[Value]) {
    let p = (!draft.is_empty()).then(|| pkg(draft.to_vec()));
    let dry = board_dry_run(st, p.as_ref()).expect("canonical");
    for (el, name, act) in candidates(&dry.state) {
        let offered = match name.strip_prefix("move ") {
            Some(b) => dry.offers.moves.get(&el).is_some_and(|m| m.iter().any(|x| x == b)),
            None => dry.offers.acts.get(&el).is_some_and(|a| a.contains(&name)),
        };
        let a = act["act"].as_str().expect("act");
        let own_kind = a.starts_with(kind_of(&dry.state, &el)) || a == "wait_add" && kind_of(&dry.state, &el) == "board";
        let pointless = (a == "board_set" && dry.state.boards.get(&el).is_some_and(|b| b.state.as_str() == name))
            || name.strip_prefix("move ").is_some_and(|b| dry.state.stories.get(&el).is_some_and(|s| s.board == b));
        let local = act_local_ok(st, draft, &act);
        if own_kind && !pointless {
            assert_eq!(offered, local, "{} {a} {name}: offered {offered}, act-local {local}", short_id(&el));
        }
        let mut acts = draft.to_vec();
        acts.push(act.clone());
        if board_precheck(st, &pkg(acts), &seats()).is_ok() && !pointless {
            assert!(offered, "{} {a} {name} applies but is not offered", short_id(&el));
        }
    }
}

#[test]
fn the_dry_run_agrees_with_the_precheck_and_applies_in_one_pass() {
    let st = offer_fixture();
    let ok = pkg(vec![
        json!({"act": "story_add", "id": id(30), "board": id(10), "title": "new"}),
        json!({"act": "task_set", "id": id(2), "fields": {"human": true}}),
    ]);
    let dry = board_dry_run(&st, Some(&ok)).expect("canonical");
    assert!(dry.void.is_none());
    assert_eq!(dry.state, board_apply(&st, &ok, &seats()).expect("applies"));
    for acts in [
        vec![json!({"act": "story_close", "id": id(6), "verdict": "discarded"})],
        vec![json!({"act": "story_add", "id": id(31), "board": id(10), "title": "a"}), json!({"act": "story_remove", "id": id(7)})],
        vec![json!({"act": "story_remove", "id": id(1)})],
        vec![json!({"act": "board_remove", "id": id(10)}), json!({"act": "board_remove", "id": id(20)}), json!({"act": "board_remove", "id": GENERAL_BOARD_ID})],
    ] {
        let p = pkg(acts);
        let dry = board_dry_run(&st, Some(&p)).expect("canonical");
        let want = board_precheck(&st, &p, &seats()).expect_err("void");
        assert_eq!(dry.void.map(|f| f.reason), Some(want.reason), "{p}");
    }
    let partial = pkg(vec![
        json!({"act": "story_add", "id": id(31), "board": id(10), "title": "a"}),
        json!({"act": "story_remove", "id": id(7)}),
    ]);
    let dry = board_dry_run(&st, Some(&partial)).expect("canonical");
    assert!(dry.state.stories.contains_key(&id(31)), "the acts before the fault stay");
    assert!(board_dry_run(&st, Some(&json!({"op": "x"}))).is_err(), "not canonical");
    let none = board_dry_run(&st, None).expect("an empty draft");
    assert_eq!((none.state, none.void), (st.clone(), None));
}

#[test]
fn offers_follow_the_folds_own_rules() {
    let st = offer_fixture();
    let dry = board_dry_run(&st, None).expect("empty");
    let has = |el: &str, a: &str| dry.offers.acts.get(el).is_some_and(|x| x.iter().any(|y| y == a));
    assert!(has(&id(1), "done") && has(&id(1), "task_add") && has(&id(1), "set"));
    assert!(!has(&id(7), "remove") && !has(&id(7), "set") && !has(&id(7), "done"), "a done story stays");
    assert!(has(&id(6), "done") && !has(&id(6), "discarded") && !has(&id(6), "task_add"), "a wait story: done only, no tasks");
    assert!(has(&id(10), "planning") && !has(&id(10), "finished") && !has(&id(10), "execution"), "open stories block finishing");
    assert!(has(&id(20), "execution") && !has(&id(20), "finished"));
    assert!(has(&id(10), "remove"), "the dry run judges what removal leaves");
    assert!(has(&id(10), "story_add") && has(&id(20), "story_add"));
    let finished = st_of(vec![vec![
        json!({"act": "board_add", "id": id(10), "title": "run", "state": "execution"}),
    ], vec![json!({"act": "board_set", "id": id(10), "fields": {"state": "finished"}})]]);
    let closed = board_dry_run(&finished, None).expect("empty");
    assert!(!closed.offers.acts.get(&id(10)).is_some_and(|a| a.iter().any(|x| x == "story_add" || x == "set")), "a finished board takes nothing");
    assert_eq!(dry.offers.moves.get(&id(5)), Some(&vec![GENERAL_BOARD_ID.to_string(), id(10)]), "a waiting story, to the other open boards");
    assert_eq!(dry.offers.moves.get(&id(4)), Some(&vec![GENERAL_BOARD_ID.to_string(), id(20)]));
    assert!(!dry.offers.moves.contains_key(&id(1)), "in progress does not move");
}

/// Review 4, scenario A: the fold judges "waiting" on the state the package met.
#[test]
fn a_story_in_progress_is_not_offered_a_move_after_its_board_goes_back_to_planning() {
    let st = offer_fixture();
    let draft = [json!({"act": "board_set", "id": id(10), "fields": {"state": "planning"}})];
    let dry = board_dry_run(&st, Some(&pkg(draft.to_vec()))).expect("canonical");
    assert!(!dry.offers.moves.contains_key(&id(1)));
    assert_offers_cover_the_fold(&st, &draft);
}

/// Review 4, scenario B: a story the package creates counts as waiting.
#[test]
fn a_story_added_in_the_draft_on_a_running_board_is_offered_a_move() {
    let st = offer_fixture();
    let draft = [json!({"act": "story_add", "id": id(30), "board": id(10), "title": "new"})];
    let dry = board_dry_run(&st, Some(&pkg(draft.to_vec()))).expect("canonical");
    assert!(dry.offers.moves.get(&id(30)).is_some_and(|m| m.contains(&id(20))));
    assert_offers_cover_the_fold(&st, &draft);
}

#[test]
fn offers_cover_every_act_the_fold_would_apply() {
    let st = offer_fixture();
    for draft in [
        vec![],
        vec![json!({"act": "story_close", "id": id(1), "verdict": "done"})],
        // an id removed in the draft is not free again
        vec![json!({"act": "story_remove", "id": id(5)})],
        vec![json!({"act": "task_remove", "id": id(2)})],
        // a finished board and a discarded story, removed
        vec![json!({"act": "board_remove", "id": id(50)})],
        vec![json!({"act": "story_remove", "id": id(9)})],
        vec![json!({"act": "board_set", "id": id(10), "fields": {"state": "planning"}})],
        vec![json!({"act": "story_add", "id": id(40), "board": id(20), "title": "n", "tasks": [{"id": id(41), "title": "t"}]})],
    ] {
        assert_offers_cover_the_fold(&st, &draft);
    }
    // a task of a closed story and a finished board take no act: the draft
    // voids at that act and nothing is offered behind it
    for act in [
        json!({"act": "task_set", "id": id(12), "fields": {"title": "x"}}),
        json!({"act": "board_set", "id": id(50), "fields": {"title": "x"}}),
    ] {
        let dry = board_dry_run(&st, Some(&pkg(vec![act]))).expect("canonical");
        assert!(dry.void.is_some() && dry.offers.acts.is_empty());
    }
}

#[test]
fn a_story_whose_tasks_share_an_id_faults_before_any_write() {
    let st = offer_fixture();
    let p = pkg(vec![
        json!({"act": "story_add", "id": id(31), "board": id(10), "title": "a"}),
        json!({"act": "story_add", "id": id(32), "board": id(10), "title": "b",
               "tasks": [{"id": id(33), "title": "x"}, {"id": id(33), "title": "y"}]}),
    ]);
    let dry = board_dry_run(&st, Some(&p)).expect("canonical");
    assert_eq!(dry.void.map(|f| f.reason), board_precheck(&st, &p, &seats()).err().map(|f| f.reason));
    assert!(dry.state.stories.contains_key(&id(31)) && !dry.state.stories.contains_key(&id(32)), "the faulting act wrote nothing");
}

// ---- differential: the fold against the pre-refactor act application (S7 review 2, 4a) ----

/// A fixed-seed LCG: deterministic, no RNG dependency in core.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next()).unwrap_or(0) % n
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

/// An id from a small pool: the general board, ids the fixtures use, free ones.
fn pool_id(r: &mut Lcg) -> String {
    let n = *r.pick(&[0u32, 1, 2, 4, 5, 6, 7, 8, 10, 11, 20, 30, 31, 32]);
    if n == 0 { GENERAL_BOARD_ID.to_string() } else { id(n) }
}

fn gen_act(r: &mut Lcg) -> Value {
    let state = |r: &mut Lcg| *r.pick(&["planning", "execution", "finished"]);
    let waits = |r: &mut Lcg| (0..r.below(3)).map(|_| pool_id(r)).collect::<Vec<_>>();
    match r.below(12) {
        0 => {
            let st = *r.pick(&["planning", "execution"]);
            json!({"act": "board_add", "id": pool_id(r), "title": "b", "state": st, "waits_for": waits(r)})
        }
        1 => {
            let mut f = Map::new();
            if r.below(2) == 0 { f.insert("state".into(), state(r).into()); }
            if r.below(3) == 0 { f.insert("title".into(), "t".into()); }
            if r.below(3) == 0 { f.insert("waits_for".into(), json!(waits(r))); }
            if f.is_empty() { f.insert("state".into(), state(r).into()); }
            json!({"act": "board_set", "id": pool_id(r), "fields": f})
        }
        2 => {
            let tasks: Vec<Value> = (0..r.below(3)).map(|_| json!({"id": pool_id(r), "title": "t"})).collect();
            json!({"act": "story_add", "id": pool_id(r), "board": pool_id(r), "title": "s", "waits_for": waits(r), "tasks": tasks})
        }
        3 => json!({"act": "wait_add", "id": pool_id(r), "board": pool_id(r), "title": "w", "at": "2026-12-01T09:30"}),
        4 => {
            let mut f = Map::new();
            match r.below(4) {
                0 => { f.insert("title".into(), "x".into()); }
                1 => { f.insert("acceptance".into(), "a".into()); }
                2 => { f.insert("at".into(), "2026-12-02T10:00".into()); }
                _ => { f.insert("waits_for".into(), json!(waits(r))); }
            }
            json!({"act": "story_set", "id": pool_id(r), "fields": f})
        }
        5 => json!({"act": "story_move", "id": pool_id(r), "board": pool_id(r)}),
        6 => json!({"act": "story_close", "id": pool_id(r), "verdict": *r.pick(&["done", "discarded"])}),
        7 => json!({"act": "task_add", "id": pool_id(r), "story": pool_id(r), "title": "t", "human": r.below(2) == 0}),
        8 => json!({"act": "task_set", "id": pool_id(r), "fields": {"human": r.below(2) == 0}}),
        9 => json!({"act": "task_remove", "id": pool_id(r)}),
        10 => json!({"act": "story_remove", "id": pool_id(r)}),
        _ => json!({"act": "board_remove", "id": pool_id(r)}),
    }
}

/// Fold `p` with the fold and with the oracle from equal states; both
/// must agree on the step, the void reason and the state, rev included.
fn assert_same(st: &mut BoardsState, p: &Value) -> FoldStep {
    let mut old = st.clone();
    let new_step = board_fold_one(st, p, &seats());
    let old_step = oracle::fold_one(&mut old, p);
    assert_eq!(new_step, old_step, "{p}");
    assert_eq!(*st, old, "{p}");
    new_step
}

#[test]
fn the_fold_agrees_with_the_pre_refactor_application_on_generated_packages() {
    let mut r = Lcg(0x5eed_0007);
    let (mut applied, mut reasons) = (0, BTreeSet::new());
    for round in 0..1500 {
        let mut st = if round % 2 == 0 { offer_fixture() } else { BoardsState::default() };
        for _ in 0..8 {
            let n = if r.below(3) == 0 { 2 + r.below(3) } else { 1 };
            let p = pkg((0..n).map(|_| gen_act(&mut r)).collect());
            match assert_same(&mut st, &p) {
                FoldStep::Applied => applied += 1,
                FoldStep::Void(v) => {
                    reasons.insert(v.0.split_once(' ').map_or(v.0.clone(), |(_, rest)| rest.to_string()));
                }
                FoldStep::Skipped => {}
            }
        }
    }
    assert!(applied > 500, "{applied} of 12000 applied");
    assert!(reasons.len() > 15, "{reasons:?}");
}

#[test]
fn the_fold_agrees_with_the_pre_refactor_application_on_the_order_rules() {
    let g = GENERAL_BOARD_ID;
    let story = |n: u32, b: &str| json!({"act": "story_add", "id": id(n), "board": b, "title": "s"});
    let cases: Vec<Vec<Value>> = vec![
        // two acts that each fault; the first reason wins
        vec![json!({"act": "story_close", "id": id(77), "verdict": "done"}), json!({"act": "board_remove", "id": id(78)})],
        // one act with two applicable faults: closed story and wait-only verdict
        vec![json!({"act": "story_close", "id": id(7), "verdict": "discarded"})],
        vec![json!({"act": "story_move", "id": id(7), "board": id(77)})],
        vec![json!({"act": "story_set", "id": id(7), "fields": {"at": "2026-12-02T10:00"}})],
        vec![json!({"act": "task_add", "id": id(2), "story": id(6), "title": "t"})],
        vec![json!({"act": "story_add", "id": id(1), "board": id(77), "title": "s"})],
        vec![json!({"act": "board_set", "id": id(77), "fields": {"state": "finished"}})],
        vec![json!({"act": "board_set", "id": id(10), "fields": {"state": "finished"}})],
        vec![json!({"act": "story_add", "id": id(40), "board": id(10), "title": "s", "tasks": [{"id": id(41), "title": "a"}, {"id": id(41), "title": "b"}]})],
        vec![json!({"act": "story_add", "id": id(40), "board": id(10), "title": "s", "tasks": [{"id": id(40), "title": "a"}]})],
        vec![json!({"act": "task_set", "id": id(2), "fields": {"title": "x"}}), json!({"act": "story_close", "id": id(1), "verdict": "done"}), json!({"act": "task_remove", "id": id(2)})],
        // a story created in the package, then moved
        vec![story(40, &id(10)), json!({"act": "story_move", "id": id(40), "board": id(20)})],
        // an id removed, then reused
        vec![json!({"act": "story_remove", "id": id(5)}), story(5, &id(10))],
        vec![json!({"act": "task_remove", "id": id(2)}), json!({"act": "task_add", "id": id(2), "story": id(1), "title": "t"})],
        // a same-state board_set is a no-op
        vec![json!({"act": "board_set", "id": id(10), "fields": {"state": "execution"}})],
        vec![json!({"act": "board_set", "id": g, "fields": {"state": "planning"}})],
        // a terminal story's link across boards is dropped, an open one's voids
        vec![json!({"act": "story_set", "id": id(4), "fields": {"waits_for": [id(5)]}})],
        vec![json!({"act": "story_close", "id": id(4), "verdict": "discarded"}), json!({"act": "story_move", "id": id(5), "board": id(10)}), json!({"act": "board_remove", "id": id(20)})],
        vec![json!({"act": "story_move", "id": id(4), "board": id(20)})],
        vec![json!({"act": "board_remove", "id": id(10)}), json!({"act": "board_remove", "id": id(20)}), json!({"act": "board_remove", "id": g})],
    ];
    for acts in cases {
        let mut st = offer_fixture();
        assert_same(&mut st, &pkg(acts));
    }
}

/// Review 2 (1b): a package-wide fault shows the state after all acts as
/// the acts left it - not half cleaned by the checks after.
#[test]
fn a_package_wide_fault_shows_the_acts_untouched_by_the_after_checks() {
    let st = st_of(vec![
        vec![
            json!({"act": "board_add", "id": id(10), "title": "run", "state": "execution"}),
            json!({"act": "story_add", "id": id(1), "board": id(10), "title": "x"}),
            json!({"act": "story_add", "id": id(2), "board": id(10), "title": "y", "waits_for": [id(1)]}),
            json!({"act": "story_add", "id": id(3), "board": id(10), "title": "d", "waits_for": [id(1)]}),
        ],
        vec![json!({"act": "story_close", "id": id(3), "verdict": "done"})],
    ]);
    let dry = board_dry_run(&st, Some(&pkg(vec![json!({"act": "story_remove", "id": id(1)})]))).expect("canonical");
    assert_eq!(dry.void.map(|f| f.reason.0), Some(format!("{} waits for removed {}", short_id(&id(2)), short_id(&id(1)))));
    assert_eq!(dry.state.stories[&id(2)].waits_for(), [id(1)]);
    assert_eq!(dry.state.stories[&id(3)].waits_for(), [id(1)], "the done story's link as the acts left it");
    let only = BoardsState::default();
    let dry = board_dry_run(&only, Some(&pkg(vec![json!({"act": "board_remove", "id": GENERAL_BOARD_ID})]))).expect("canonical");
    assert_eq!(dry.void.map(|f| f.reason.0), Some("no open board".to_string()));
    assert!(dry.state.boards.is_empty(), "the state after the acts");
    assert_eq!(dry.state.rev, only.rev, "a void package moves no rev in the dry run");
}

/// Review 2 (2): after an act that faults, any act appended still faults
/// behind it: nothing is offered until the draft is undone.
#[test]
fn an_act_fault_offers_nothing() {
    let st = offer_fixture();
    let dry = board_dry_run(&st, Some(&pkg(vec![json!({"act": "story_close", "id": id(77), "verdict": "done"})]))).expect("canonical");
    assert!(dry.void.is_some());
    assert!(dry.offers.acts.is_empty() && dry.offers.moves.is_empty(), "{:?}", dry.offers);
    let wide = board_dry_run(&st, Some(&pkg(vec![json!({"act": "story_remove", "id": id(1)})]))).expect("canonical");
    assert!(wide.void.is_some() && !wide.offers.acts.is_empty(), "a package-wide fault can still be repaired by a later act");
}
