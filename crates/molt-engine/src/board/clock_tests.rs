//! The clock gate (`docs_archive/robo_scrum/board_graph.md` §3): a seat refuses by its
//! own clock to help close a time conditional early; the chain never checks.

use molt_core::board_fold::{short_id, Verdict};
use molt_core::datetime::parse_datetime;
use molt_core::{ChainChange, EventEnvelope, MoltError, ProposalId, ProposalRecord, ProposalState, Reply, Surface, WorkspaceEvent};
use serde_json::{json, Value};

use crate::chain::test_support::{genesis_seat, Builder};
use crate::chain::verify_chain;

const AT: &str = "2026-12-05T12:00";
const LATER: &str = "2026-12-06T12:00";

fn id(n: u32) -> String {
    format!("{n:08x}{}", "0".repeat(24))
}

fn secs(t: &str) -> u64 {
    let at = parse_datetime(t).expect("a canonical time");
    u64::try_from(at.and_utc().timestamp()).expect("after 1970")
}

fn pkg(acts: Vec<Value>) -> Value {
    json!({"op": "task_ops", "summary": "s", "base_rev": 0, "acts": acts})
}

const G: u32 = 0xb0;

fn board() -> Value {
    json!({"act": "board_add", "id": id(G), "title": "g", "state": "planning"})
}

fn wait(n: u32, at: &str) -> Value {
    json!({"act": "task_add", "id": id(n), "board": id(G), "title": "w", "at": at})
}

fn close(n: u32) -> Value {
    json!({"act": "task_close", "id": id(n), "verdict": "done"})
}

fn set_at(n: u32, at: &str) -> Value {
    json!({"act": "task_set", "id": id(n), "fields": {"at": at}})
}

fn not_due(n: u32, at: &str) -> String {
    format!("time conditional not due: {} {at}", short_id(&id(n)))
}

fn republic() -> Builder {
    Builder::new_with_features(&["a", "b", "c"], 2, &["quests"], false)
}

fn commit(b: &mut Builder, pid: u64, payload: Value) -> molt_core::ChainBlock {
    let change = ChainChange::Applied { proposal_id: pid, surface: Surface::Quests, payload };
    b.commit(change, &["a", "b"])
}

/// Time conditional 20 due at [`AT`], 21 due at [`LATER`], sealed at height 1.
fn with_waits() -> Builder {
    let mut b = republic();
    commit(&mut b, 1, pkg(vec![board(), wait(20, AT), wait(21, LATER)]));
    b
}

fn seat_at(member: &str, b: &Builder, now: &str) -> crate::State {
    let mut s = genesis_seat(member, b, b.blocks.clone());
    s.presence.clock_override = Some(secs(now));
    s
}

/// A card proposed by `a`, as it arrives here - ingest reads no clock.
fn from_a(s: &mut crate::State, pid: u64, payload: Value) {
    let env = EventEnvelope {
        prev_seq: 0,
        seq: pid,
        ts: 1,
        by: "a".to_string(),
        body: WorkspaceEvent::Proposed { id: ProposalId(pid), surface: Surface::Quests, payload },
    };
    s.cmd_net_delivered("a".to_string(), env, None).expect("acked");
    assert!(s.proposals.contains_key(&pid), "ingest records an early close");
}

fn signed(s: &crate::State, pid: u64) -> bool {
    let me = s.member();
    s.chain.pending_sigs.get(&pid).is_some_and(|p| p.sigs.iter().any(|a| a.member == me))
}

fn refused(r: Result<Reply, MoltError>) -> String {
    match r {
        Err(MoltError::BadPayload(m) | MoltError::CannotSign(m)) => m,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn propose_is_refused_before_at_and_taken_at_at() {
    let b = with_waits();
    let mut s = seat_at("b", &b, AT);
    s.presence.clock_override = Some(secs(AT) - 1);
    let open = s.proposals.len();
    let why = refused(s.cmd_propose(Surface::Quests, pkg(vec![close(20)])));
    assert_eq!(why, not_due(20, AT));
    assert_eq!(s.proposals.len(), open, "no card, no co-signature");
    s.presence.clock_override = Some(secs(AT));
    let Reply::Proposed { id: pid, .. } = s.cmd_propose(Surface::Quests, pkg(vec![close(20)])).expect("due")
    else {
        panic!("not a Proposed reply");
    };
    assert!(signed(&s, pid.0), "the proposer co-signs");
}

#[test]
fn approve_is_refused_before_at_and_signs_after() {
    let b = with_waits();
    let mut s = seat_at("c", &b, "2026-12-05T11:59");
    from_a(&mut s, 7, pkg(vec![close(20)]));
    let before = s.proposals.get(&7).cloned().expect("card");
    let why = refused(s.cmd_approve(ProposalId(7), None));
    assert_eq!(why, not_due(20, AT));
    assert!(!signed(&s, 7), "no partial signature");
    assert!(!s.chain.own_approvals.contains_key(&7), "no decision recorded");
    let after = s.proposals.get(&7).expect("card");
    assert_eq!((after.state, after.approvals, &after.voted), (ProposalState::Proposed, before.approvals, &before.voted));
    s.presence.clock_override = Some(secs(AT));
    s.cmd_approve(ProposalId(7), None).expect("due now");
    assert!(signed(&s, 7));
}

#[test]
fn a_pending_early_close_is_signed_only_by_a_later_approve() {
    let mut b = with_waits();
    let mut s = seat_at("c", &b, "2026-12-05T11:00");
    from_a(&mut s, 7, pkg(vec![close(20)]));
    assert!(s.cmd_approve(ProposalId(7), None).is_err());
    s.presence.clock_override = Some(secs(AT) + 3600);
    // a head move re-signs only standing decisions; there is none
    s.receive_block(commit(&mut b, 2, pkg(vec![wait(22, LATER)])));
    assert_eq!(s.chain.head.as_ref().expect("head").height, 2);
    assert!(!signed(&s, 7), "nothing signs by itself");
    s.cmd_approve(ProposalId(7), None).expect("the clock arrived");
    assert!(signed(&s, 7));
}

#[test]
fn the_co_signature_call_refuses_an_early_close_on_its_own() {
    let b = with_waits();
    let mut s = seat_at("b", &b, "2026-12-05T11:00");
    // the card as `propose_payload` records it, then its co-signature call
    s.proposals.insert(7, ProposalRecord::new(Surface::Quests, pkg(vec![close(20)]), "b".to_string()));
    s.chain_sign_and_gossip_approval(7);
    assert!(!signed(&s, 7));
    assert!(!s.chain.own_approvals.contains_key(&7));
    assert_eq!(s.sign_blocker(7), Some(not_due(20, AT)));
}

#[test]
fn a_standing_close_is_not_re_signed_at_the_rebase_once_its_at_moved_later() {
    let mut b = with_waits();
    let mut s = seat_at("c", &b, AT);
    from_a(&mut s, 7, pkg(vec![close(20)]));
    s.cmd_approve(ProposalId(7), None).expect("due");
    assert!(signed(&s, 7));
    s.receive_block(commit(&mut b, 8, pkg(vec![set_at(20, LATER)])));
    assert_eq!(s.chain.head.as_ref().expect("head").height, 2);
    assert!(s.chain.own_approvals.contains_key(&7), "the decision stands");
    assert!(!s.own_signature_stands(7), "the re-sign refuses");
    assert_eq!(s.sign_blocker(7), Some(not_due(20, LATER)));
}

#[test]
fn a_package_closing_a_due_and_an_early_time_conditional_is_refused() {
    let b = with_waits();
    let mut s = seat_at("c", &b, AT);
    let both = pkg(vec![close(20), close(21)]);
    assert_eq!(refused(s.cmd_propose(Surface::Quests, both.clone())), not_due(21, LATER));
    from_a(&mut s, 7, both);
    assert_eq!(refused(s.cmd_approve(ProposalId(7), None)), not_due(21, LATER));
}

#[test]
fn set_at_and_close_in_one_package_is_judged_on_the_later_at() {
    let b = with_waits();
    let mut s = seat_at("c", &b, AT);
    let pushed = pkg(vec![set_at(20, LATER), close(20)]);
    assert_eq!(refused(s.cmd_propose(Surface::Quests, pushed)), not_due(20, LATER));
    let pulled = pkg(vec![set_at(21, AT), close(21)]);
    assert_eq!(refused(s.cmd_propose(Surface::Quests, pulled.clone())), not_due(21, LATER), "the ratified at holds");
    let fresh = pkg(vec![wait(30, LATER), close(30)]);
    assert_eq!(refused(s.cmd_propose(Surface::Quests, fresh)), not_due(30, LATER));
    s.presence.clock_override = Some(secs(LATER));
    s.cmd_propose(Surface::Quests, pulled).expect("past the ratified at");
}

/// The rule is honest-node only (§6): m signatures close a time conditional
/// early, and every node takes the block whatever its clock says.
#[test]
fn a_chain_holding_an_early_close_verifies_and_applies() {
    let mut b = with_waits();
    let early = commit(&mut b, 2, pkg(vec![close(21)]));
    verify_chain(&b.blocks).expect("no clock in verify_chain");
    let s = seat_at("c", &b, "2026-12-01T00:00");
    let mut live = genesis_seat("c", &b, b.blocks[..2].to_vec());
    live.presence.clock_override = Some(secs("2026-12-01T00:00"));
    live.receive_block(early);
    for st in [&s, &live] {
        assert_eq!(st.chain.head.as_ref().expect("head").height, 2);
        assert_eq!(st.board_state().boards.tasks[&id(21)].verdict, Some(Verdict::Done));
        assert!(st.board_void(2).is_none());
    }
}

/// Without a chain the approve applies at once, so it runs the gate itself.
#[test]
fn a_non_chain_approve_is_refused_before_at() {
    let mut s = crate::tests::plain_state();
    s.config.threshold = 1;
    s.config.self_cosign = false;
    s.presence.clock_override = Some(secs(AT));
    let decide = |s: &mut crate::State, surface: Surface, payload: Value| -> u64 {
        let Reply::Proposed { id, .. } = s.cmd_propose(surface, payload).expect("propose") else {
            panic!("not a Proposed reply");
        };
        id.0
    };
    let on = decide(&mut s, Surface::Organization, json!({"op": "set_features", "value": "memory quests"}));
    s.cmd_approve(ProposalId(on), None).expect("quests on");
    assert!(!s.is_chain_governed());
    let add = decide(&mut s, Surface::Quests, pkg(vec![board(), wait(20, AT)]));
    s.cmd_approve(ProposalId(add), None).expect("time conditional");
    let close_card = decide(&mut s, Surface::Quests, pkg(vec![close(20)]));
    let later = decide(&mut s, Surface::Quests, pkg(vec![set_at(20, LATER)]));
    s.cmd_approve(ProposalId(later), None).expect("at moved");
    assert_eq!(refused(s.cmd_approve(ProposalId(close_card), None)), not_due(20, LATER));
    assert_eq!(s.proposals.get(&close_card).expect("card").state, ProposalState::Proposed);
    s.presence.clock_override = Some(secs(LATER));
    s.cmd_approve(ProposalId(close_card), None).expect("due");
    assert_eq!(s.board_state().boards.tasks[&id(20)].verdict, Some(Verdict::Done));
}

/// The preview names what propose would refuse - the clock
/// gate - as a refusal, not a void, through the same check.
#[test]
fn the_preview_names_an_early_close_as_a_refusal() {
    let b = with_waits();
    let mut s = seat_at("b", &b, AT);
    s.presence.clock_override = Some(secs(AT) - 1);
    let Reply::BoardPreview { advisories, refusals, .. } =
        s.handle(molt_core::Command::BoardPreview { payload: pkg(vec![close(20)]) }).expect("a preview")
    else {
        panic!("not a preview");
    };
    assert!(advisories.is_empty(), "it would apply: {advisories:?}");
    assert_eq!(refusals, [not_due(20, AT)]);
    assert_eq!(refused(s.cmd_propose(Surface::Quests, pkg(vec![close(20)]))), refusals[0], "propose says the same");
    s.presence.clock_override = Some(secs(AT));
    let Reply::BoardPreview { refusals, .. } =
        s.handle(molt_core::Command::BoardPreview { payload: pkg(vec![close(20)]) }).expect("a preview")
    else {
        panic!("not a preview");
    };
    assert!(refusals.is_empty());
}
