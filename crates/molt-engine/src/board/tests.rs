//! Board keystones (`docs_archive/robo_scrum/board_graph.md` §3): both doors, the
//! precheck, the fold cache, the void marker and the card's lines.

use molt_core::board_fold::short_id;
use molt_core::board_review::WOULD_VOID_PREFIX;
use molt_core::board_view::BoardView;
use molt_core::wake::WakeAction;
use molt_core::{ChainChange, EventEnvelope, MoltError, ProposalId, Reply, Surface, WorkspaceEvent};
use serde_json::{json, Value};

use crate::chain::test_support::{genesis_seat, Builder};

fn id(n: u32) -> String {
    format!("{n:08x}{}", "0".repeat(24))
}

fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

/// The board the tests put their tasks on; no board exists by default.
const G: u32 = 0xb0;

fn g() -> String {
    id(G)
}

fn board_add() -> Value {
    json!({"act": "board_add", "id": g(), "title": "g", "state": "planning"})
}

fn task(n: u32, board: &str, title: &str) -> Value {
    json!({"act": "task_add", "id": id(n), "board": board, "title": title})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "task_close", "id": id(n), "verdict": verdict})
}

fn run(board: &str) -> Value {
    json!({"act": "board_set", "id": board, "fields": {"state": "execution"}})
}

fn republic() -> Builder {
    Builder::new_with_features(&["a", "b", "c"], 2, &["quests"], false)
}

fn seat(member: &str, b: &Builder) -> crate::State {
    genesis_seat(member, b, b.blocks.clone())
}

/// Seal `payload` as applied proposal `pid` on the builder's chain.
fn commit(b: &mut Builder, pid: u64, payload: Value) -> molt_core::ChainBlock {
    b.commit(
        ChainChange::Applied {
            proposal_id: pid,
            surface: Surface::Quests,
            payload,
        },
        &["a", "b"],
    )
}

fn read(s: &mut crate::State) -> BoardView {
    s.refresh_board_cache();
    let v = s
        .snapshot(Surface::Quests, None, None)
        .board
        .expect("the quests read carries the board");
    serde_json::from_value(v).expect("a BoardView")
}

fn wire(s: &mut crate::State, seq: u64, pid: u64, payload: Value) {
    let env = EventEnvelope {
        prev_seq: 0,
        seq,
        ts: 1,
        by: "a".to_string(),
        body: WorkspaceEvent::Proposed {
            id: ProposalId(pid),
            surface: Surface::Quests,
            payload,
        },
    };
    s.cmd_net_delivered("a".to_string(), env, None)
        .expect("a wire drop acks, never errors");
}

#[test]
fn only_a_canonical_package_passes_the_wire_door() {
    let b = republic();
    let mut s = seat("b", &b);
    let g = &g();
    let drops = [
        json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
               "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]}),
        json!({"op": "board_ops", "summary": "s", "base_rev": 0,
               "acts": [{"act": "story_add", "id": id(1), "board": g, "title": "a"}]}),
        pkg(vec![json!({"act": "task_add", "ref": "x", "board": g, "title": "a"})]),
        pkg(vec![json!({"act": "task_close", "id": "@x", "verdict": "done"})]),
        pkg(vec![json!({"act": "task_add", "board": g, "title": "a"})]),
        json!({"op": "other", "title": "t"}),
    ];
    for (i, p) in drops.iter().enumerate() {
        let pid = 100 + u64::try_from(i).expect("small");
        wire(&mut s, pid, pid, p.clone());
        assert!(!s.proposals.contains_key(&pid), "{p}");
    }
    wire(&mut s, 200, 200, pkg(vec![board_add(), task(1, g, "a")]));
    assert!(s.proposals.contains_key(&200), "a canonical package is recorded");
}

#[test]
fn the_propose_door_mints_ids_and_resolves_refs() {
    let b = republic();
    let mut s = seat("b", &b);
    let payload = pkg(vec![
        json!({"act": "board_add", "ref": "x", "title": "a", "state": "planning"}),
        json!({"act": "task_add", "ref": "one", "board": "@x", "title": "one"}),
        json!({"act": "task_add", "ref": "two", "board": "@x", "title": "two", "waits_for": ["@one"], "before": "@one"}),
    ]);
    let Reply::Proposed { id: pid, minted, .. } =
        s.cmd_propose(Surface::Quests, payload).expect("propose")
    else {
        panic!("not a Proposed reply");
    };
    assert_eq!(minted.len(), 3, "board, two tasks");
    assert!(minted.iter().all(|m| m.len() == 32), "{minted:?}");
    let recorded = &s.proposals.get(&pid.0).expect("card").payload;
    assert_eq!(recorded["op"], json!("task_ops"));
    assert_eq!(recorded["acts"][0]["id"], json!(minted[0]));
    assert_eq!(recorded["acts"][1]["board"], json!(minted[0]));
    assert_eq!(recorded["acts"][2]["waits_for"], json!([minted[1]]));
    assert_eq!(recorded["acts"][2]["before"], json!(minted[1]));
    assert!(s.board_wire_check(recorded).is_ok(), "what is signed passes the wire door");
}

#[test]
fn the_propose_door_refuses_a_bad_shape_and_what_would_void_now() {
    let b = republic();
    let mut s = seat("b", &b);
    let shape = s
        .cmd_propose(Surface::Quests, pkg(vec![close(9, "maybe")]))
        .expect_err("bad verdict");
    assert!(matches!(&shape, MoltError::BadPayload(m) if m.contains("verdict")), "{shape}");
    let void = s
        .cmd_propose(Surface::Quests, pkg(vec![close(9, "done")]))
        .expect_err("unknown task");
    assert!(matches!(&void, MoltError::BadPayload(m) if m.contains("unknown task")), "{void}");
    let no_board = s
        .cmd_propose(Surface::Quests, pkg(vec![task(1, &g(), "a")]))
        .expect_err("no board exists by default");
    assert!(matches!(&no_board, MoltError::BadPayload(m) if m.contains("unknown board")), "{no_board}");
    for old in [
        json!({"op": "kanban_ops", "summary": "s", "base_rev": 0, "ops": []}),
        json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": [{"act": "board_add", "title": "a", "state": "planning"}]}),
        pkg(vec![json!({"act": "story_add", "board": g(), "title": "a"})]),
    ] {
        let e = s.cmd_propose(Surface::Quests, old.clone()).expect_err("an old op or act");
        assert!(matches!(e, MoltError::BadPayload(_)), "{old}");
    }
    assert!(s.proposals.is_empty(), "nothing was minted");
}

#[test]
fn a_pending_package_renders_its_acts_and_says_when_it_would_void() {
    let mut b = republic();
    let g = &g();
    commit(&mut b, 1, pkg(vec![board_add(), task(1, g, "one"), task(2, g, "two")]));
    let mut s = seat("b", &b);
    let pid = crate::chain::test_support::propose(
        &mut s,
        Surface::Quests,
        pkg(vec![
            json!({"act": "task_set", "id": id(1), "fields": {"title": "uno"}}),
            json!({"act": "task_place", "id": id(2), "before": id(1)}),
        ]),
    );
    s.refresh_board_cache();
    let card = s.proposals.get(&pid).cloned().expect("card");
    let v = s.view(pid, &card);
    assert_eq!(
        v.rendered,
        [
            format!("set task {} one: title uno", short_id(&id(1))),
            format!("place task {} two: before {} uno", short_id(&id(2)), short_id(&id(1))),
        ]
    );
    assert!(v.advisories.is_empty(), "applies cleanly");

    let gone = commit(&mut b, 2, pkg(vec![close(1, "discarded")]));
    s.receive_block(gone);
    s.refresh_board_cache();
    let card = s.proposals.get(&pid).cloned().expect("card");
    assert_eq!(
        s.view(pid, &card).advisories,
        [format!("{WOULD_VOID_PREFIX}{} task closed", short_id(&id(1)))]
    );
}

/// The draft's dry run - the board after the package, nothing proposed;
/// a void one shows the prefix that applies and says why.
#[test]
fn a_preview_shows_the_board_after_the_package_and_why_it_would_void() {
    let mut b = republic();
    let g = &g();
    commit(&mut b, 1, pkg(vec![board_add(), task(1, g, "one")]));
    let mut s = seat("b", &b);
    let preview = |s: &mut crate::State, acts: Vec<Value>| match s.handle(molt_core::Command::BoardPreview { payload: pkg(acts) }) {
        Ok(Reply::BoardPreview { view, advisories, .. }) => (view, advisories),
        other => panic!("not a preview: {other:?}"),
    };
    let cards = s.proposals.len();
    let first = json!({"act": "task_add", "id": id(2), "board": g, "title": "zero", "before": id(1)});
    let (view, advisories) = preview(&mut s, vec![first, task(3, g, "two")]);
    assert!(advisories.is_empty(), "{advisories:?}");
    let titles: Vec<&str> = view.tasks.iter().map(|x| x.title.as_str()).collect();
    assert_eq!(titles, ["zero", "one", "two"], "in the voted order");
    assert_eq!(view.tasks.iter().map(|t| t.rank).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(view.boards[0].order, [id(2), id(1), id(3)]);
    assert_eq!(s.proposals.len(), cards, "nothing proposed");

    let (view, advisories) = preview(&mut s, vec![task(3, g, "two"), close(9, "done")]);
    assert_eq!(advisories, [format!("{WOULD_VOID_PREFIX}{} unknown task", short_id(&id(9)))]);
    assert_eq!(view.tasks.len(), 2, "the prefix that applies");
    let (view, _) = preview(&mut s, vec![close(9, "done")]);
    assert_eq!(view, read(&mut s), "nothing applies: the board as it is");
    let (_, advisories) = preview(&mut s, vec![json!({"act": "task_place", "id": id(1), "before": id(9)})]);
    assert_eq!(advisories, [format!("{WOULD_VOID_PREFIX}{} before: unknown task", short_id(&id(1)))]);
    assert!(s.handle(molt_core::Command::BoardPreview { payload: json!({"op": "x"}) }).is_err(), "a bad shape");
}

#[test]
fn a_voided_package_leaves_the_board_unchanged_on_every_node_and_names_its_reason() {
    let g = &g();
    let mut b = republic();
    let first = commit(&mut b, 1, pkg(vec![board_add(), task(1, g, "a")]));
    let dup = commit(&mut b, 2, pkg(vec![task(2, g, "b"), task(1, g, "again")]));
    let mut views = Vec::new();
    for m in ["a", "b", "c"] {
        let mut s = seat(m, &republic());
        s.receive_block(first.clone());
        let before = read(&mut s);
        s.receive_block(dup.clone());
        let after = read(&mut s);
        assert_eq!(after.rev, 2, "a void package still counts");
        assert_eq!(after.tasks, before.tasks, "and changes nothing else");
        assert_eq!(after.boards, before.boards);
        let snap = s.snapshot(Surface::Quests, None, None);
        let row = snap.accepted.iter().find(|v| v.id.0 == 2).expect("accepted row");
        assert!(row.void.as_deref().is_some_and(|r| r.contains("already exists")), "{:?}", row.void);
        let ok = snap.accepted.iter().find(|v| v.id.0 == 1).expect("accepted row");
        assert_eq!(ok.void, None);
        views.push(after);
    }
    assert!(views.windows(2).all(|w| w[0] == w[1]), "the same board on every node");
}

#[test]
fn the_fold_cache_equals_a_fresh_fold_after_every_block() {
    let g = &g();
    let mut b = republic();
    let mut s = seat("b", &b);
    let packages = [
        pkg(vec![board_add(), task(1, g, "a")]),
        pkg(vec![run(g)]),
        pkg(vec![task(2, g, "b"), task(1, g, "again")]),
        pkg(vec![close(1, "done")]),
        pkg(vec![close(1, "done")]),
        pkg(vec![task(3, g, "c"), json!({"act": "task_place", "id": id(3), "before": id(1)})]),
    ];
    for (i, p) in packages.into_iter().enumerate() {
        let block = commit(&mut b, 1 + u64::try_from(i).expect("small"), p);
        s.receive_block(block);
        let warm = read(&mut s);
        let cold = s.fold_boards();
        let c = s.board_cache.as_ref().expect("the cache is kept warm");
        assert_eq!(c.boards, cold.boards, "block {i}: the extension drifted");
        assert_eq!(c.void, cold.void, "block {i}");
        assert_eq!((c.legacy, c.chain), (cold.legacy, cold.chain), "block {i}");
        let saved = s.board_cache.take();
        assert_eq!(s.board_read(), warm, "block {i}: the cold read drifted");
        s.board_cache = saved;
    }
    let c = s.board_cache.as_ref().expect("warm");
    assert_eq!(c.boards.rev, 6);
    assert_eq!(c.void.keys().copied().collect::<Vec<_>>(), [3, 5], "the dup add and the second close voided");
    assert_eq!(c.boards.boards[g].order, [id(3), id(1)]);
}

/// No board exists by default: a fresh republic reads zero boards, and a
/// Kanban or development-build `board_ops` entry is skipped, not void.
#[test]
fn a_republic_starts_without_a_board_and_old_board_blocks_are_skipped() {
    let mut b = republic();
    let kanban = json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
        "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]});
    let board_ops = json!({"op": "board_ops", "summary": "s", "base_rev": 0,
        "acts": [{"act": "board_add", "id": id(5), "title": "old", "state": "execution"}]});
    let mut fresh = seat("b", &b);
    let v = read(&mut fresh);
    assert_eq!((v.rev, v.boards.len(), v.tasks.len()), (0, 0, 0), "no board by default");
    assert!(fresh.read_actions().is_empty());
    commit(&mut b, 1, kanban.clone());
    commit(&mut b, 2, kanban);
    commit(&mut b, 3, board_ops);
    let mut s = seat("b", &b);
    assert_eq!(s.chain.head.as_ref().expect("verified").height, 3);
    let v = read(&mut s);
    assert_eq!(v.rev, 0, "an old entry is skipped, not void");
    assert!(v.boards.is_empty() && v.tasks.is_empty(), "{v:?}");
    assert!((1..=3).all(|p| s.board_void(p).is_none()));

    s.receive_block(commit(&mut b, 4, pkg(vec![board_add(), task(2, &g(), "a")])));
    let v = read(&mut s);
    assert_eq!(v.rev, 1);
    assert_eq!(v.tasks.iter().map(|x| x.id.clone()).collect::<Vec<_>>(), [id(2)]);
}

#[test]
fn read_actions_lists_votes_tasks_in_progress_and_pokes() {
    let g = &g();
    let mut b = republic();
    commit(
        &mut b,
        1,
        pkg(vec![
            board_add(),
            run(g),
            task(1, g, "one"),
            json!({"act": "task_add", "id": id(2), "board": g, "title": "two", "waits_for": [id(1)]}),
            json!({"act": "task_add", "id": id(3), "board": g, "title": "w", "at": "2999-01-01T00:00"}),
        ]),
    );
    let mut a = seat("a", &b);
    let mut s = seat("b", &b);
    s.session.settings.poke_enabled = true;
    let pid = crate::chain::test_support::propose(&mut a, Surface::Quests, pkg(vec![close(1, "done")]));
    let card = a.proposals.get(&pid).cloned().expect("card");
    s.proposals.insert(pid, card);
    s.wake.proposed_at.insert(pid, 5);
    s.presence.clock_override = Some(10);
    let me = s.member();
    s.receive_poke("a", &me);
    let task_one = WakeAction::Task { task: id(1), board: g.to_string(), title: "one".to_string() };
    assert_eq!(
        s.read_actions(),
        [
            WakeAction::Vote { proposal: pid, surface: Surface::Quests, since: 5, external: false },
            task_one.clone(),
            WakeAction::Poke { by: "a".to_string(), since: 10 },
        ],
        "task two waits; a time conditional not yet due is no action"
    );
    match s.handle(molt_core::Command::ReadActions).expect("read") {
        Reply::Actions { actions } => assert!(actions.contains(&task_one), "{actions:?}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_workspace_with_kanban_cards_and_blocks_survives_a_reopen() {
    let mut b = republic();
    let kanban = |n: u32| {
        json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
            "ops": [{"act": "add", "id": id(n), "creator": "a", "title": "t", "assignees": ["a"]}]})
    };
    commit(&mut b, 1, kanban(1));
    let (mut s, _tmp, dir) = crate::tests::stored_chain_signer(&b, "b", &["a", "b", "c"]);
    let seq = s.next_seq;
    s.record(EventEnvelope {
        prev_seq: 0,
        seq,
        ts: 1,
        by: "a".to_string(),
        body: WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Quests, payload: kanban(2) },
    });
    for snapshot in [false, true] {
        s = crate::tests::reopen_chain_signer(s, &dir, &b, "b", snapshot);
        let card = s.proposals.get(&7).cloned().expect("the old card is back");
        s.refresh_board_cache();
        let v = s.view(7, &card);
        assert!(v.rendered.is_empty() && v.advisories.is_empty(), "{v:?}");
        match s.handle(molt_core::Command::LIST_ALL_PROPOSALS) {
            Ok(Reply::Proposals { .. }) => {}
            other => panic!("{other:?}"),
        }
        let view = read(&mut s);
        assert_eq!(view.rev, 0);
        assert!(view.boards.is_empty());
        assert!(s.board_void(1).is_none());
    }
}

/// With no acts the preview is the board as it stands and what each
/// element offers, judged by the fold's own checks; with no board too.
#[test]
fn an_empty_preview_carries_the_offers() {
    let empty = json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": []});
    let preview = |s: &mut crate::State| {
        let Reply::BoardPreview { view, advisories, offers, refusals } =
            s.handle(molt_core::Command::BoardPreview { payload: empty.clone() }).expect("a preview")
        else {
            panic!("not a preview");
        };
        (view, advisories, offers, refusals)
    };
    let mut none = seat("b", &republic());
    let (view, advisories, offers, refusals) = preview(&mut none);
    assert!(view.boards.is_empty() && advisories.is_empty() && refusals.is_empty());
    assert!(offers.acts.is_empty(), "no board, nothing offered");

    let mut b = republic();
    let g = &g();
    commit(&mut b, 1, pkg(vec![board_add(), task(1, g, "one"), close(1, "done"), task(2, g, "two")]));
    let mut s = seat("b", &b);
    let (view, advisories, offers, _) = preview(&mut s);
    assert_eq!(view, read(&mut s));
    assert!(advisories.is_empty());
    assert!(offers.acts.get(g).is_some_and(|a| a.iter().any(|x| x == "execution")));
    assert!(!offers.acts.get(&id(1)).is_some_and(|a| a.iter().any(|x| x == "remove")), "a done task stays");
    assert!(offers.acts.get(&id(2)).is_some_and(|a| a.iter().any(|x| x == "place")), "{offers:?}");
}

/// A draft saved for another workspace than the open one is dropped; the
/// load names the workspace it answers for.
#[test]
fn a_board_draft_for_another_workspace_is_dropped() {
    let b = republic();
    let mut s = seat("b", &b);
    s.session.active_workspace = "w1".to_string();
    s.handle(molt_core::Command::BoardDraftSave { draft: "x".into(), workspace: "w1".into() }).expect("saved");
    s.handle(molt_core::Command::BoardDraftSave { draft: "y".into(), workspace: "w2".into() }).expect("dropped, not refused");
    match s.handle(molt_core::Command::BoardDraftLoad).expect("load") {
        Reply::BoardDraft { draft, workspace } => assert_eq!((draft.as_str(), workspace.as_str()), ("x", "w1")),
        other => panic!("{other:?}"),
    }
}

/// The engine keeps the draft opaque: one written by the old model loads
/// back as it was, and its acts are refused at both doors, never proposed.
#[test]
fn an_old_model_draft_is_kept_opaque_and_its_acts_never_propose() {
    let b = republic();
    let mut s = seat("b", &b);
    s.session.active_workspace = "w1".to_string();
    let old = json!({"v": 1, "base_rev": 0, "replaces": null,
        "acts": [{"act": "story_add", "ref": "s", "board": "00000000000000000000000000000000", "title": "a",
                  "tasks": [{"title": "t"}]}]});
    s.handle(molt_core::Command::BoardDraftSave { draft: old.to_string(), workspace: "w1".into() }).expect("saved");
    match s.handle(molt_core::Command::BoardDraftLoad).expect("load") {
        Reply::BoardDraft { draft, .. } => assert_eq!(draft, old.to_string()),
        other => panic!("{other:?}"),
    }
    let acts = old["acts"].clone();
    for op in ["task_ops", "board_ops"] {
        let p = json!({"op": op, "summary": "s", "base_rev": 0, "acts": acts});
        assert!(s.handle(molt_core::Command::BoardPreview { payload: p.clone() }).is_err(), "{op}");
        assert!(s.cmd_propose(Surface::Quests, p).is_err(), "{op}");
    }
    assert!(s.proposals.is_empty());
}

/// A package too large for the relays is refused before the fold runs
/// over it: the board as it stands, no void line.
#[test]
fn an_oversized_preview_is_refused_before_the_fold() {
    let mut b = republic();
    let g = &g();
    commit(&mut b, 1, pkg(vec![board_add(), task(1, g, "one")]));
    let mut s = seat("b", &b);
    let huge = json!({"act": "task_add", "id": id(2), "board": g, "title": "x".repeat(400 * 1024)});
    let Reply::BoardPreview { view, advisories, refusals, .. } =
        s.handle(molt_core::Command::BoardPreview { payload: pkg(vec![huge, close(9, "done")]) }).expect("a preview")
    else {
        panic!("not a preview");
    };
    assert!(advisories.is_empty(), "never folded: {advisories:?}");
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(refusals[0].contains("over what this republic's relays carry"), "{refusals:?}");
    assert_eq!(view, read(&mut s), "the board as it stands");
}

/// A decided version's card still names the version it replaced.
#[test]
fn an_applied_version_names_the_one_it_replaced() {
    let mut b = republic();
    let g = &g();
    let mut p = pkg(vec![board_add(), task(1, g, "one")]);
    p["replaces"] = json!("7");
    commit(&mut b, 1, p);
    let mut s = seat("b", &b);
    s.refresh_board_cache();
    let snap = s.snapshot(Surface::Quests, None, None);
    let card = snap.accepted.iter().find(|v| v.id.0 == 1).expect("the applied card");
    assert_eq!(card.rendered, ["replaces #7"]);
}

#[test]
fn workflow_vote_freezes_the_instance() {
    let mut b = republic();
    let mut s = seat("b", &b);
    let mut publication = json!({"op":"workflow","action":"publish","design":{"title":"Study","goal":"Compare","tasks":[{"key":"a","after":["start"],"title":"Read"}],"end":["a"]}});
    s.prepare_board_proposal(&mut publication).expect("publication");
    commit(&mut b, 61, publication);
    let mut s = seat("b", &b);
    let mut start = json!({"op":"workflow","action":"start","source":61});
    s.prepare_board_proposal(&mut start).expect("run");
    assert_eq!(start["design"]["title"], "Study");
    commit(&mut b, 62, start);
    let s = seat("c", &b);
    assert_eq!(
        s.board_view_json()["workflow"]["runs"][0]["tasks"][0]["status"],
        "in_progress"
    );
}

#[test]
fn old_board_ops_cannot_recreate_a_board_after_publication() {
    let mut b = republic();
    let mut s = seat("b", &b);
    let mut p = json!({"op":"workflow","action":"publish","design":{"title":"Study","goal":"Compare","tasks":[{"key":"a","after":["start"],"title":"Read"}],"end":["a"]}});
    s.prepare_board_proposal(&mut p).expect("publication");
    commit(&mut b, 61, p);
    let mut s = seat("b", &b);
    assert!(s.prepare_board_proposal(&mut pkg(vec![board_add()])).is_err());
}

#[test]
fn active_workflow_marks_are_not_orphans() {
    use molt_core::board_marks::{arrived, Mark, ORPHAN_TTL_MS};
    let mut b = republic();
    let mut s = seat("b", &b);
    let mut p = json!({"op":"workflow","action":"publish","design":{"title":"Study","goal":"Compare","tasks":[{"key":"a","after":["start"],"title":"Read"}],"end":["a"]}});
    s.prepare_board_proposal(&mut p).expect("publication");
    commit(&mut b, 61, p);
    let mut s = seat("b", &b);
    let mut start = json!({"op":"workflow","action":"start","source":61});
    s.prepare_board_proposal(&mut start).expect("run");
    commit(&mut b, 62, start);
    let mut s = seat("c", &b);
    let id = s.workflow_view()["runs"][0]["tasks"][0]["id"]
        .as_str()
        .expect("task id")
        .to_string();
    s.board_marks
        .entry(id.clone())
        .or_default()
        .insert("b".into(), arrived(Mark::WorkingHelpProblem, 1, 1));
    assert!(s.cmd_board_task_chat(id).is_ok());
    let wakes = s.workflow_wakes();
    assert_eq!(wakes.len(), 4);
    s.compact_marks(ORPHAN_TTL_MS / 1000 + 60);
    assert_eq!(s.workflow_wakes(), wakes);
}
