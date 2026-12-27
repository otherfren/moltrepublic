// SPDX-License-Identifier: GPL-3.0-or-later

//! Bots, customers and replies on the chain: enabling, one state on every
//! road, displaced blocks, and what is checked before a signature. The
//! fold's own rules are tested in `molt-core`.

use molt_core::chain::{
    BLOCK_V2_CAP, BLOCK_V2_FEATURE, CONSULATE_BOTS_CAP, CONSULATE_BOTS_FEATURE, CONSULATE_BOTS_READY, CONSULATE_CAP,
    CONSULATE_FEATURE,
};
use molt_core::consulate::bots::{self, BotSet, BotState, CustomerSet, CustomerState, ImportState, Machine};
use molt_core::consulate::bridge::{context_commitment, customer_id};
use molt_core::consulate::{ConsulateOp, Effect, VoidReason};
use molt_core::{MoltError, ProposalId, ProposalRecord, Surface, WorkspaceEvent};
use serde_json::{json, Value};

use super::rank_tests::{recover_request, seat, SEATS};
use super::test_support::*;
use super::*;

const BOTH: [&str; 2] = ["a", "b"];
const TOOK: Effect = Effect::Took;

/// The Consulate at 1, its bots at 2.
fn enabled() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    b.commit_org(2, "set_features", CONSULATE_BOTS_FEATURE, &BOTH);
    b
}

fn change(id: u64, payload: Value) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Consulate, payload }
}

fn hx(n: u64, width: usize) -> String {
    format!("{n:0width$x}")
}

fn val(op: ConsulateOp) -> Value {
    serde_json::to_value(op).expect("payload")
}

fn key(k: u64) -> Value {
    json!({
        "op": "key_set", "key": hx(k, 16), "rev": 1, "gen": 1, "pk": hx(k, 64), "past": [], "overlap_secs": 0, "desc": "",
        "limits": { "open": null, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null },
    })
}

fn new_bot(b: u64) -> BotSet {
    BotSet {
        bot: hx(b, 16),
        rev: 1,
        provider: "telegram".into(),
        account: (1_000 + b).to_string(),
        context: context_commitment(&[7; 32]),
        name: "Help".into(),
        state: BotState::On,
        machine: Some(Machine { key: hx(1, 16), pk: hx(0x100, 64) }),
        past: vec![],
    }
}

fn bot(b: &BotSet) -> Value {
    val(ConsulateOp::BotSet(b.clone()))
}

fn invite(i: u64, b: u64) -> Value {
    json!({
        "op": "invite_set", "invite": hx(i, 16), "bot": hx(b, 16), "code": hx(0xc0de + i, 64), "until": 1_800_000_000u64,
        "second_vote": false, "limits": { "open": 3, "bytes": null, "per_min": null, "per_hour": null },
    })
}

fn customer(c: &CustomerSet) -> Value {
    val(ConsulateOp::CustomerSet(c.clone()))
}

fn reply(c: &str, gen: u32, version: u64, event: u64) -> Value {
    json!({
        "op": "reply", "customer": c, "gen": gen, "version": hx(version, 64),
        "closes": [{ "event": hx(event, 64), "digest": hx(event + 1, 64) }], "until": 1_800_000_000u64, "after": [],
    })
}

fn group(state: &molt_core::CheckpointState) -> Vec<(u64, Value)> {
    state.applied.iter().find(|(s, _)| *s == Surface::Consulate).map(|(_, l)| l.clone()).unwrap_or_default()
}

fn head(b: &Builder) -> u64 {
    b.blocks.last().expect("blocks").height
}

/// The next block's id is its height.
fn put(b: &mut Builder, payload: Value) -> ChainBlock {
    b.commit(change(head(b) + 1, payload), &BOTH)
}

/// Key 1 (at 3), bot 1 (at 4), invitation 1 (at 5) and the admission it
/// allows for context 1 (at 6).
fn with_customer() -> (Builder, CustomerSet) {
    let mut b = enabled();
    for p in [key(1), bot(&new_bot(1)), invite(1, 1)] {
        put(&mut b, p);
    }
    let l = group(&checkpoint_state(&b.blocks, head(&b)).expect("state"));
    let c = bots::admission(&l, &hx(1, 16), &hx(1, 64)).expect("the one");
    put(&mut b, customer(&c));
    (b, c)
}

// --- enabling ---------------------------------------------------------------------

/// Neither put up nor signed while the switch is off, the Consulate is
/// missing or a seat cannot follow; the refusal names every such seat.
#[test]
fn enabling_waits_for_every_seat() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let older = vec![BLOCK_V2_CAP.to_string(), CONSULATE_CAP.to_string()];
    let newer = [older.clone(), vec![CONSULATE_BOTS_CAP.to_string()]].concat();
    let announce = |st: &mut crate::State, seat: &str, caps: &[String]| {
        st.active.as_mut().expect("active").prefs.seat_caps.insert(seat.to_string(), caps.to_vec());
    };
    let value = [a.effective_features(), vec![CONSULATE_BOTS_FEATURE.to_string()]].concat().join(" ");
    let payload = json!({ "op": "set_features", "value": value });
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(41), surface: Surface::Organization, payload: payload.clone() });
    let refused = |a: &mut crate::State, why: &str| {
        assert_eq!(a.sign_blocker(41).as_deref(), Some(why), "not signed");
        let e = a.cmd_propose(Surface::Organization, payload.clone()).expect_err("not put up");
        assert_eq!(e.to_string(), format!("bad payload: {why}"));
        assert!(a.cmd_approve(ProposalId(41), None).is_err(), "not approved");
    };
    announce(&mut a, "b", &older);
    announce(&mut a, "c", &older);
    a.chain.bots_ready_override = Some(false);
    refused(&mut a, "bots unavailable");
    a.chain.bots_ready_override = Some(true);
    refused(&mut a, "b, c run an older build");
    announce(&mut a, "b", &newer);
    refused(&mut a, "c runs an older build");
    assert_eq!(a.status().consulate_bots_wait, "c runs an older build", "the window says it before the vote");
    a.active.as_mut().expect("active").prefs.seat_caps.remove("c");
    refused(&mut a, "c has not announced");
    announce(&mut a, "c", &newer);
    assert_eq!(a.sign_blocker(41), None, "every seat can follow");
    a.cmd_propose(Surface::Organization, payload).expect("put up");

    let mut plain = seat("a", &Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false));
    plain.chain.bots_ready_override = Some(true);
    assert_eq!(plain.bots_not_ready(false).as_deref(), Some("needs the consulate"));
    assert_eq!(plain.bots_not_ready(true).as_deref(), Some("b, c have not announced"));
}

/// A seat that went back to an older build once the bots are on is named
/// until it announces a current one.
#[test]
fn a_seat_that_cannot_follow_the_bots_is_named() {
    let older = |st: &crate::State| st.chain_lag().older;
    let b = enabled();
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let before = vec![BLOCK_V2_CAP.to_string(), CONSULATE_CAP.to_string()];
    let current = [before.clone(), vec![CONSULATE_BOTS_CAP.to_string()]].concat();
    let announce = |st: &mut crate::State, seat: &str, caps: &[String]| {
        st.active.as_mut().expect("active").prefs.seat_caps.insert(seat.to_string(), caps.to_vec());
    };
    assert!(older(&a).is_empty(), "nobody announced yet: nothing is known");
    announce(&mut a, "b", &current);
    announce(&mut a, "c", &before);
    assert_eq!(older(&a), ["c"]);
    announce(&mut a, "c", &current);
    assert!(older(&a).is_empty(), "gone with the update");

    let mut off = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    off.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&off, "a", &SEATS);
    announce(&mut a, "c", &before);
    assert!(older(&a).is_empty(), "an older build follows a DAO without the bots");
}

/// The compiled switch decides what a seat announces.
#[test]
fn the_compiled_switch_decides() {
    use crate::net::mirror::{caps_of, own_caps, READY};
    assert_eq!(READY.bots, CONSULATE_BOTS_READY);
    assert_eq!(own_caps(true), caps_of(true, READY));
    for bots in [true, false] {
        let caps = caps_of(true, crate::net::mirror::Ready { bots, ..READY });
        assert_eq!(caps.iter().any(|c| c == CONSULATE_BOTS_CAP), bots);
    }
}

#[test]
fn the_walk_refuses_what_no_vote_enabled() {
    let founded = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, CONSULATE_BOTS_FEATURE], false);
    assert!(verify_chain(&founded.blocks).expect_err("founded with it").contains("upgrade vote"));

    let mut alone = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    alone.commit_org(1, "set_features", CONSULATE_BOTS_FEATURE, &BOTH);
    assert!(verify_chain(&alone.blocks).expect_err("no consulate").contains("needs the consulate"));
    let mut both = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    both.commit_org(1, "set_features", "consulate consulate-bots", &BOTH);
    verify_chain(&both.blocks).expect("one vote for both");

    let mut early = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    early.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    early.commit(change(2, key(1)), &BOTH);
    verify_chain(&early.blocks).expect("the consulate alone");
    let mut a = seat("a", &early);
    let block = early.commit(change(3, bot(&new_bot(1))), &BOTH);
    assert!(verify_chain(&early.blocks).expect_err("not enabled").contains("consulate-bots not enabled"));
    a.receive_block(block);
    assert_eq!(a.chain.head.as_ref().map(|h| h.height), Some(2), "not appended");

    let (b, _) = with_customer();
    let blob = checkpoint_state(&b.blocks, head(&b)).expect("state");
    let served = |blob: &molt_core::CheckpointState| {
        let anchor = b.seal(blob.upto + 1, ChainChange::Checkpoint { upto: blob.upto, state_hash: checkpoint_state_hash(blob) }, &SEATS);
        verify_suffix_chain(blob, &[anchor], &b.republic_id, None).map(|_| ())
    };
    served(&blob).expect("the honest state");
    let edited = |edit: &dyn Fn(&mut molt_core::CheckpointState)| {
        let mut blob = blob.clone();
        edit(&mut blob);
        served(&blob)
    };
    let org = |s: &mut molt_core::CheckpointState, key: &str| {
        let list = s.applied.iter_mut().find(|(s, _)| *s == Surface::Organization).expect("organization");
        list.1.retain(|(_, p)| p["value"] != key);
    };
    assert!(edited(&|s| org(s, CONSULATE_BOTS_FEATURE)).is_err(), "bots nobody enabled");
    assert!(edited(&|s| {
        org(s, CONSULATE_FEATURE);
        s.applied.retain(|(s, _)| *s != Surface::Consulate);
    })
    .is_err(), "bots without the consulate");
    assert!(edited(&|s| s.founding_features = Some(vec![BLOCK_V2_FEATURE.into(), CONSULATE_BOTS_FEATURE.into()])).is_err());
    let no_key = |s: &mut molt_core::CheckpointState| {
        let list = s.applied.iter_mut().find(|(s, _)| *s == Surface::Consulate).expect("the group");
        list.1.retain(|(_, p)| p["op"] != "key_set");
    };
    assert!(edited(&no_key).expect_err("no fold makes it").contains("key never set"));
    for surface in [Surface::Consulate, Surface::Organization] {
        let twice = edited(&|s| {
            let group = s.applied.iter().find(|(s, _)| *s == surface).cloned().expect("there");
            s.applied.push(group);
        });
        assert!(twice.expect_err("a second group").contains("a surface twice"));
    }
    let kept = group(&blob).into_iter().map(|(_, p)| p).find(bots::is_kept).expect("a used invitation");
    let mut forged = b.clone();
    put(&mut forged, kept);
    assert!(verify_chain(&forged.blocks).is_err(), "an entry is no operation");
}

#[test]
fn a_switched_off_build_says_so() {
    let (b, _) = with_customer();
    let blob = checkpoint_state(&b.blocks, head(&b)).expect("state");
    let cut = b.seal(head(&b) + 1, ChainChange::Checkpoint { upto: head(&b), state_hash: checkpoint_state_hash(&blob) }, &SEATS);
    super::consulate::BOTS_NOT_FOLLOWED.with(|o| o.set(true));
    let whole = verify_chain(&b.blocks).map(|_| ());
    let suffix = verify_suffix_chain(&blob, &[cut], &b.republic_id, None).map(|_| ());
    super::consulate::BOTS_NOT_FOLLOWED.with(|o| o.set(false));
    for e in [whole, suffix] {
        assert!(e.as_ref().is_err_and(|e| e.ends_with("consulate-bots: not in this build")), "{e:?}");
    }
}

#[test]
fn a_restore_without_the_capability_is_refused() {
    let b = enabled();
    let mut a = seat("a", &b);
    a.recovery.tickets.insert("t".to_string(), "c".to_string());
    let mut caps = vec![BLOCK_V2_CAP.to_string(), CONSULATE_CAP.to_string(), molt_core::ext_store::EXT_FILES_CAP.to_string()];
    recover_request(&mut a, &b, caps.clone());
    assert_eq!(a.session.notice, "recover-refused:c:c's device runs an older build");
    a.session.notice.clear();
    caps.push(CONSULATE_BOTS_CAP.to_string());
    recover_request(&mut a, &b, caps);
    assert!(!a.session.notice.starts_with("recover-refused"), "{}", a.session.notice);
}

// --- checks before a signature --------------------------------------------------------

/// Before the vote a card waits; the generic `propose` never is a door.
#[test]
fn a_card_waits_for_the_enabling_vote() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    b.commit(change(2, key(1)), &BOTH);
    let mut a = seat("a", &b);
    let p = bot(&new_bot(1));
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(40), surface: Surface::Consulate, payload: p.clone() });
    assert_eq!(a.sign_blocker(40).as_deref(), Some("consulate-bots: not enabled"));
    for e in [
        a.propose_payload(Surface::Consulate, p.clone()).expect_err("not put up"),
        a.cmd_propose(Surface::Consulate, p.clone()).expect_err("nor by hand"),
        a.cmd_approve(ProposalId(40), None).expect_err("nor approved"),
    ] {
        assert!(matches!(e, MoltError::FeatureDisabled(CONSULATE_BOTS_FEATURE)), "{e}");
    }
    assert!(a.lock_forced_invalid(40, &change(40, p.clone()), 3).is_some(), "it would pin the height");
    let vote = b.commit_org_block(3, "set_features", CONSULATE_BOTS_FEATURE, &BOTH);
    assert_eq!(a.lock_forced_invalid(3, &vote.change, 3), None, "the vote itself seals");
    a.receive_block(vote);
    assert!(a.bots_enabled());
    assert_eq!(a.sign_blocker(40), None);
    let e = a.cmd_propose(Surface::Consulate, p.clone()).expect_err("no door");
    assert_eq!(e.to_string(), "consulate: use the consulate commands");
    a.propose_payload(Surface::Consulate, p).expect("put up");

    let mut plain = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let a = seat("a", &plain);
    let vote = plain.commit_org_block(1, "set_features", CONSULATE_BOTS_FEATURE, &BOTH);
    assert!(a.lock_forced_invalid(1, &vote.change, 1).is_some(), "without the consulate it pins the height");
}

/// What the fold would void is neither put up nor signed, and a malformed
/// one never kept.
#[test]
fn a_void_operation_gets_no_signature() {
    let (mut b, c) = with_customer();
    let twice = customer(&CustomerSet { customer: hx(5, 16), ..c.clone() });
    let over = reply(&c.customer, 1, 1, 1);
    for state in [CustomerState::Blocked, CustomerState::Active] {
        let gen = if state == CustomerState::Active { 2 } else { 1 };
        let rev = gen + 1;
        put(&mut b, customer(&CustomerSet { rev, gen, state, ..c.clone() }));
    }
    let mut a = seat("a", &b);
    for (id, p, why) in [(50, twice, "invitation used"), (51, over, "customer's generation over")] {
        let e = a.propose_payload(Surface::Consulate, p.clone()).expect_err("not put up");
        assert_eq!(e.to_string(), format!("consulate: {why}"));
        wire(&mut a, "b", id, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Consulate, payload: p.clone() });
        assert_eq!(a.sign_blocker(id), Some(format!("consulate: {why}")));
        assert_eq!(a.view(id, &a.proposals[&id]).moot.as_deref(), Some(why));
        assert!(a.cmd_approve(ProposalId(id), None).is_err());
        assert_eq!(a.lock_forced_invalid(id, &change(id, p), head(&b) + 1), None, "sealed by others it is a void block");
    }
    let mut bad = reply(&c.customer, 2, 1, 1);
    bad["until"] = json!(0);
    assert!(a.propose_payload(Surface::Consulate, bad.clone()).is_err());
    wire(&mut a, "b", 60, WorkspaceEvent::Proposed { id: ProposalId(60), surface: Surface::Consulate, payload: bad.clone() });
    assert!(!a.proposals.contains_key(&60), "not kept");
    a.proposals.insert(61, ProposalRecord::new(Surface::Consulate, bad.clone(), "b".into()));
    assert!(a.sign_blocker(61).is_some());
    let block = put(&mut b, bad);
    a.receive_block(block);
    assert_eq!(a.chain.head.as_ref().map(|h| h.height), Some(8), "the walk refuses it");
}

/// A reply for a generation to come waits: it is no lost card.
#[test]
fn a_reply_ahead_of_its_generation_waits() {
    let (mut b, c) = with_customer();
    let mut a = seat("a", &b);
    let payload = reply(&c.customer, 2, 1, 1);
    wire(&mut a, "b", 50, WorkspaceEvent::Proposed { id: ProposalId(50), surface: Surface::Consulate, payload });
    assert_eq!(a.sign_blocker(50).as_deref(), Some("consulate: customer's generation not begun"));
    assert_eq!(a.view(50, &a.proposals[&50]).moot, None);
    a.receive_block(put(&mut b, customer(&CustomerSet { rev: 2, state: CustomerState::Blocked, ..c.clone() })));
    a.receive_block(put(&mut b, customer(&CustomerSet { rev: 3, gen: 2, ..c })));
    // the chain has no objection left; this seat has no store to go by
    assert_eq!(a.sign_blocker(50).as_deref(), Some("consulate: waiting for the other members' data"));
}

// --- size ---------------------------------------------------------------------------

/// Everything at its bound and in its longest form.
fn largest_group() -> Vec<(u64, Value)> {
    let far = u64::MAX;
    let mut l = vec![(far, key(1))];
    let id16 = |kind: u64, n: u64| hx(kind << 32 | n, 16);
    let id64 = |kind: u64, n: u64| hx(kind << 32 | n, 64);
    let most = u32::MAX;
    for n in 0..48 {
        let ended = n >= 16;
        let past: Vec<String> = (0..31).map(|p| id64(0x10 + n, p)).collect();
        if !ended {
            l.extend((0..31_u32).zip(&past).rev().map(|(k, pk)| (far, json!({ "op": "machine_left", "bot": id16(1, n), "pk": pk, "key": id16(0x20, k.into()) }))));
        }
        let b = BotSet {
            bot: id16(1, n),
            rev: most,
            provider: "p".repeat(32),
            account: format!("{n:\">128}"),
            name: "\"".repeat(bots::BOT_NAME_MAX),
            state: if ended { BotState::Ended } else { BotState::Paused },
            machine: Some(Machine { key: hx(1, 16), pk: id64(2, n) }),
            past,
            ..new_bot(n)
        };
        l.push((far, bot(&b)));
    }
    for n in 0..64 {
        let mut i = invite(1, 1);
        (i["invite"], i["bot"], i["code"]) = (json!(id16(3, n)), json!(id16(1, 0)), json!(id64(3, n)));
        i["until"] = json!(253_402_300_799u64);
        i["limits"] = json!({ "open": 100, "bytes": 65_536, "per_min": 1_000, "per_hour": 1_000 });
        l.push((far, i));
        l.push((far, json!({ "op": "invite_closed", "invite": id16(4, n), "bot": id16(1, 0), "code": id64(4, n), "customer": id16(9, n) })));
    }
    for n in 0..3_072 {
        let c = CustomerSet {
            customer: id16(5, n),
            bot: id16(1, 0),
            rev: most,
            gen: 1_000_000_000,
            state: if n < 1_024 { CustomerState::Blocked } else { CustomerState::Ended },
            limits: bots::CustomerLimits { open: Some(100), bytes: Some(65_536), per_min: Some(1_000), per_hour: Some(1_000) },
            invite: Some(id16(6, n)),
        };
        l.push((far, customer(&c)));
    }
    for n in 0..16 {
        l.push((far, json!({ "op": "import_set", "import": id16(7, n), "bot": id16(1, n), "digest": id64(7, n), "count": 1_024 })));
        l.extend((0..15).map(|p| (far, json!({ "op": "import_part", "import": id16(7, n), "bot": id16(1, n), "part": p }))));
    }
    for n in 0..256 {
        let closes: Vec<Value> = (0..32).map(|e| json!({ "event": id64(0x100 + n, e), "digest": id64(0x100 + n, e) })).collect();
        let after: Vec<String> = (0..32).map(|e| id64(0x300 + n, e)).collect();
        l.push((far, json!({
            "op": "reply", "customer": id16(5, n), "gen": 1_000_000_000, "version": id64(8, n), "closes": closes,
            "until": 253_402_300_799u64, "after": after,
        })));
    }
    l
}

/// A third of what a served cut can carry stays for everything else.
#[test]
fn the_largest_group_fits_a_served_cut() {
    let (b, _) = with_customer();
    let mut blob = checkpoint_state(&b.blocks, head(&b)).expect("state");
    let largest = largest_group();
    molt_core::consulate::check_group(&largest).expect("a fold can make it");
    // the keys, votes and settings of before: under 100 KB (molt-core)
    let bytes = serde_json::to_vec(&largest).expect("json").len() + 100_000;
    let parts = |b: &molt_core::CheckpointState| crate::State::served_blob_events(b).len();
    let list = blob.applied.iter_mut().find(|(s, _)| *s == Surface::Consulate).expect("the group");
    list.1 = largest;
    let most = usize::try_from(super::blob_parts::MAX_BLOB_PARTS).expect("small");
    assert!(crate::State::can_serve(&blob));
    assert!((1..=most * 2 / 3).contains(&parts(&blob)), "{} parts, {bytes} bytes", parts(&blob));
    assert!(bytes < 3_112_000, "{bytes}");
}

/// A cut nobody could hand on is neither put up nor signed.
#[test]
fn a_cut_too_large_to_serve_is_not_made() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let text = "x".repeat(4_700_000);
    b.commit(ChainChange::Applied { proposal_id: 1, surface: Surface::Quests, payload: json!({ "op": "add", "text": text }) }, &BOTH);
    let mut a = seat("a", &b);
    assert_eq!(a.cmd_propose_checkpoint().expect_err("not put up").to_string(), "bad payload: too large");
    let state = checkpoint_state(&b.blocks, 1).expect("state");
    assert!(crate::State::served_blob_events(&state).is_empty(), "it could not be served");
    a.receive_checkpoint_proposal_from("b", 60, 1, &checkpoint_state_hash(&state), false);
    assert!(a.chain.proposal_changes.is_empty() && !a.own_signature_stands(60));
    // known from before: no new voice for it, and no way out of one others may have chosen
    let cut = ChainChange::Checkpoint { upto: 1, state_hash: checkpoint_state_hash(&state) };
    a.chain.proposal_changes.insert(60, cut.clone());
    a.chain_sign_and_gossip_approval(60);
    assert!(!a.own_signature_stands(60));
    assert_eq!([false, true].map(|local| a.lock_gate(60, &cut, 2, local)), [Some("too large".to_string()), Some("too large".to_string())]);
    assert_eq!(a.lock_forced_invalid(60, &cut, 2), None);
}

#[test]
fn a_dropped_reply_is_irreversible() {
    let (b, c) = with_customer();
    let risk = |p: Value| super::branch_run::block_row(String::new(), &b.seal(7, change(7, p), &BOTH)).risk;
    assert_eq!(risk(reply(&c.customer, 1, 1, 1)), "irreversible");
    assert_eq!([bot(&new_bot(2)), invite(2, 1), customer(&c)].map(risk), ["flagged"; 3]);
}

/// A support dump that leaves this seat names no customer and no account.
#[test]
fn a_shared_dump_names_nobody() {
    let (mut b, c) = with_customer();
    put(&mut b, reply(&c.customer, 1, 0xabc, 1));
    let mut a = seat("a", &b);
    a.propose_payload(Surface::Consulate, invite(2, 1)).expect("put up");
    let bytes = |r: molt_core::Reply| serde_json::to_vec(&r).expect("json");
    let state =
        vec![("read_chain", bytes(a.cmd_read_chain().expect("chain"))), ("list_proposals", bytes(a.every_proposal().expect("cards")))];
    let text = |s: &[(&'static str, Vec<u8>)]| s.iter().map(|(_, b)| String::from_utf8_lossy(b).into_owned()).collect::<String>();
    let kept = text(&crate::support_dump::Shared::default().state(&state));
    for s in [c.customer.clone(), hx(0xc0de + 2, 64), hx(0xabc, 64), "\"1001\"".into(), "Help".into(), context_commitment(&[7; 32])] {
        assert!(text(&state).contains(&s) && !kept.contains(&s), "{s}");
    }
}

// --- one state on every road ------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn n(&mut self, m: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 9) % m.max(1)
    }

    fn at(&mut self, len: usize) -> usize {
        usize::try_from(self.n(u64::try_from(len).expect("small"))).expect("small")
    }
}

/// An operation that often fits the group and often does not.
fn draw(g: &mut Rng, l: &[(u64, Value)], id: u64) -> Value {
    let b = g.n(2) + 1;
    let people: Vec<CustomerSet> = bots::customers(l).into_values().map(|(_, c)| c).collect();
    let open = bots::open_invites(l);
    match g.n(16) {
        0 => key(g.n(4) + 1),
        1 | 2 => match bots::bot_of(l, &hx(b, 16)) {
            None => bot(&new_bot(b)),
            Some(cur) => {
                let state = [BotState::On, BotState::On, BotState::Paused, BotState::Ended][g.at(4)];
                let state = if state == BotState::Ended && g.n(3) > 0 { BotState::On } else { state };
                let n = g.n(4);
                let machine = (g.n(3) > 0).then(|| Machine { key: hx(1 + n, 16), pk: hx(0x100 + n, 64) });
                bot(&BotSet { rev: cur.rev + 1, state, past: cur.past_with(machine.as_ref()), machine, ..cur })
            }
        },
        3 | 4 => invite(g.n(40) + 1, b),
        5 => json!({ "op": "invite_end", "invite": hx(g.n(40) + 1, 16) }),
        6 | 7 if !open.is_empty() => {
            let i = &open[g.at(open.len())];
            bots::admission(l, &i.invite, &hx(g.n(12), 64)).map_or_else(|_| invite(id + 100, b), |c| customer(&c))
        }
        8 | 9 if !people.is_empty() => {
            let c = &people[g.at(people.len())];
            let state = [CustomerState::Active, CustomerState::Blocked, CustomerState::Ended][g.at(3)];
            let back = c.state != CustomerState::Active && state == CustomerState::Active;
            customer(&CustomerSet { rev: c.rev + 1, gen: c.gen + u32::from(back), state, ..c.clone() })
        }
        10 => json!({ "op": "import_set", "import": hx(g.n(9) + 1, 16), "bot": hx(b, 16), "digest": hx(id, 64), "count": 1 + g.n(70) }),
        11 | 12 => match bots::open_import(l, &hx(b, 16)) {
            None => key(9),
            Some((set, done)) => {
                let part = u32::from(done.contains(&0));
                let size = u64::from(set.count).saturating_sub(u64::from(part) * 64).clamp(1, 64);
                let who = |c| json!({ "customer": customer_id(&set.bot, &hx(c, 64)), "state": ImportState::Blocked });
                json!({ "op": "import_admit", "import": set.import, "bot": set.bot, "part": part, "customers": (0..size).map(who).collect::<Vec<_>>() })
            }
        },
        13 => json!({ "op": "discard", "request": hx(g.n(30), 64), "key": hx(1, 16) }),
        _ if !people.is_empty() => {
            let c = &people[g.at(people.len())];
            reply(&c.customer, c.gen, id, g.n(30))
        }
        _ => key(1),
    }
}

/// Whole, block by block, from a cut at a random height, over a pruned seat
/// and over blocks another branch displaces.
fn folds_alike(rounds: u64) {
    for round in 1..=rounds {
        let mut g = Rng(round.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut b = enabled();
        let mut group_now = Vec::new();
        for id in 3..100u64 {
            let p = draw(&mut g, &group_now, id);
            b.commit(change(id, p.clone()), &BOTH);
            molt_core::consulate::fold(&mut group_now, id, &p).expect("a good shape");
        }
        let top = head(&b);
        let full = checkpoint_state(&b.blocks, top).expect("state");
        assert_eq!(group(&full), group_now, "{round}");
        let whole = genesis_seat("c", &b, b.blocks.clone());
        assert_eq!(whole.chain.consulate.group, group_now, "{round}");
        let mut steps = genesis_seat("c", &b, b.blocks[..3].to_vec());
        for block in &b.blocks[3..] {
            steps.receive_block(block.clone());
        }
        assert_eq!(steps.chain.consulate, whole.chain.consulate, "{round}: group and effects");
        for _ in 0..6 {
            let upto = 2 + g.n(top - 2);
            let at = usize::try_from(upto).expect("small") + 1;
            let blob = checkpoint_state(&b.blocks[..at], upto).expect("state");
            super::consulate::check_blob(&blob).unwrap_or_else(|e| panic!("{round} cut {upto}: {e}"));
            let blob: molt_core::CheckpointState = serde_json::from_slice(&serde_json::to_vec(&blob).expect("w")).expect("r");
            let st = fold_state(blob, &b.blocks[at..], top).expect("suffix");
            assert_eq!(checkpoint_state_hash(&st), checkpoint_state_hash(&full), "{round} cut {upto}");
        }

        // a real cut in the middle, then the rest on a pruned seat
        let mid = 3 + g.at(b.blocks.len() - 6);
        let mut other = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        for block in &b.blocks[1..mid] {
            other.commit(block.change.clone(), &BOTH);
        }
        let mut pruned = genesis_seat("a", &other, other.blocks.clone());
        let kind = pruned.cut_kind(false);
        let (_, folded) = pruned.own_cut_state(head(&other), kind).expect("state");
        let block = other.seal(head(&other) + 1, kind.change(head(&other), folded.hash), &SEATS);
        other.push(block.clone());
        pruned.receive_block(block);
        assert!(pruned.chain.checkpoint_blob.is_some(), "{round}: pruned");
        for block in &b.blocks[mid..] {
            pruned.receive_block(other.commit(block.change.clone(), &BOTH));
        }
        assert_eq!(pruned.chain.consulate.group, group_now, "{round}: over a cut at {mid}");

        // a branch switch: another tail, then back
        let mut rival = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
        for block in &b.blocks[1..mid] {
            rival.commit(block.change.clone(), &BOTH);
        }
        for id in 200..230 {
            let l = group(&checkpoint_state(&rival.blocks, head(&rival)).expect("state"));
            rival.commit(change(id, draw(&mut g, &l, id)), &BOTH);
        }
        let mut sw = genesis_seat("c", &b, b.blocks.clone());
        sw.adopt_chain(rival.blocks.clone());
        assert_eq!(sw.chain.consulate.group, group(&checkpoint_state(&rival.blocks, head(&rival)).expect("s")), "{round}");
        sw.adopt_chain(b.blocks.clone());
        assert_eq!(sw.chain.consulate, whole.chain.consulate, "{round}: and back");
    }
}

#[test]
fn random_histories_fold_alike() {
    folds_alike(2);
}

#[test]
#[ignore = "a minute"]
fn many_random_histories_fold_alike() {
    folds_alike(60);
}

/// A displaced admission leaves the invitation open for the one that took
/// its place, and a displaced reply its event.
#[test]
fn a_displaced_block_leaves_nothing_behind() {
    let (b, c) = with_customer();
    let mut st = genesis_seat("c", &b, b.blocks.clone());
    let mut before = b.clone();
    before.blocks.truncate(6);
    let l = group(&checkpoint_state(&before.blocks, 5).expect("state"));
    let other = bots::admission(&l, &hx(1, 16), &hx(2, 64)).expect("another person");
    let mut rival = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    for block in &b.blocks[1..6] {
        rival.commit(block.change.clone(), &BOTH);
    }
    rival.commit(change(77, customer(&other)), &BOTH);
    rival.commit(change(6, customer(&c)), &BOTH);
    st.adopt_chain(rival.blocks.clone());
    let people = bots::customers(&st.chain.consulate.group);
    assert_eq!(people.keys().collect::<Vec<_>>(), [&other.customer]);
    assert_eq!(st.consulate_effect(6), Some(Effect::Void(VoidReason::InviteUsed)), "the same block, now too late");

    let mut long = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    for block in &b.blocks[1..] {
        long.commit(block.change.clone(), &BOTH);
    }
    let short = long.clone();
    long.commit(change(7, reply(&c.customer, 1, 1, 1)), &BOTH);
    st.adopt_chain(long.blocks.clone());
    assert!(bots::closed_event(&st.chain.consulate.group, &hx(1, 64)).is_some());
    st.adopt_chain(short.blocks);
    assert_eq!(bots::closed_event(&st.chain.consulate.group, &hx(1, 64)), None);
    assert_eq!(st.consulate_effect(7), None);
    assert!(st.consulate_refusal(&reply(&c.customer, 1, 2, 1)).is_none(), "open as before");
    assert_eq!(st.consulate_effect(6), Some(TOOK));
}
