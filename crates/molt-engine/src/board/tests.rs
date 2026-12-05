//! Robo-Scrum S2 keystones (`docs_archive/robo_scrum/robo_scrum_plan.md` §5): both doors, the
//! precheck, the fold cache, the void marker and the card's lines.

use molt_core::board_fold::{short_id, GENERAL_BOARD_ID};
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
    json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

fn story(n: u32, board: &str, title: &str) -> Value {
    json!({"act": "story_add", "id": id(n), "board": board, "title": title})
}

fn close(n: u32, verdict: &str) -> Value {
    json!({"act": "story_close", "id": id(n), "verdict": verdict})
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
    let g = GENERAL_BOARD_ID;
    let drops = [
        json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
               "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]}),
        pkg(vec![json!({"act": "story_add", "ref": "x", "board": g, "title": "a"})]),
        pkg(vec![json!({"act": "story_close", "id": "@x", "verdict": "done"})]),
        pkg(vec![json!({"act": "story_add", "board": g, "title": "a"})]),
        json!({"op": "other", "title": "t"}),
    ];
    for (i, p) in drops.iter().enumerate() {
        let pid = 100 + u64::try_from(i).expect("small");
        wire(&mut s, pid, pid, p.clone());
        assert!(!s.proposals.contains_key(&pid), "{p}");
    }
    wire(&mut s, 200, 200, pkg(vec![story(1, g, "a")]));
    assert!(s.proposals.contains_key(&200), "a canonical package is recorded");
}

#[test]
fn the_propose_door_mints_ids_and_resolves_refs() {
    let b = republic();
    let mut s = seat("b", &b);
    let payload = pkg(vec![
        json!({"act": "board_add", "ref": "x", "title": "a", "state": "planning"}),
        json!({"act": "story_add", "ref": "s", "board": "@x", "title": "one",
               "tasks": [{"title": "t"}]}),
    ]);
    let Reply::Proposed { id: pid, minted, .. } =
        s.cmd_propose(Surface::Quests, payload).expect("propose")
    else {
        panic!("not a Proposed reply");
    };
    assert_eq!(minted.len(), 3, "board, story, task");
    assert!(minted.iter().all(|m| m.len() == 32), "{minted:?}");
    let recorded = &s.proposals.get(&pid.0).expect("card").payload;
    assert_eq!(recorded["acts"][0]["id"], json!(minted[0]));
    assert_eq!(recorded["acts"][1]["board"], json!(minted[0]));
    assert_eq!(recorded["acts"][1]["tasks"][0]["id"], json!(minted[2]));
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
        .expect_err("unknown story");
    assert!(matches!(&void, MoltError::BadPayload(m) if m.contains("unknown story")), "{void}");
    let old = s
        .cmd_propose(
            Surface::Quests,
            json!({"op": "kanban_ops", "summary": "s", "base_rev": 0, "ops": []}),
        )
        .expect_err("the Kanban op");
    assert!(matches!(old, MoltError::BadPayload(_)));
    assert!(s.proposals.is_empty(), "nothing was minted");
}

#[test]
fn a_pending_package_renders_its_acts_and_says_when_it_would_void() {
    let mut b = republic();
    let g = GENERAL_BOARD_ID;
    commit(&mut b, 1, pkg(vec![story(1, g, "one")]));
    let mut s = seat("b", &b);
    let pid = crate::chain::test_support::propose(
        &mut s,
        Surface::Quests,
        pkg(vec![json!({"act": "story_set", "id": id(1), "fields": {"title": "two"}})]),
    );
    s.refresh_board_cache();
    let card = s.proposals.get(&pid).cloned().expect("card");
    let v = s.view(pid, &card);
    assert_eq!(v.rendered, [format!("set story {} one: title two", short_id(&id(1)))]);
    assert!(v.advisories.is_empty(), "applies cleanly");

    let gone = commit(&mut b, 2, pkg(vec![close(1, "discarded")]));
    s.receive_block(gone);
    s.refresh_board_cache();
    let card = s.proposals.get(&pid).cloned().expect("card");
    assert_eq!(
        s.view(pid, &card).advisories,
        [format!("{WOULD_VOID_PREFIX}{} story closed", short_id(&id(1)))]
    );
}

/// S7: the draft's dry run - the board after the package, nothing
/// proposed; a void one shows the prefix that applies and says why.
#[test]
fn a_preview_shows_the_board_after_the_package_and_why_it_would_void() {
    let mut b = republic();
    let g = GENERAL_BOARD_ID;
    commit(&mut b, 1, pkg(vec![story(1, g, "one")]));
    let mut s = seat("b", &b);
    let preview = |s: &mut crate::State, acts: Vec<Value>| match s.handle(molt_core::Command::BoardPreview { payload: pkg(acts) }) {
        Ok(Reply::BoardPreview { view, advisories, .. }) => (view, advisories),
        other => panic!("not a preview: {other:?}"),
    };
    let cards = s.proposals.len();
    let task = json!({"act": "task_add", "id": id(2), "story": id(1), "title": "t"});
    let (view, advisories) = preview(&mut s, vec![task, story(3, g, "two")]);
    assert!(advisories.is_empty(), "{advisories:?}");
    let titles: Vec<&str> = view.stories.iter().map(|x| x.title.as_str()).collect();
    assert_eq!(titles, ["one", "two"]);
    assert_eq!(view.stories[0].tasks.len(), 1, "the task on its story");
    assert_eq!(s.proposals.len(), cards, "nothing proposed");

    let (view, advisories) = preview(&mut s, vec![story(3, g, "two"), close(9, "done")]);
    assert_eq!(advisories, [format!("{WOULD_VOID_PREFIX}{} unknown story", short_id(&id(9)))]);
    assert_eq!(view.stories.len(), 2, "the prefix that applies");
    let (view, _) = preview(&mut s, vec![close(9, "done")]);
    assert_eq!(view, read(&mut s), "nothing applies: the board as it is");
    assert!(s.handle(molt_core::Command::BoardPreview { payload: json!({"op": "x"}) }).is_err(), "a bad shape");
}

#[test]
fn a_voided_package_leaves_the_board_unchanged_on_every_node_and_names_its_reason() {
    let g = GENERAL_BOARD_ID;
    let mut b = republic();
    let first = commit(&mut b, 1, pkg(vec![story(1, g, "a")]));
    let dup = commit(&mut b, 2, pkg(vec![story(2, g, "b"), story(1, g, "again")]));
    let mut views = Vec::new();
    for m in ["a", "b", "c"] {
        let mut s = seat(m, &republic());
        s.receive_block(first.clone());
        let before = read(&mut s);
        s.receive_block(dup.clone());
        let after = read(&mut s);
        assert_eq!(after.rev, 2, "a void package still counts");
        assert_eq!(after.stories, before.stories, "and changes nothing else");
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
    let g = GENERAL_BOARD_ID;
    let mut b = republic();
    let mut s = seat("b", &b);
    let packages = [
        pkg(vec![story(1, g, "a")]),
        pkg(vec![run(g)]),
        pkg(vec![story(2, g, "b"), story(1, g, "again")]),
        pkg(vec![close(1, "done")]),
        pkg(vec![close(1, "done")]),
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
    assert_eq!(c.boards.rev, 5);
    assert_eq!(c.void.keys().copied().collect::<Vec<_>>(), [3, 5], "the dup add and the second close voided");
}

#[test]
fn applied_kanban_blocks_verify_and_leave_the_general_board_alone() {
    let g = GENERAL_BOARD_ID;
    let mut b = republic();
    let kanban = json!({"op": "kanban_ops", "summary": "s", "base_rev": 0,
        "ops": [{"act": "add", "id": id(1), "creator": "a", "title": "t", "assignees": ["a"]}]});
    commit(&mut b, 1, kanban.clone());
    commit(&mut b, 2, kanban);
    let mut s = seat("b", &b);
    assert_eq!(s.chain.head.as_ref().expect("verified").height, 2);
    let v = read(&mut s);
    assert_eq!(v.rev, 0, "a Kanban entry is skipped, not void");
    assert_eq!(v.boards.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [g]);
    assert!(v.stories.is_empty());
    assert!(s.board_void(1).is_none());

    s.receive_block(commit(&mut b, 3, pkg(vec![story(2, g, "a")])));
    let v = read(&mut s);
    assert_eq!(v.rev, 1);
    assert_eq!(v.stories.iter().map(|x| x.id.clone()).collect::<Vec<_>>(), [id(2)]);
}

#[test]
fn read_actions_lists_votes_stories_in_progress_and_pokes() {
    let g = GENERAL_BOARD_ID;
    let mut b = republic();
    commit(
        &mut b,
        1,
        pkg(vec![
            run(g),
            story(1, g, "one"),
            json!({"act": "story_add", "id": id(2), "board": g, "title": "two", "waits_for": [id(1)]}),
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
    let story_one = WakeAction::Story { story: id(1), board: g.to_string(), title: "one".to_string() };
    assert_eq!(
        s.read_actions(),
        [
            WakeAction::Vote { proposal: pid, surface: Surface::Quests, since: 5 },
            story_one.clone(),
            WakeAction::Poke { by: "a".to_string(), since: 10 },
        ],
        "story two waits"
    );
    match s.handle(molt_core::Command::ReadActions).expect("read") {
        Reply::Actions { actions } => assert!(actions.contains(&story_one), "{actions:?}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_workspace_with_kanban_cards_and_blocks_survives_a_reopen() {
    let g = GENERAL_BOARD_ID;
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
        assert_eq!(view.boards.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [g]);
        assert!(s.board_void(1).is_none());
    }
}

/// S7 review 4: with no acts the preview is the board as it stands and
/// what each element offers, judged by the fold's own checks.
#[test]
fn an_empty_preview_carries_the_offers() {
    let mut b = republic();
    let g = GENERAL_BOARD_ID;
    commit(&mut b, 1, pkg(vec![story(1, g, "one"), close(1, "done")]));
    let mut s = seat("b", &b);
    let empty = json!({"op": "board_ops", "summary": "s", "base_rev": 0, "acts": []});
    let Reply::BoardPreview { view, advisories, offers, .. } =
        s.handle(molt_core::Command::BoardPreview { payload: empty }).expect("a preview")
    else {
        panic!("not a preview");
    };
    assert_eq!(view, read(&mut s));
    assert!(advisories.is_empty());
    assert!(offers.acts.get(g).is_some_and(|a| a.iter().any(|x| x == "execution")));
    assert!(!offers.acts.get(&id(1)).is_some_and(|a| a.iter().any(|x| x == "remove")), "a done story stays");
}

/// S7 review 13: a draft saved for another workspace than the open one is
/// dropped; the load names the workspace it answers for.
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

/// S7 review 2 (5): a package too large for the relays is refused before
/// the fold runs over it: the board as it stands, no void line.
#[test]
fn an_oversized_preview_is_refused_before_the_fold() {
    let mut b = republic();
    let g = GENERAL_BOARD_ID;
    commit(&mut b, 1, pkg(vec![story(1, g, "one")]));
    let mut s = seat("b", &b);
    let huge = json!({"act": "story_add", "id": id(2), "board": g, "title": "x".repeat(400 * 1024)});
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

/// S8: a decided version's card still names the version it replaced.
#[test]
fn an_applied_version_names_the_one_it_replaced() {
    let mut b = republic();
    let g = GENERAL_BOARD_ID;
    let mut p = pkg(vec![story(1, g, "one")]);
    p["replaces"] = json!("7");
    commit(&mut b, 1, p);
    let mut s = seat("b", &b);
    s.refresh_board_cache();
    let snap = s.snapshot(Surface::Quests, None, None);
    let card = snap.accepted.iter().find(|v| v.id.0 == 1).expect("the applied card");
    assert_eq!(card.rendered, ["replaces #7"]);
}
