use super::*;
use serde_json::json;

/// Distinct short ids: the number leads, so `short_id` tells them apart.
pub(crate) fn id(n: u32) -> String {
    format!("{n:08x}{:024}", 0)
}

pub(crate) fn seats() -> BTreeSet<String> {
    ["a", "b"].into_iter().map(String::from).collect()
}

pub(crate) fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": acts})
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

fn task_add(n: u32, board: u32) -> Value {
    json!({"act": "task_add", "id": id(n), "board": id(board), "title": "a"})
}

fn time_add(n: u32, board: u32, at: &str) -> Value {
    json!({"act": "task_add", "id": id(n), "board": id(board), "title": "a", "at": at})
}

fn before(act: Value, n: u32) -> Value {
    with(act, json!({"before": id(n)}))
}

fn board_set(b: u32, fields: Value) -> Value {
    json!({"act": "board_set", "id": id(b), "fields": fields})
}

fn board_state(b: u32, state: &str) -> Value {
    board_set(b, json!({"state": state}))
}

fn task_set(n: u32, fields: Value) -> Value {
    json!({"act": "task_set", "id": id(n), "fields": fields})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "task_close", "id": id(n), "verdict": verdict})
}

fn mv(n: u32, board: u32) -> Value {
    json!({"act": "task_move", "id": id(n), "board": id(board)})
}

fn place(n: u32, at: Option<u32>) -> Value {
    match at {
        Some(b) => json!({"act": "task_place", "id": id(n), "before": id(b)}),
        None => json!({"act": "task_place", "id": id(n)}),
    }
}

fn rm(act: &str, n: u32) -> Value {
    json!({"act": act, "id": id(n)})
}

fn ids(list: &[u32]) -> Value {
    Value::Array(list.iter().map(|n| Value::from(id(*n))).collect())
}

fn idv(list: &[u32]) -> Vec<Id> {
    list.iter().map(|n| id(*n)).collect()
}

fn step(s: &mut BoardsState, acts: Vec<Value>) -> FoldStep {
    board_fold_one(s, &pkg(acts), &seats())
}

fn applied(s: &mut BoardsState, acts: Vec<Value>) {
    let st = step(s, acts);
    assert_eq!(st, FoldStep::Applied);
    assert_invariants(s);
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

fn status(s: &BoardsState, n: u32) -> TaskStatus {
    derive(s).tasks.get(&id(n)).expect("task").status
}

fn order(s: &BoardsState, b: u32) -> Vec<Id> {
    s.boards.get(&id(b)).expect("board").order.clone()
}

/// Every board's `order` holds exactly its tasks, each once.
pub(crate) fn assert_order_is_the_task_set(s: &BoardsState) {
    for (bid, b) in &s.boards {
        let mut have = b.order.clone();
        have.sort();
        let before = have.len();
        have.dedup();
        assert_eq!(have.len(), before, "{} order repeats a task: {:?}", short_id(bid), b.order);
        let want: Vec<Id> = s.tasks.iter().filter(|(_, t)| t.board == *bid).map(|(t, _)| t.clone()).collect();
        assert_eq!(have, want, "{} order is not its task set", short_id(bid));
    }
    for (tid, t) in &s.tasks {
        assert!(s.boards.contains_key(&t.board), "{} on an unknown board", short_id(tid));
    }
}

/// The rules every applied state keeps, written apart from `check_after`.
pub(crate) fn assert_invariants(s: &BoardsState) {
    assert_order_is_the_task_set(s);
    for (tid, t) in &s.tasks {
        for w in &t.waits_for {
            let x = s.tasks.get(w).unwrap_or_else(|| panic!("{} waits for missing {}", short_id(tid), short_id(w)));
            assert_eq!(x.board, t.board, "{} waits across boards", short_id(tid));
            if t.verdict.is_none() {
                assert_ne!(x.verdict, Some(Verdict::Discarded), "{} open, waits for discarded", short_id(tid));
            }
        }
        if s.boards.get(&t.board).is_some_and(|b| b.state == Phase::Finished) {
            assert!(t.verdict.is_some(), "{} open on a finished board", short_id(tid));
        }
    }
    for (bid, b) in &s.boards {
        for w in &b.waits_for {
            assert!(s.boards.contains_key(w), "{} waits for missing board {}", short_id(bid), short_id(w));
        }
    }
    assert_acyclic(s.tasks.iter().map(|(id, t)| (id, &t.waits_for)).collect(), "tasks");
    assert_acyclic(s.boards.iter().map(|(id, b)| (id, &b.waits_for)).collect(), "boards");
}

/// Kahn: peel nodes nothing left waits on; a remainder is a cycle.
fn assert_acyclic(links: BTreeMap<&Id, &Vec<Id>>, what: &str) {
    let mut left = links;
    loop {
        let blocked: BTreeSet<&Id> = left.values().flat_map(|ws| ws.iter()).collect();
        let free: Vec<&Id> = left.keys().filter(|k| !blocked.contains(*k)).copied().collect();
        if free.is_empty() {
            break;
        }
        for k in free {
            left.remove(k);
        }
    }
    assert!(left.is_empty(), "a cycle among {what}: {:?}", left.keys().map(|k| short_id(k)).collect::<Vec<_>>());
}

/// Board 1 in execution with task 10, board 2 in planning.
fn two_boards() -> BoardsState {
    let mut s = BoardsState::default();
    applied(&mut s, vec![board_add(1, "execution"), board_add(2, "planning"), task_add(10, 1)]);
    s
}

#[test]
fn the_empty_state_holds_no_board() {
    let s = BoardsState::default();
    assert_eq!(s.rev, 0);
    assert!(s.boards.is_empty() && s.tasks.is_empty());
    assert_eq!(serde_json::to_string(&s.to_json()).expect("json"), r#"{"boards":{},"rev":0,"tasks":{}}"#);
    assert_eq!(board_fold(&[], &seats()), s);
    assert_eq!(derive(&s), Derived::default());
}

#[test]
fn board_ops_kanban_ops_and_any_other_op_are_skipped_without_a_rev() {
    let mut s = two_boards();
    let before = s.clone();
    let kanban = json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
        "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]});
    assert_eq!(board_fold_one(&mut s, &kanban, &seats()), FoldStep::Skipped);
    let old = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "board_add", "id": id(7), "title": "a", "state": "planning"}]});
    assert_eq!(board_fold_one(&mut s, &old, &seats()), FoldStep::Skipped, "a development board is dropped");
    assert_eq!(board_fold_one(&mut s, &json!({"op": "wiki_patch"}), &seats()), FoldStep::Skipped);
    assert_eq!(s, before);
    // a task_ops package that is not canonical is void, deterministically
    let r = void(&mut s, vec![json!({"act": "board_add", "ref": "x", "title": "a", "state": "planning"})]);
    assert!(r.contains("id missing"), "{r}");
}

#[test]
fn fold_is_deterministic_one_by_one_all_at_once_and_from_a_cached_prefix() {
    let h = vec![
        pkg(vec![board_add(1, "execution"), task_add(10, 1)]),
        json!({"op": "kanban_ops", "summary": "s", "base_rev": 0, "ops": []}),
        json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": []}),
        pkg(vec![close(99, "done")]),
        pkg(vec![close(10, "done"), board_state(1, "finished")]),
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
    assert_eq!(all.rev, 3, "two applied, one void, two skipped");
    assert_eq!(all.boards[&id(1)].state, Phase::Finished);
}

#[test]
fn unknown_and_duplicate_ids_void() {
    let mut s = two_boards();
    for (act, want) in [
        (task_set(99, json!({"title": "x"})), "unknown task"),
        (task_add(11, 99), "unknown board"),
        (board_state(99, "execution"), "unknown board"),
        (rm("task_remove", 99), "unknown task"),
        (rm("board_remove", 99), "unknown board"),
        (close(99, "done"), "unknown task"),
        (mv(99, 1), "unknown task"),
        (mv(10, 99), "unknown board"),
        (place(99, None), "unknown task"),
        (with(task_add(11, 1), json!({"waits_for": ids(&[99])})), "unknown task"),
        (board_set(1, json!({"waits_for": ids(&[99])})), "unknown board"),
        // a task id is not a board, a board id is not a task
        (task_add(11, 10), "unknown board"),
        (task_set(1, json!({"title": "x"})), "unknown task"),
        (with(task_add(11, 1), json!({"waits_for": ids(&[2])})), "unknown task"),
        // duplicates: against the state, across kinds
        (task_add(10, 1), "already exists"),
        (board_add(10, "planning"), "already exists"),
        (task_add(1, 1), "already exists"),
    ] {
        let r = void(&mut s, vec![act.clone()]);
        assert!(r.contains(want), "{act}: {r}");
    }
    let r = void(&mut s, vec![task_add(11, 1), task_add(11, 2)]);
    assert!(r.contains("already exists"), "inside the package: {r}");
}

#[test]
fn a_closed_target_voids_every_act_but_a_removal() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![
            board_add(3, "execution"),
            task_add(11, 1),
            task_add(12, 1),
            task_add(13, 3),
            close(11, "done"),
            close(12, "discarded"),
            close(13, "done"),
            board_state(3, "finished"),
        ],
    );
    for act in [
        task_add(14, 3),
        time_add(14, 3, "2026-12-01T00:00"),
        board_set(3, json!({"title": "x"})),
        board_state(3, "execution"),
        mv(10, 3),
    ] {
        let r = void(&mut s, vec![act.clone()]);
        assert!(r.contains("board finished"), "{act}: {r}");
    }
    for n in [11, 12, 13] {
        for act in [
            task_set(n, json!({"title": "x"})),
            close(n, "done"),
            close(n, "discarded"),
            place(n, None),
            place(n, Some(10)),
            mv(n, 2),
        ] {
            let r = void(&mut s, vec![act.clone()]);
            assert!(r.contains("task closed"), "{act}: {r}");
        }
    }
    // a closed task may still be the place another one goes before
    applied(&mut s, vec![place(10, Some(12))]);
    assert_eq!(order(&s, 1), idv(&[11, 10, 12]));
    // removals apply in that same state
    let mut t = s.clone();
    applied(&mut t, vec![rm("task_remove", 12)]);
    assert!(!t.tasks.contains_key(&id(12)));
    applied(&mut s, vec![rm("board_remove", 3)]);
    assert!(!s.boards.contains_key(&id(3)) && !s.tasks.contains_key(&id(13)));
}

#[test]
fn removal_rules() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 1), task_add(12, 1), close(11, "done"), close(12, "discarded")]);
    let r = void(&mut s, vec![rm("task_remove", 11)]);
    assert!(r.contains("task done"), "{r}");
    // a discarded task goes, and leaves the order
    applied(&mut s, vec![rm("task_remove", 12)]);
    assert!(!s.tasks.contains_key(&id(12)));
    assert_eq!(order(&s, 1), idv(&[10, 11]));
    // an open task goes
    applied(&mut s, vec![task_add(13, 1), rm("task_remove", 13)]);
    assert_eq!(order(&s, 1), idv(&[10, 11]));
    // a board goes with every task, done ones included
    applied(&mut s, vec![rm("board_remove", 1)]);
    assert!(s.tasks.is_empty());
    assert_eq!(s.boards.keys().collect::<Vec<_>>(), vec![&id(2)]);
}

#[test]
fn zero_boards_is_a_valid_state() {
    let mut s = two_boards();
    applied(&mut s, vec![rm("board_remove", 1), rm("board_remove", 2)]);
    assert!(s.boards.is_empty() && s.tasks.is_empty());
    let r = void(&mut s, vec![task_add(10, 1)]);
    assert!(r.contains("unknown board"), "{r}");
    // the last open board may finish
    applied(&mut s, vec![board_add(3, "execution")]);
    applied(&mut s, vec![board_state(3, "finished")]);
    assert_eq!(s.boards[&id(3)].state, Phase::Finished);
}

#[test]
fn only_a_waiting_task_moves_and_its_links_must_stay_inside_its_board() {
    let mut s = two_boards();
    // task 10 is in progress on board 1 (execution)
    assert_eq!(status(&s, 10), TaskStatus::InProgress);
    let r = void(&mut s, vec![mv(10, 2)]);
    assert!(r.contains("not waiting"), "{r}");
    applied(
        &mut s,
        vec![
            task_add(11, 1),
            with(task_add(12, 1), json!({"waits_for": ids(&[11])})),
            with(task_add(13, 1), json!({"waits_for": ids(&[12])})),
        ],
    );
    assert_eq!(status(&s, 12), TaskStatus::Waiting);
    // 12 waits for 11 which stays behind
    let r = void(&mut s, vec![mv(12, 2)]);
    assert!(r.contains("another board"), "{r}");
    // lifting it is not enough while 13, left behind, waits for 12
    let r = void(&mut s, vec![mv(12, 2), task_set(12, json!({"waits_for": []}))]);
    assert!(r.contains("another board"), "{r}");
    // waiting when the package met it: move-then-lift and lift-then-move both apply
    let mut t = s.clone();
    applied(
        &mut t,
        vec![mv(12, 2), task_set(12, json!({"waits_for": []})), task_set(13, json!({"waits_for": []}))],
    );
    assert_eq!(t.tasks[&id(12)].board, id(2));
    applied(
        &mut s,
        vec![task_set(12, json!({"waits_for": []})), task_set(13, json!({"waits_for": []})), mv(12, 2)],
    );
    assert_eq!(s.tasks[&id(12)].board, id(2));
    // a task created earlier in the package counts as waiting
    applied(&mut s, vec![task_add(15, 1), mv(15, 2)]);
    assert_eq!(s.tasks[&id(15)].board, id(2));
    // a task waiting at package start still moves after its board starts running
    applied(&mut s, vec![task_add(14, 2)]);
    applied(&mut s, vec![board_state(2, "execution"), mv(14, 1)]);
    assert_eq!(s.tasks[&id(14)].board, id(1));
}

#[test]
fn an_in_progress_task_cannot_be_made_to_wait_inside_the_package() {
    let mut s = two_boards();
    assert_eq!(status(&s, 10), TaskStatus::InProgress);
    let r = void(&mut s, vec![board_state(1, "planning"), mv(10, 2), board_state(1, "execution")]);
    assert!(r.contains("not waiting"), "{r}");
    let r = void(
        &mut s,
        vec![
            task_add(11, 2),
            task_set(10, json!({"waits_for": ids(&[11])})),
            mv(10, 2),
            task_set(10, json!({"waits_for": []})),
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
            task_add(11, 1),
            with(task_add(12, 1), json!({"waits_for": ids(&[11])})),
            board_add(3, "planning"),
            board_set(2, json!({"waits_for": ids(&[3])})),
        ],
    );
    let r = void(&mut s, vec![rm("task_remove", 10), task_add(10, 1)]);
    assert!(r.contains("removed in this package"), "{r}");
    let r = void(&mut s, vec![rm("board_remove", 3), board_add(3, "planning")]);
    assert!(r.contains("removed in this package"), "{r}");
    // a task removed with its board counts too
    let r = void(&mut s, vec![rm("board_remove", 1), board_add(4, "planning"), task_add(10, 4)]);
    assert!(r.contains("removed in this package"), "{r}");
    // a later package may reuse the id
    applied(&mut s, vec![rm("task_remove", 10)]);
    applied(&mut s, vec![task_add(10, 1)]);
    assert_eq!(order(&s, 1), idv(&[11, 12, 10]), "a reused id lands last");
}

#[test]
fn a_padded_spelling_folds_to_the_canonical_state() {
    let canonical = pkg(vec![board_add(1, "execution"), task_add(10, 1), time_add(11, 1, "2026-12-01T09:00")]);
    let padded = json!({
        "acts": [
            {"waits_for": [], "state": "execution", "details": "", "title": "a", "id": id(1), "act": "board_add"},
            {"waits_for": [], "human": false, "details": "", "preconditions": "", "out_of_scope": "",
             "acceptance": "", "title": "a", "board": id(1), "id": id(10), "act": "task_add"},
            {"waits_for": [], "human": false, "details": "", "at": "2026-12-01T09:00", "title": "a",
             "board": id(1), "id": id(11), "act": "task_add"},
        ],
        "base_rev": 0, "summary": "s", "op": "task_ops"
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
fn a_board_finishes_only_when_every_task_on_it_is_terminal() {
    let mut s = two_boards();
    let r = void(&mut s, vec![board_state(1, "finished")]);
    assert!(r.contains("open task"), "{r}");
    // order inside the package counts
    let r = void(&mut s, vec![board_state(1, "finished"), close(10, "done")]);
    assert!(r.contains("open task"), "{r}");
    applied(&mut s, vec![close(10, "done"), board_state(1, "finished")]);
    // an empty board finishes
    applied(&mut s, vec![board_state(2, "execution"), board_state(2, "finished")]);
}

#[test]
fn a_blocker_cannot_be_discarded_or_removed_while_something_open_waits() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 1), with(task_add(12, 1), json!({"waits_for": ids(&[11])}))]);
    let r = void(&mut s, vec![close(11, "discarded")]);
    assert!(r.contains("discarded"), "{r}");
    let r = void(&mut s, vec![rm("task_remove", 11)]);
    assert!(r.contains("removed"), "{r}");
    // an open task cannot start to wait for a discarded one
    applied(&mut s, vec![task_add(13, 1), close(13, "discarded")]);
    let r = void(&mut s, vec![task_set(12, json!({"waits_for": ids(&[13])}))]);
    assert!(r.contains("discarded"), "{r}");
    // lifted in the same package: fine
    let mut t = s.clone();
    applied(&mut t, vec![close(11, "discarded"), task_set(12, json!({"waits_for": []}))]);
    // a terminal dependent no longer waits: its link to a removed task goes
    applied(&mut s, vec![close(12, "discarded"), rm("task_remove", 11)]);
    assert!(s.tasks[&id(12)].waits_for.is_empty());
    // boards: an open board waiting for a removed open board voids
    applied(&mut s, vec![board_set(2, json!({"waits_for": ids(&[1])}))]);
    let r = void(&mut s, vec![rm("board_remove", 1)]);
    assert!(r.contains("removed"), "{r}");
    // a finished dependent board drops the link
    applied(
        &mut s,
        vec![board_state(2, "execution"), board_state(2, "finished"), rm("board_remove", 1)],
    );
    assert!(s.boards[&id(2)].waits_for.is_empty());
}

#[test]
fn a_removed_finished_board_leaves_no_trace_and_frees_nothing_new() {
    let mut s = BoardsState::default();
    applied(
        &mut s,
        vec![
            board_add(1, "execution"),
            task_add(10, 1),
            board_add(2, "execution"),
            task_add(11, 2),
            with(task_add(12, 2), json!({"waits_for": ids(&[11])})),
            board_add(3, "planning"),
        ],
    );
    applied(
        &mut s,
        vec![
            close(10, "done"),
            board_state(1, "finished"),
            board_set(2, json!({"waits_for": ids(&[1])})),
            board_set(3, json!({"waits_for": ids(&[1])})),
        ],
    );
    let before = derive(&s);
    applied(&mut s, vec![rm("board_remove", 1)]);
    let after = derive(&s);
    let json = serde_json::to_string(&s.to_json()).expect("json");
    for gone in [id(1), id(10)] {
        assert!(!json.contains(&gone), "{gone} left a trace: {json}");
    }
    assert_eq!(after.tasks[&id(11)], before.tasks[&id(11)]);
    assert_eq!(after.tasks[&id(12)], before.tasks[&id(12)]);
    assert_eq!(status(&s, 11), TaskStatus::InProgress);
    assert_eq!(status(&s, 12), TaskStatus::Waiting);
    assert_eq!(after.boards[&id(2)], before.boards[&id(2)]);
}

#[test]
fn a_link_across_boards_voids() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 2)]);
    let r = void(&mut s, vec![with(task_add(12, 1), json!({"waits_for": ids(&[11])}))]);
    assert!(r.contains("another board"), "{r}");
    let r = void(&mut s, vec![task_set(10, json!({"waits_for": ids(&[11])}))]);
    assert!(r.contains("another board"), "{r}");
}

#[test]
fn cycles_void_among_tasks_and_among_boards() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 1), with(task_add(12, 1), json!({"waits_for": ids(&[11])}))]);
    let r = void(&mut s, vec![task_set(11, json!({"waits_for": ids(&[12])}))]);
    assert!(r.contains("cycle"), "{r}");
    let r = void(
        &mut s,
        vec![
            with(task_add(13, 1), json!({"waits_for": ids(&[14])})),
            with(task_add(14, 1), json!({"waits_for": ids(&[13])})),
        ],
    );
    assert!(r.contains("cycle"), "{r}");
    // a time conditional closes a cycle like any task
    let r = void(
        &mut s,
        vec![
            with(time_add(13, 1, "2026-12-01T00:00"), json!({"waits_for": ids(&[12])})),
            task_set(11, json!({"waits_for": ids(&[13])})),
        ],
    );
    assert!(r.contains("cycle"), "{r}");
    // a forward link inside one package is fine
    applied(&mut s, vec![with(task_add(13, 1), json!({"waits_for": ids(&[14])})), task_add(14, 1)]);
    applied(&mut s, vec![board_set(2, json!({"waits_for": ids(&[1])}))]);
    let r = void(&mut s, vec![board_set(1, json!({"waits_for": ids(&[2])}))]);
    assert!(r.contains("cycle"), "{r}");
    let r = void(
        &mut s,
        vec![with(board_add(3, "planning"), json!({"waits_for": ids(&[2])})), board_set(1, json!({"waits_for": ids(&[3])}))],
    );
    assert!(r.contains("cycle"), "{r}");
}

#[test]
fn a_time_conditional_has_title_at_and_waits_for_only_and_closes_done_only() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(9, 1), with(time_add(11, 1, "2026-12-01T00:00"), json!({"waits_for": ids(&[9])}))]);
    assert_eq!(s.tasks[&id(11)].waits_for, idv(&[9]), "it may wait for a task");
    for f in [
        json!({"details": "x"}),
        json!({"acceptance": "x"}),
        json!({"out_of_scope": "x"}),
        json!({"preconditions": "x"}),
        json!({"human": false}),
    ] {
        let r = void(&mut s, vec![task_set(11, f.clone())]);
        assert!(r.contains("time conditional: title, at and waits_for only"), "{f}: {r}");
    }
    let r = void(&mut s, vec![task_set(10, json!({"at": "2026-12-01T00:00"}))]);
    assert!(r.contains("at: time conditional only"), "{r}");
    let r = void(&mut s, vec![close(11, "discarded")]);
    assert!(r.contains("time conditional: done only"), "{r}");
    applied(
        &mut s,
        vec![task_set(11, json!({"title": "b", "at": "2027-01-01T08:30", "waits_for": []}))],
    );
    let t = &s.tasks[&id(11)];
    assert_eq!((t.at().map(fmt_datetime), t.title.as_str(), t.waits_for.len()), (Some("2027-01-01T08:30".into()), "b", 0));
    assert!(t.is_time() && !t.human());
    // a work task may wait for it; the fold reads no clock
    applied(&mut s, vec![task_set(10, json!({"waits_for": ids(&[11])})), close(11, "done")]);
    assert_eq!(status(&s, 11), TaskStatus::Done);
    assert_eq!(status(&s, 10), TaskStatus::InProgress);
    // a move lands it last on the target; it may be the first element of a board
    applied(&mut s, vec![time_add(12, 2, "2026-12-01T00:00"), mv(12, 1)]);
    assert_eq!(order(&s, 1), idv(&[10, 9, 11, 12]));
    applied(&mut s, vec![place(12, Some(10))]);
    assert_eq!(order(&s, 1), idv(&[12, 10, 9, 11]));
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
                path.push(board_state(1, "execution"));
            }
            if from == Phase::Finished {
                path.push(board_state(1, "finished"));
            }
            applied(&mut s, path);
            let st = step(&mut s, vec![board_state(1, to.as_str())]);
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
fn a_waiting_task_may_be_closed_done() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 2)]);
    assert_eq!(status(&s, 11), TaskStatus::Waiting);
    applied(&mut s, vec![close(11, "done")]);
    assert_eq!(status(&s, 11), TaskStatus::Done);
}

#[test]
fn derived_states_follow_board_task_deps_and_board_deps() {
    let mut s = BoardsState::default();
    applied(
        &mut s,
        vec![
            board_add(9, "planning"),
            task_add(10, 9),
            with(task_add(11, 9), json!({"waits_for": ids(&[10])})),
            board_add(1, "execution"),
            task_add(12, 1),
            board_add(2, "execution"),
            task_add(13, 2),
            time_add(14, 2, "2026-12-01T00:00"),
        ],
    );
    let d = derive(&s);
    // a planning board: nothing on it runs
    assert_eq!(d.tasks[&id(10)].status, TaskStatus::Waiting);
    assert!(d.tasks[&id(10)].waits.planning);
    assert_eq!(d.tasks[&id(11)].waits.tasks, idv(&[10]));
    assert_eq!(d.tasks[&id(12)].status, TaskStatus::InProgress);
    assert_eq!(d.tasks[&id(12)].waits, Waits::default());
    assert_eq!(d.tasks[&id(14)].status, TaskStatus::InProgress);
    applied(&mut s, vec![board_state(9, "execution")]);
    assert_eq!(status(&s, 10), TaskStatus::InProgress);
    assert_eq!(status(&s, 11), TaskStatus::Waiting);
    applied(&mut s, vec![close(10, "done")]);
    assert_eq!(status(&s, 10), TaskStatus::Done);
    assert_eq!(status(&s, 11), TaskStatus::InProgress);
    // a new dependency sends an in-progress task back to waiting
    applied(&mut s, vec![task_add(15, 9), task_set(11, json!({"waits_for": ids(&[10, 15])}))]);
    let d = derive(&s);
    assert_eq!(d.tasks[&id(11)].status, TaskStatus::Waiting);
    assert_eq!(d.tasks[&id(11)].waits.tasks, idv(&[15]));
    applied(&mut s, vec![close(15, "discarded"), task_set(11, json!({"waits_for": []}))]);
    assert_eq!(status(&s, 15), TaskStatus::Discarded);
    // board 2 waits for board 1: nothing on 2 runs before 1 is finished
    applied(&mut s, vec![board_set(2, json!({"waits_for": ids(&[1])}))]);
    let d = derive(&s);
    assert_eq!(d.boards[&id(2)], idv(&[1]));
    assert_eq!(d.tasks[&id(13)].status, TaskStatus::Waiting);
    assert_eq!(d.tasks[&id(13)].waits.boards, idv(&[1]));
    assert_eq!(d.tasks[&id(14)].status, TaskStatus::Waiting, "a time conditional follows the rule");
    applied(&mut s, vec![close(12, "done"), board_state(1, "finished")]);
    let d = derive(&s);
    assert!(d.boards[&id(2)].is_empty());
    assert_eq!(d.tasks[&id(13)].status, TaskStatus::InProgress);
    assert_eq!(d.tasks[&id(14)].status, TaskStatus::InProgress);
    // back to planning: the stop signal
    applied(&mut s, vec![board_state(2, "planning")]);
    assert_eq!(status(&s, 13), TaskStatus::Waiting);
}

fn ten_acts() -> Vec<Value> {
    vec![
        board_add(3, "planning"),
        board_set(3, json!({"details": "x"})),
        task_add(30, 3),
        task_set(30, json!({"human": true})),
        task_add(31, 3),
        task_set(31, json!({"waits_for": ids(&[30])})),
        before(task_add(32, 3), 30),
        place(30, None),
        rm("task_remove", 32),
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
    assert_eq!(s.boards[&id(3)].details, "x");
    assert!(s.tasks[&id(30)].human());
    assert!(!s.tasks.contains_key(&id(32)));
    assert_eq!(order(&s, 3), idv(&[31, 30]));
}

#[test]
fn a_stale_base_rev_still_applies() {
    let mut s = two_boards();
    let mut p = pkg(vec![task_add(11, 1)]);
    p["base_rev"] = json!(99);
    assert_eq!(board_fold_one(&mut s, &p, &seats()), FoldStep::Applied);
    let mut p = pkg(vec![task_add(12, 1)]);
    p["replaces"] = json!("7");
    assert_eq!(board_fold_one(&mut s, &p, &seats()), FoldStep::Applied);
}

#[test]
fn precheck_is_the_fold_verdict_and_leaves_the_state() {
    let s = two_boards();
    let before = s.clone();
    let p = pkg(vec![close(10, "discarded"), task_add(10, 1)]);
    let f = board_precheck(&s, &p, &seats()).expect_err("void");
    assert!(f.reason.0.contains("already exists"), "{}", f.reason.0);
    assert_eq!(f.element, Some(id(10)));
    assert_eq!(s, before);
    let ok = pkg(vec![task_add(11, 1)]);
    let next = board_apply(&s, &ok, &seats()).expect("applies");
    let mut folded = s.clone();
    assert_eq!(board_fold_one(&mut folded, &ok, &seats()), FoldStep::Applied);
    assert_eq!(next, folded);
    let mut folded = s.clone();
    assert!(matches!(board_fold_one(&mut folded, &p, &seats()), FoldStep::Void(_)));
}

// ---- the priority order ----

#[test]
fn a_new_task_lands_last_or_before_the_task_it_names() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 1), before(task_add(12, 1), 10)]);
    assert_eq!(order(&s, 1), idv(&[12, 10, 11]));
    // before a task added earlier in the same package
    applied(&mut s, vec![task_add(13, 1), before(task_add(14, 1), 13), before(time_add(15, 1, "2026-12-01T00:00"), 11)]);
    assert_eq!(order(&s, 1), idv(&[12, 10, 15, 11, 14, 13]));
    assert!(order(&s, 2).is_empty());
}

#[test]
fn a_before_on_an_unknown_task_or_another_board_voids() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(20, 2), task_add(11, 1)]);
    for (act, want) in [
        (before(task_add(12, 1), 99), "before: unknown task"),
        (before(task_add(12, 1), 2), "before: unknown task"),
        (before(task_add(12, 1), 20), "before: another board"),
        (place(10, Some(99)), "before: unknown task"),
        (place(10, Some(20)), "before: another board"),
    ] {
        let r = void(&mut s, vec![act.clone()]);
        assert!(r.contains(want), "{act}: {r}");
        assert!(r.starts_with(&short_id(&act["id"].as_str().map(str::to_string).expect("id"))), "names the placed task: {r}");
    }
    // a task removed earlier in the package is unknown
    let r = void(&mut s, vec![rm("task_remove", 11), place(10, Some(11))]);
    assert!(r.contains("before: unknown task"), "{r}");
    // a task moved away earlier in the package is on another board
    applied(&mut s, vec![task_add(13, 2)]);
    let r = void(&mut s, vec![mv(13, 1), place(20, Some(13))]);
    assert!(r.contains("before: another board"), "{r}");
}

#[test]
fn a_place_repositions_and_an_absent_before_means_last() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 1), task_add(12, 1), task_add(13, 1)]);
    assert_eq!(order(&s, 1), idv(&[10, 11, 12, 13]));
    applied(&mut s, vec![place(13, Some(10))]);
    assert_eq!(order(&s, 1), idv(&[13, 10, 11, 12]));
    applied(&mut s, vec![place(13, None)]);
    assert_eq!(order(&s, 1), idv(&[10, 11, 12, 13]));
    applied(&mut s, vec![place(10, Some(13))]);
    assert_eq!(order(&s, 1), idv(&[11, 12, 10, 13]));
    // placing before its own successor changes nothing
    applied(&mut s, vec![place(12, Some(10))]);
    assert_eq!(order(&s, 1), idv(&[11, 12, 10, 13]));
    // a closed task keeps its place
    applied(&mut s, vec![close(12, "done"), close(13, "discarded")]);
    assert_eq!(order(&s, 1), idv(&[11, 12, 10, 13]));
    // a place before itself is refused at the door
    let r = validate_board_wire(&pkg(vec![place(10, Some(10))])).expect_err("itself");
    assert!(r.contains("before names itself"), "{r}");
    let r = validate_board_wire(&pkg(vec![before(task_add(14, 1), 14)])).expect_err("itself");
    assert!(r.contains("before names itself"), "{r}");
}

#[test]
fn a_move_leaves_the_old_order_and_lands_last_on_the_new_board() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(20, 2), task_add(21, 2), task_add(22, 2), task_add(11, 1)]);
    applied(&mut s, vec![mv(21, 1)]);
    assert_eq!(order(&s, 2), idv(&[20, 22]));
    assert_eq!(order(&s, 1), idv(&[10, 11, 21]));
    let r = void(&mut s, vec![mv(20, 2)]);
    assert_eq!(r, format!("{} task_move: same board", short_id(&id(20))));
    // moved, then placed in the same package
    applied(&mut s, vec![mv(22, 1), place(22, Some(10))]);
    assert_eq!(order(&s, 1), idv(&[22, 10, 11, 21]));
    assert_eq!(order(&s, 2), idv(&[20]));
}

#[test]
fn a_removal_cleans_the_order() {
    let mut s = two_boards();
    applied(&mut s, vec![task_add(11, 1), task_add(12, 1), task_add(20, 2)]);
    applied(&mut s, vec![rm("task_remove", 11)]);
    assert_eq!(order(&s, 1), idv(&[10, 12]));
    applied(&mut s, vec![rm("board_remove", 2)]);
    assert!(!s.tasks.contains_key(&id(20)));
    assert_eq!(order(&s, 1), idv(&[10, 12]));
}

fn refused(v: &Value) -> String {
    validate_board_wire(v).expect_err("refused")
}

#[test]
fn the_wire_door_refuses() {
    let ok = task_add(10, 1);
    assert!(validate_board_wire(&pkg(vec![ok.clone()])).is_ok());
    assert!(refused(&json!([])).contains("not an object"));
    assert!(refused(&json!({"op": "kanban_ops"})).contains("task_ops"));
    assert!(refused(&json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": [ok]})).contains("task_ops"));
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
    let at = time_add(11, 1, "2026-12-01T00:00");
    let bad: Vec<(Value, &str)> = vec![
        (json!({"act": "task_split", "id": id(1)}), "unknown act"),
        (json!({"act": "story_add", "id": id(1), "board": id(1), "title": "a"}), "unknown act"),
        (json!({"act": "wait_add", "id": id(1), "board": id(1), "title": "a", "at": "2026-12-01T00:00"}), "unknown act"),
        (json!({"id": id(1)}), "act missing"),
        (with(ok.clone(), json!({"repeat": {"freq": "weekly"}})), "unknown field `repeat`"),
        (task_set(10, json!({"repeat": "weekly"})), "unknown field `repeat`"),
        (with(ok.clone(), json!({"colour": "red"})), "unknown field"),
        (with(ok.clone(), json!({"tasks": []})), "unknown field"),
        (with(ok.clone(), json!({"story": id(3)})), "unknown field"),
        (task_set(20, json!({"state": "done"})), "unknown field"),
        (with(board_add(1, "planning"), json!({"order": []})), "unknown field"),
        (board_set(1, json!({"order": []})), "unknown field"),
        (with(place(10, None), json!({"board": id(1)})), "unknown field"),
        (with(mv(10, 1), json!({"before": id(11)})), "unknown field"),
        (json!({"act": "task_add", "id": id(10), "board": "ABC", "title": "a"}), "not an id"),
        (json!({"act": "task_add", "id": "0123", "board": id(1), "title": "a"}), "not an id"),
        (json!({"act": "task_add", "id": id(10).to_uppercase(), "board": id(1), "title": "a"}), "not an id"),
        (json!({"act": "task_add", "id": id(10), "board": "@x", "title": "a"}), "not an id"),
        (with(ok.clone(), json!({"waits_for": ["@x"]})), "not an id"),
        (with(ok.clone(), json!({"before": "@x"})), "not an id"),
        (with(ok.clone(), json!({"before": 3})), "before"),
        (json!({"act": "task_place", "id": id(10), "before": "x"}), "not an id"),
        (with(ok.clone(), json!({"waits_for": ids(&[10])})), "itself"),
        (with(ok.clone(), json!({"waits_for": ids(&[11, 11])})), "twice"),
        (with(ok.clone(), json!({"title": ""})), "title"),
        (with(ok.clone(), json!({"title": "a\nb"})), "title"),
        (with(ok.clone(), json!({"acceptance": 3})), "acceptance"),
        (with(ok.clone(), json!({"human": "yes"})), "human"),
        (task_set(10, json!({"human": 1})), "human"),
        (time_add(11, 1, "2026-12-01"), "at"),
        (time_add(11, 1, "2026-12-01T00:00:00"), "at"),
        (time_add(11, 1, "2026-12-1T00:00"), "at"),
        (time_add(11, 1, "2026-12-01T00:00Z"), "at"),
        (task_set(11, json!({"at": "2026-13-01T00:00"})), "at"),
        (with(at.clone(), json!({"details": "x"})), "time conditional: title, at and waits_for only"),
        (with(at.clone(), json!({"acceptance": "x"})), "time conditional"),
        (with(at.clone(), json!({"out_of_scope": "x"})), "time conditional"),
        (with(at.clone(), json!({"preconditions": "x"})), "time conditional"),
        (with(at.clone(), json!({"human": true})), "time conditional"),
        (board_add(1, "finished"), "planning or execution"),
        (board_add(1, "done"), "planning or execution"),
        (board_state(1, "running"), "state"),
        (close(10, "success"), "verdict"),
        (task_set(10, json!({})), "names nothing"),
        (board_set(1, json!({"title": null})), "title"),
        (json!({"act": "task_add", "board": id(1), "title": "a"}), "id missing"),
        (with(ok.clone(), json!({"ref": "x"})), "ref"),
        (json!({"act": "task_move", "id": id(10)}), "board missing"),
        (json!({"act": "task_place"}), "id missing"),
        (json!({"act": "task_add", "id": id(10), "title": "a"}), "board missing"),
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
        json!({"act": "task_add", "ref": "t1", "board": "@hot", "title": "one"}),
        json!({"act": "task_add", "id": id(7), "board": "@hot", "title": "two", "waits_for": ["@t1"], "before": "@t1"}),
        json!({"act": "task_add", "ref": "w", "board": "@hot", "title": "w", "at": "2026-12-01T09:00"}),
        json!({"act": "task_set", "id": "@t1", "fields": {"human": true, "waits_for": ["@w"]}}),
        json!({"act": "task_place", "id": "@w", "before": "@t1"}),
        json!({"act": "task_add", "ref": "m", "board": "@hot", "title": "m"}),
        json!({"act": "task_move", "id": "@m", "board": id(1)}),
        json!({"act": "board_set", "id": "@hot", "fields": {"waits_for": [id(1)]}}),
    ]);
    assert!(validate_board_payload(&p).is_ok());
    assert!(validate_board_wire(&p).is_err());
    let c = board_canonicalize(&p, &mut minter()).expect("canonical");
    assert_eq!(c.minted, idv(&[101, 102, 103, 104]), "act order");
    let acts = c.payload["acts"].as_array().expect("acts");
    assert_eq!(acts[0]["id"], json!(id(101)));
    assert_eq!(acts[1]["id"], json!(id(102)));
    assert_eq!(acts[1]["board"], json!(id(101)));
    assert_eq!(acts[2]["id"], json!(id(7)), "a supplied id stays");
    assert_eq!(acts[2]["waits_for"], json!([id(102)]));
    assert_eq!(acts[2]["before"], json!(id(102)));
    assert_eq!(acts[3]["id"], json!(id(103)));
    assert_eq!(acts[4]["id"], json!(id(102)));
    assert_eq!(acts[4]["fields"]["waits_for"], json!([id(103)]));
    assert_eq!(acts[5], json!({"act": "task_place", "before": id(102), "id": id(103)}));
    assert_eq!(acts[7]["id"], json!(id(104)));
    assert!(!c.payload.to_string().contains('@'), "nobody signs a placeholder");
    assert!(!c.payload.to_string().contains("\"ref\""));
    assert!(validate_board_wire(&c.payload).is_ok());
    let mut s = BoardsState::default();
    applied(&mut s, vec![board_add(1, "planning")]);
    assert_eq!(board_fold_one(&mut s, &c.payload, &seats()), FoldStep::Applied);
    assert!(s.tasks[&id(102)].human());
    assert_eq!(order(&s, 101), idv(&[7, 103, 102]));
    assert_eq!(order(&s, 1), idv(&[104]));
    // refusals
    let e = board_canonicalize(&pkg(vec![task_set(10, json!({"waits_for": ["@x"]}))]), &mut minter())
        .expect_err("unresolved");
    assert!(e.contains("unresolved"), "{e}");
    let e = board_canonicalize(&pkg(vec![json!({"act": "task_place", "id": id(10), "before": "@x"})]), &mut minter())
        .expect_err("unresolved");
    assert!(e.contains("unresolved"), "{e}");
    let dup = pkg(vec![
        json!({"act": "board_add", "ref": "a", "title": "x", "state": "planning"}),
        json!({"act": "task_add", "ref": "a", "board": "@a", "title": "y"}),
    ]);
    assert!(board_canonicalize(&dup, &mut minter()).expect_err("dup").contains("twice"));
    let bad_ref = pkg(vec![json!({"act": "task_add", "ref": "A B", "board": id(1), "title": "x"})]);
    assert!(board_canonicalize(&bad_ref, &mut minter()).expect_err("ref").contains("ref"));
    let selfish = pkg(vec![json!({"act": "task_add", "ref": "a", "board": id(1), "title": "x", "before": "@a"})]);
    assert!(board_canonicalize(&selfish, &mut minter()).expect_err("itself").contains("itself"));
    let e = board_canonicalize(&pkg(vec![json!({"act": "task_add", "board": id(1), "title": "x"})]), &mut || {
        Err("rng down".to_string())
    })
    .expect_err("no rng, no id");
    assert!(e.contains("rng down"), "{e}");
}

#[test]
fn the_canonical_bytes_of_a_package_are_pinned() {
    let p = json!({
        "summary": "plan", "base_rev": 3, "replaces": "12", "op": "task_ops",
        "acts": [
            {"state": "planning", "title": "b", "act": "board_add", "ref": "b", "waits_for": [], "details": ""},
            {"title": "one", "board": "@b", "act": "task_add", "ref": "s", "acceptance": "ok", "human": true,
             "details": "d", "out_of_scope": "", "preconditions": "p"},
            {"act": "task_add", "board": "@b", "title": "w", "at": "2026-12-01T09:00", "ref": "w", "before": "@s"},
            {"act": "task_set", "id": "@s", "fields": {"waits_for": ["@w"], "title": "two", "human": false}},
            {"act": "task_close", "verdict": "done", "id": "@w"},
            {"act": "task_place", "id": "@s"},
            {"act": "board_set", "id": "@b", "fields": {"state": "execution", "details": "x"}},
        ]
    });
    let c = board_canonicalize(&p, &mut minter()).expect("canonical");
    let got = serde_json::to_string(&c.payload).expect("json");
    let want = concat!(
        r#"{"acts":["#,
        r#"{"act":"board_add","id":"00000065000000000000000000000000","state":"planning","title":"b"},"#,
        r#"{"acceptance":"ok","act":"task_add","board":"00000065000000000000000000000000","details":"d","human":true,"#,
        r#""id":"00000066000000000000000000000000","preconditions":"p","title":"one"},"#,
        r#"{"act":"task_add","at":"2026-12-01T09:00","before":"00000066000000000000000000000000","#,
        r#""board":"00000065000000000000000000000000","id":"00000067000000000000000000000000","title":"w"},"#,
        r#"{"act":"task_set","fields":{"human":false,"title":"two","waits_for":["00000067000000000000000000000000"]},"id":"00000066000000000000000000000000"},"#,
        r#"{"act":"task_close","id":"00000067000000000000000000000000","verdict":"done"},"#,
        r#"{"act":"task_place","id":"00000066000000000000000000000000"},"#,
        r#"{"act":"board_set","fields":{"details":"x","state":"execution"},"id":"00000065000000000000000000000000"}"#,
        r#"],"base_rev":3,"op":"task_ops","replaces":"12","summary":"plan"}"#
    );
    assert_eq!(got, want);
    let s = board_fold(&[c.payload], &seats());
    let got = serde_json::to_string(&s.to_json()).expect("json");
    let want = concat!(
        r#"{"boards":{"00000065000000000000000000000000":{"details":"x","#,
        r#""order":["00000067000000000000000000000000","00000066000000000000000000000000"],"state":"execution","title":"b"}},"#,
        r#""rev":1,"tasks":{"#,
        r#""00000066000000000000000000000000":{"acceptance":"ok","board":"00000065000000000000000000000000","details":"d","#,
        r#""kind":"work","preconditions":"p","title":"two","waits_for":["00000067000000000000000000000000"]},"#,
        r#""00000067000000000000000000000000":{"at":"2026-12-01T09:00","board":"00000065000000000000000000000000","kind":"time","title":"w","verdict":"done"}}}"#
    );
    assert_eq!(got, want);
}

#[test]
fn a_terminal_task_drops_its_cross_board_link_an_open_one_voids() {
    let mut s = two_boards();
    applied(
        &mut s,
        vec![task_add(11, 2), with(task_add(12, 2), json!({"waits_for": ids(&[11])})), close(12, "done")],
    );
    assert_eq!(status(&s, 11), TaskStatus::Waiting);
    applied(&mut s, vec![mv(11, 1)]);
    assert_eq!(s.tasks[&id(11)].board, id(1));
    assert!(s.tasks[&id(12)].waits_for.is_empty());
    // an open dependent left behind still voids
    applied(&mut s, vec![task_add(13, 2), with(task_add(14, 2), json!({"waits_for": ids(&[13])}))]);
    let r = void(&mut s, vec![mv(13, 1)]);
    assert!(r.contains("another board"), "{r}");
}

#[test]
fn wait_closes_names_each_closed_time_conditional_with_the_at_its_close_meets() {
    let mut s = two_boards();
    applied(&mut s, vec![time_add(20, 1, "2026-12-01T09:00"), time_add(21, 1, "2026-12-02T09:00")]);
    let at = |t: &str| parse_datetime(t).expect("at");
    let p = pkg(vec![
        close(10, "done"),
        task_set(20, json!({"at": "2026-12-05T10:00"})),
        close(20, "done"),
        close(21, "done"),
        time_add(22, 1, "2026-12-07T08:00"),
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
    let later = pkg(vec![close(21, "done"), task_set(21, json!({"at": "2027-01-01T00:00"}))]);
    assert_eq!(wait_closes(&s, &later), vec![(id(21), at("2026-12-02T09:00"))]);
    // pulled in: an existing time conditional keeps its ratified at
    let pulled = pkg(vec![task_set(21, json!({"at": "2026-12-01T00:00"})), close(21, "done")]);
    assert_eq!(wait_closes(&s, &pulled), vec![(id(21), at("2026-12-02T09:00"))]);
    let fresh = pkg(vec![
        time_add(23, 1, "2026-12-09T00:00"),
        task_set(23, json!({"at": "2026-12-01T00:00"})),
        close(23, "done"),
    ]);
    assert_eq!(wait_closes(&s, &fresh), vec![(id(23), at("2026-12-01T00:00"))], "a new one: the at its close meets");
    // acts after a fault are not read
    let faulted = pkg(vec![close(99, "done"), close(20, "done")]);
    assert!(wait_closes(&s, &faulted).is_empty());
    assert!(wait_closes(&s, &json!({"op": "add_note"})).is_empty());
    assert!(wait_closes(&s, &pkg(vec![close(10, "done")])).is_empty());
}

// ---- the dry run and what each element offers ----

fn st_of(packages: Vec<Vec<Value>>) -> BoardsState {
    let applied: Vec<Value> = packages.into_iter().map(pkg).collect();
    board_fold(&applied, &seats())
}

/// `run` (10) in execution with task 1 in progress and task 4 waiting for
/// it; `plan` (20) in planning with task 5; time conditional 6 on `run`;
/// task 7 done and task 9 discarded on `run`; `old` (50) finished with
/// task 8 discarded.
fn offer_fixture() -> BoardsState {
    st_of(vec![
        vec![
            json!({"act": "board_add", "id": id(10), "title": "run", "state": "execution"}),
            json!({"act": "board_add", "id": id(20), "title": "plan", "state": "planning"}),
            json!({"act": "board_add", "id": id(50), "title": "old", "state": "execution"}),
            json!({"act": "task_add", "id": id(1), "board": id(10), "title": "t1"}),
            json!({"act": "task_add", "id": id(4), "board": id(10), "title": "t4", "waits_for": [id(1)]}),
            json!({"act": "task_add", "id": id(5), "board": id(20), "title": "t5"}),
            json!({"act": "task_add", "id": id(6), "board": id(10), "title": "w", "at": "2026-12-01T09:30"}),
            json!({"act": "task_add", "id": id(7), "board": id(10), "title": "t7"}),
            json!({"act": "task_add", "id": id(8), "board": id(50), "title": "t8"}),
            json!({"act": "task_add", "id": id(9), "board": id(10), "title": "t9"}),
        ],
        vec![
            json!({"act": "task_close", "id": id(7), "verdict": "done"}),
            json!({"act": "task_close", "id": id(8), "verdict": "discarded"}),
            json!({"act": "task_close", "id": id(9), "verdict": "discarded"}),
        ],
        vec![json!({"act": "board_set", "id": id(50), "fields": {"state": "finished"}})],
    ])
}

/// Every act kind on every element id, and on an unknown one, each with
/// the offer name it would answer to for an element of that kind.
fn candidates(st: &BoardsState) -> Vec<(Id, String, Value)> {
    let mut ids: Vec<Id> = st.boards.keys().chain(st.tasks.keys()).cloned().collect();
    ids.push(id(999));
    let mut out = Vec::new();
    for e in &ids {
        for s in ["planning", "execution", "finished"] {
            out.push((e.clone(), s.to_string(), json!({"act": "board_set", "id": e, "fields": {"state": s}})));
        }
        out.push((e.clone(), "set".into(), json!({"act": "board_set", "id": e, "fields": {"title": "x"}})));
        out.push((e.clone(), "remove".into(), json!({"act": "board_remove", "id": e})));
        out.push((e.clone(), "task_add".into(), json!({"act": "task_add", "id": id(998), "board": e, "title": "x"})));
        out.push((e.clone(), "task_add".into(), json!({"act": "task_add", "id": id(997), "board": e, "title": "x", "at": "2026-12-01T09:30"})));
        out.push((e.clone(), "set".into(), json!({"act": "task_set", "id": e, "fields": {"title": "x"}})));
        out.push((e.clone(), "place".into(), json!({"act": "task_place", "id": e})));
        for b in st.boards.keys().chain(std::iter::once(&id(999))) {
            out.push((e.clone(), format!("move {b}"), json!({"act": "task_move", "id": e, "board": b})));
        }
        out.push((e.clone(), "done".into(), json!({"act": "task_close", "id": e, "verdict": "done"})));
        out.push((e.clone(), "discarded".into(), json!({"act": "task_close", "id": e, "verdict": "discarded"})));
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
        let kind = kind_of(&dry.state, &el);
        let own_kind = if a == "task_add" { kind == "board" } else { a.starts_with(kind) };
        let pointless = a == "board_set" && dry.state.boards.get(&el).is_some_and(|b| b.state.as_str() == name);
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
        json!({"act": "task_add", "id": id(30), "board": id(10), "title": "new", "before": id(1)}),
        json!({"act": "task_set", "id": id(1), "fields": {"human": true}}),
    ]);
    let dry = board_dry_run(&st, Some(&ok)).expect("canonical");
    assert!(dry.void.is_none());
    assert_eq!(dry.state, board_apply(&st, &ok, &seats()).expect("applies"));
    for acts in [
        vec![json!({"act": "task_close", "id": id(6), "verdict": "discarded"})],
        vec![json!({"act": "task_add", "id": id(31), "board": id(10), "title": "a"}), json!({"act": "task_remove", "id": id(7)})],
        vec![json!({"act": "task_remove", "id": id(1)})],
        vec![json!({"act": "task_place", "id": id(1), "before": id(5)})],
    ] {
        let p = pkg(acts);
        let dry = board_dry_run(&st, Some(&p)).expect("canonical");
        let want = board_precheck(&st, &p, &seats()).expect_err("void");
        assert_eq!(dry.void.map(|f| f.reason), Some(want.reason), "{p}");
    }
    let partial = pkg(vec![
        json!({"act": "task_add", "id": id(31), "board": id(10), "title": "a"}),
        json!({"act": "task_remove", "id": id(7)}),
    ]);
    let dry = board_dry_run(&st, Some(&partial)).expect("canonical");
    assert!(dry.state.tasks.contains_key(&id(31)), "the acts before the fault stay");
    assert!(board_dry_run(&st, Some(&json!({"op": "x"}))).is_err(), "not canonical");
    let none = board_dry_run(&st, None).expect("an empty draft");
    assert_eq!((none.state, none.void), (st.clone(), None));
    // every board removed: zero boards applies
    let all = pkg(vec![
        json!({"act": "board_remove", "id": id(10)}),
        json!({"act": "board_remove", "id": id(20)}),
        json!({"act": "board_remove", "id": id(50)}),
    ]);
    let dry = board_dry_run(&st, Some(&all)).expect("canonical");
    assert!(dry.void.is_none() && dry.state.boards.is_empty());
}

#[test]
fn offers_follow_the_folds_own_rules() {
    let st = offer_fixture();
    let dry = board_dry_run(&st, None).expect("empty");
    let has = |el: &str, a: &str| dry.offers.acts.get(el).is_some_and(|x| x.iter().any(|y| y == a));
    assert!(has(&id(1), "done") && has(&id(1), "discarded") && has(&id(1), "set") && has(&id(1), "place"));
    assert!(!has(&id(1), "task_add"), "a task holds no task");
    assert!(!has(&id(7), "remove") && !has(&id(7), "set") && !has(&id(7), "done") && !has(&id(7), "place"), "a done task stays");
    assert!(has(&id(9), "remove") && !has(&id(9), "place"), "a discarded task goes, it does not move up");
    assert!(has(&id(6), "done") && !has(&id(6), "discarded"), "a time conditional: done only");
    assert!(has(&id(10), "planning") && !has(&id(10), "finished") && !has(&id(10), "execution"), "open tasks block finishing");
    assert!(has(&id(20), "execution") && !has(&id(20), "finished"));
    assert!(has(&id(10), "remove"), "the dry run judges what removal leaves");
    assert!(has(&id(10), "task_add") && has(&id(20), "task_add"));
    assert!(!has(&id(50), "task_add") && !has(&id(50), "set"), "a finished board takes nothing");
    assert_eq!(dry.offers.moves.get(&id(5)), Some(&vec![id(10)]), "a waiting task, to the other open boards");
    assert_eq!(dry.offers.moves.get(&id(4)), Some(&vec![id(20)]));
    assert!(!dry.offers.moves.contains_key(&id(1)), "in progress does not move");
}

/// The fold judges "waiting" on the state the package met.
#[test]
fn a_task_in_progress_is_not_offered_a_move_after_its_board_goes_back_to_planning() {
    let st = offer_fixture();
    let draft = [json!({"act": "board_set", "id": id(10), "fields": {"state": "planning"}})];
    let dry = board_dry_run(&st, Some(&pkg(draft.to_vec()))).expect("canonical");
    assert!(!dry.offers.moves.contains_key(&id(1)));
    assert_offers_cover_the_fold(&st, &draft);
}

/// A task the package creates counts as waiting.
#[test]
fn a_task_added_in_the_draft_on_a_running_board_is_offered_a_move() {
    let st = offer_fixture();
    let draft = [json!({"act": "task_add", "id": id(30), "board": id(10), "title": "new"})];
    let dry = board_dry_run(&st, Some(&pkg(draft.to_vec()))).expect("canonical");
    assert!(dry.offers.moves.get(&id(30)).is_some_and(|m| m.contains(&id(20))));
    assert_offers_cover_the_fold(&st, &draft);
}

#[test]
fn offers_cover_every_act_the_fold_would_apply() {
    let st = offer_fixture();
    for draft in [
        vec![],
        vec![json!({"act": "task_close", "id": id(1), "verdict": "done"})],
        // an id removed in the draft is not free again
        vec![json!({"act": "task_remove", "id": id(5)})],
        // a finished board and a discarded task, removed
        vec![json!({"act": "board_remove", "id": id(50)})],
        vec![json!({"act": "task_remove", "id": id(9)})],
        vec![json!({"act": "board_set", "id": id(10), "fields": {"state": "planning"}})],
        vec![json!({"act": "task_place", "id": id(4), "before": id(1)})],
        vec![json!({"act": "task_move", "id": id(5), "board": id(10)})],
        vec![json!({"act": "task_add", "id": id(40), "board": id(20), "title": "n", "before": id(5)})],
    ] {
        assert_offers_cover_the_fold(&st, &draft);
    }
    // a closed task and a finished board take no act: the draft voids at
    // that act and nothing is offered behind it
    for act in [
        json!({"act": "task_set", "id": id(9), "fields": {"title": "x"}}),
        json!({"act": "board_set", "id": id(50), "fields": {"title": "x"}}),
    ] {
        let dry = board_dry_run(&st, Some(&pkg(vec![act]))).expect("canonical");
        assert!(dry.void.is_some() && dry.offers.acts.is_empty());
    }
}

// ---- differential: the fold against an independent act application ----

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

/// An id from a small pool: ids the fixtures use and free ones.
fn pool_id(r: &mut Lcg) -> String {
    id(*r.pick(&[1u32, 4, 5, 6, 7, 8, 9, 10, 20, 30, 31, 32, 50]))
}

fn gen_act(r: &mut Lcg) -> Value {
    let state = |r: &mut Lcg| *r.pick(&["planning", "execution", "finished"]);
    let waits = |r: &mut Lcg| (0..r.below(3)).map(|_| pool_id(r)).collect::<Vec<_>>();
    match r.below(11) {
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
        2 | 3 => {
            let mut a = json!({"act": "task_add", "id": pool_id(r), "board": pool_id(r), "title": "s", "waits_for": waits(r)});
            if r.below(3) == 0 { a["at"] = json!("2026-12-01T09:30"); }
            if r.below(2) == 0 { a["before"] = json!(pool_id(r)); }
            a
        }
        4 => {
            let mut f = Map::new();
            match r.below(5) {
                0 => { f.insert("title".into(), "x".into()); }
                1 => { f.insert("acceptance".into(), "a".into()); }
                2 => { f.insert("at".into(), "2026-12-02T10:00".into()); }
                3 => { f.insert("human".into(), (r.below(2) == 0).into()); }
                _ => { f.insert("waits_for".into(), json!(waits(r))); }
            }
            json!({"act": "task_set", "id": pool_id(r), "fields": f})
        }
        5 => json!({"act": "task_move", "id": pool_id(r), "board": pool_id(r)}),
        6 => json!({"act": "task_close", "id": pool_id(r), "verdict": *r.pick(&["done", "discarded"])}),
        7 => {
            if r.below(3) == 0 {
                json!({"act": "task_place", "id": pool_id(r)})
            } else {
                json!({"act": "task_place", "id": pool_id(r), "before": pool_id(r)})
            }
        }
        8 => json!({"act": "task_remove", "id": pool_id(r)}),
        9 => json!({"act": "task_place", "id": pool_id(r), "before": pool_id(r)}),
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
    assert_invariants(st);
    new_step
}

#[test]
fn the_fold_agrees_with_the_oracle_on_generated_packages_and_keeps_the_order() {
    let mut r = Lcg(0x5eed_0007);
    let (mut applied, mut reasons, mut reordered) = (0, BTreeSet::new(), 0);
    for round in 0..1500 {
        let mut st = if round % 2 == 0 { offer_fixture() } else { BoardsState::default() };
        for _ in 0..8 {
            let n = if r.below(3) == 0 { 2 + r.below(3) } else { 1 };
            let p = pkg((0..n).map(|_| gen_act(&mut r)).collect());
            let orders: Vec<Vec<Id>> = st.boards.values().map(|b| b.order.clone()).collect();
            match assert_same(&mut st, &p) {
                FoldStep::Applied => {
                    applied += 1;
                    let now: Vec<Vec<Id>> = st.boards.values().map(|b| b.order.clone()).collect();
                    reordered += usize::from(now != orders);
                }
                FoldStep::Void(v) => {
                    reasons.insert(v.0.split_once(' ').map_or(v.0.clone(), |(_, rest)| rest.to_string()));
                }
                FoldStep::Skipped => {}
            }
        }
    }
    assert!(applied > 500, "{applied} of 12000 applied");
    assert!(reordered > 200, "{reordered} applied packages changed an order");
    for want in ["before: unknown task", "before: another board", "task not waiting", "task closed", "task done", "task_move: same board"] {
        assert!(reasons.contains(want), "{want} never generated: {reasons:?}");
    }
    assert!(reasons.len() > 15, "{reasons:?}");
}

#[test]
fn the_fold_agrees_with_the_oracle_on_the_order_rules() {
    let task = |n: u32, b: &str| json!({"act": "task_add", "id": id(n), "board": b, "title": "s"});
    let cases: Vec<Vec<Value>> = vec![
        // two acts that each fault; the first reason wins
        vec![json!({"act": "task_close", "id": id(77), "verdict": "done"}), json!({"act": "board_remove", "id": id(78)})],
        // one act with two applicable faults
        vec![json!({"act": "task_close", "id": id(7), "verdict": "discarded"})],
        vec![json!({"act": "task_close", "id": id(9), "verdict": "done"})],
        vec![json!({"act": "task_move", "id": id(7), "board": id(77)})],
        vec![json!({"act": "task_move", "id": id(8), "board": id(50)})],
        vec![json!({"act": "task_set", "id": id(7), "fields": {"at": "2026-12-02T10:00"}})],
        vec![json!({"act": "task_set", "id": id(6), "fields": {"details": "x"}})],
        vec![json!({"act": "task_add", "id": id(1), "board": id(77), "title": "s"})],
        vec![json!({"act": "task_add", "id": id(40), "board": id(77), "title": "s", "before": id(77)})],
        vec![json!({"act": "task_add", "id": id(40), "board": id(50), "title": "s", "before": id(5)})],
        vec![json!({"act": "task_place", "id": id(7), "before": id(77)})],
        vec![json!({"act": "task_place", "id": id(77), "before": id(1)})],
        vec![json!({"act": "board_set", "id": id(77), "fields": {"state": "finished"}})],
        vec![json!({"act": "board_set", "id": id(10), "fields": {"state": "finished"}})],
        vec![json!({"act": "task_set", "id": id(1), "fields": {"title": "x"}}), json!({"act": "task_close", "id": id(1), "verdict": "done"}), json!({"act": "task_set", "id": id(1), "fields": {"title": "y"}})],
        // a task created in the package, then moved and placed
        vec![task(40, &id(10)), json!({"act": "task_move", "id": id(40), "board": id(20)}), json!({"act": "task_place", "id": id(40), "before": id(5)})],
        vec![task(40, &id(10)), json!({"act": "task_move", "id": id(40), "board": id(20)}), json!({"act": "task_place", "id": id(40), "before": id(1)})],
        // an id removed, then reused
        vec![json!({"act": "task_remove", "id": id(5)}), task(5, &id(10))],
        vec![json!({"act": "task_remove", "id": id(5)}), json!({"act": "task_place", "id": id(1), "before": id(5)})],
        // a same-state board_set is a no-op
        vec![json!({"act": "board_set", "id": id(10), "fields": {"state": "execution"}})],
        // a terminal task's link across boards is dropped, an open one's voids
        vec![json!({"act": "task_set", "id": id(4), "fields": {"waits_for": [id(5)]}})],
        vec![json!({"act": "task_close", "id": id(4), "verdict": "discarded"}), json!({"act": "task_move", "id": id(5), "board": id(10)}), json!({"act": "board_remove", "id": id(20)})],
        vec![json!({"act": "task_move", "id": id(4), "board": id(20)})],
        // onto its own board: waiting, in progress, created in the package
        vec![json!({"act": "task_move", "id": id(5), "board": id(20)})],
        vec![json!({"act": "task_move", "id": id(1), "board": id(10)})],
        vec![task(40, &id(10)), json!({"act": "task_move", "id": id(40), "board": id(10)})],
        vec![json!({"act": "board_remove", "id": id(10)}), json!({"act": "board_remove", "id": id(20)}), json!({"act": "board_remove", "id": id(50)})],
    ];
    for acts in cases {
        let mut st = offer_fixture();
        assert_same(&mut st, &pkg(acts));
    }
}

/// A package-wide fault shows the state after all acts as the acts left
/// it - not half cleaned by the checks after.
#[test]
fn a_package_wide_fault_shows_the_acts_untouched_by_the_after_checks() {
    let st = st_of(vec![
        vec![
            json!({"act": "board_add", "id": id(10), "title": "run", "state": "execution"}),
            json!({"act": "task_add", "id": id(1), "board": id(10), "title": "x"}),
            json!({"act": "task_add", "id": id(2), "board": id(10), "title": "y", "waits_for": [id(1)]}),
            json!({"act": "task_add", "id": id(3), "board": id(10), "title": "d", "waits_for": [id(1)]}),
        ],
        vec![json!({"act": "task_close", "id": id(3), "verdict": "done"})],
    ]);
    let dry = board_dry_run(&st, Some(&pkg(vec![json!({"act": "task_remove", "id": id(1)})]))).expect("canonical");
    assert_eq!(dry.void.map(|f| f.reason.0), Some(format!("{} waits for removed {}", short_id(&id(2)), short_id(&id(1)))));
    assert_eq!(dry.state.tasks[&id(2)].waits_for, [id(1)]);
    assert_eq!(dry.state.tasks[&id(3)].waits_for, [id(1)], "the done task's link as the acts left it");
    assert_eq!(dry.state.boards[&id(10)].order, idv(&[2, 3]), "the order as the acts left it");
    assert_eq!(dry.state.rev, st.rev, "a void package moves no rev in the dry run");
}

/// After an act that faults, any act appended still faults behind it:
/// nothing is offered until the draft is undone.
#[test]
fn an_act_fault_offers_nothing() {
    let st = offer_fixture();
    let dry = board_dry_run(&st, Some(&pkg(vec![json!({"act": "task_close", "id": id(77), "verdict": "done"})]))).expect("canonical");
    assert!(dry.void.is_some());
    assert!(dry.offers.acts.is_empty() && dry.offers.moves.is_empty(), "{:?}", dry.offers);
    let wide = board_dry_run(&st, Some(&pkg(vec![json!({"act": "task_remove", "id": id(1)})]))).expect("canonical");
    assert!(wide.void.is_some() && !wide.offers.acts.is_empty(), "a package-wide fault can still be repaired by a later act");
}
