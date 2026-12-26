// SPDX-License-Identifier: GPL-3.0-or-later

//! The Consulate on the chain: enabling, the group every seat reaches, and
//! what is checked before a signature.

use molt_core::chain::{
    BLOCK_V2_CAP, BLOCK_V2_FEATURE, CONSULATE_CAP, CONSULATE_FEATURE, CONSULATE_READY, FINAL_HOLD_FEATURE,
    RANK_FEATURE, VAULT_ROTATION_FEATURE,
};
use molt_core::consulate::{Effect, ModeValue, VoidReason};
use molt_core::{MoltError, ProposalId, ProposalRecord, ProposalState, Surface, WorkspaceEvent};
use serde_json::{json, Value};

use super::rank_tests::{recover_request, seat, SEATS};
use super::test_support::*;
use super::*;

const BOTH: [&str; 2] = ["a", "b"];

/// 2-of-3 with `block-v2`, the Consulate enabled at 1.
fn enabled() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    b
}

fn change(id: u64, payload: Value) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Consulate, payload }
}

fn key(k: u64, rev: u32, desc: &str) -> Value {
    json!({
        "op": "key_set", "key": format!("{k:016x}"), "rev": rev, "gen": 1, "pk": format!("{k:064x}"),
        "past": [], "overlap_secs": 0, "desc": desc,
        "limits": { "open": null, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null },
    })
}

fn vote(op: &str, request: u64, version: u64) -> Value {
    json!({ "op": op, "request": format!("{request:064x}"), "key": format!("{:016x}", 1), "version": format!("{version:064x}") })
}

fn discard(request: u64) -> Value {
    json!({ "op": "discard", "request": format!("{request:064x}"), "key": format!("{:016x}", 1) })
}

fn revoke(k: u64) -> Value {
    json!({ "op": "key_revoke", "key": format!("{k:016x}") })
}

fn mode(rev: u32, value: &str, off_rev: u32) -> Value {
    json!({ "op": "mode", "rev": rev, "value": value, "off_rev": off_rev })
}

const TOOK: Effect = Effect::Took;

/// A history with every kind of operation and void ones among them.
fn history() -> Vec<(Value, Effect)> {
    vec![
        (revoke(9), Effect::Void(VoidReason::UnknownKey)),
        (key(1, 1, "one"), TOOK),
        (key(1, 1, "again"), Effect::Void(VoidReason::Stale)),
        (key(2, 1, "two"), TOOK),
        (key(1, 2, "edited"), TOOK),
        (vote("approach", 7, 1), TOOK),
        (vote("answer", 7, 2), TOOK),
        (discard(7), Effect::Void(VoidReason::Decided)),
        (discard(8), TOOK),
        (mode(1, "off", 1), TOOK),
        (vote("answer", 9, 1), Effect::Void(VoidReason::Off)),
        (revoke(2), TOOK),
        (mode(1, "on", 1), Effect::Void(VoidReason::Stale)),
        (mode(2, "paused", 1), TOOK),
        (vote("answer", 9, 1), TOOK),
    ]
}

/// The first height of [`history`] on [`enabled`].
const FIRST: u64 = 2;

/// `b` with [`history`]; each block's id is its height.
fn with_history(mut b: Builder) -> Builder {
    for (payload, _) in history() {
        let id = u64::try_from(b.blocks.len()).expect("small");
        b.commit(change(id, payload), &BOTH);
    }
    b
}

fn head(b: &Builder) -> u64 {
    b.blocks.last().expect("blocks").height
}

fn group(state: &molt_core::CheckpointState) -> Vec<(u64, Value)> {
    state.applied.iter().find(|(s, _)| *s == Surface::Consulate).map(|(_, l)| l.clone()).unwrap_or_default()
}

/// What a seat shows of the Consulate: the group on both of its roads and
/// each block's effect.
fn shown(st: &crate::State, ids: std::ops::RangeInclusive<u64>) -> (Vec<(u64, Value)>, Vec<Option<Effect>>) {
    let live = st.chain.consulate.group.clone();
    let readers: Vec<(u64, Value)> =
        st.chain.applied.get(&Surface::Consulate).into_iter().flatten().map(|(id, p)| (id.expect("an id"), p.clone())).collect();
    assert_eq!(live, readers, "the generic readers see the same group");
    (live, ids.map(|id| st.consulate_effect(id)).collect())
}

/// A cut over `b`'s head in the kind its republic needs, by every seat.
fn cut_of(b: &Builder) -> (molt_core::CheckpointState, ChainBlock) {
    let seats: Vec<&str> = b.keys.iter().map(|(m, _)| m.as_str()).collect();
    let st = genesis_seat(seats[0], b, b.blocks.clone());
    let kind = st.cut_kind(false);
    let (blob, folded) = st.own_cut_state(head(b), kind).expect("state");
    let block = b.seal(head(b) + 1, kind.change(head(b), folded.hash), &seats);
    (blob, block)
}

// --- enabling ---------------------------------------------------------------

/// A proposal enabling `keys` on top of what is on.
fn enabling(st: &crate::State, keys: &[&str]) -> Value {
    let on = st.effective_features();
    let all: Vec<&str> = on.iter().map(String::as_str).chain(keys.iter().copied()).collect();
    json!({ "op": "set_features", "value": all.join(" ") })
}

/// Where a vault is possible the Consulate comes after it or in the same
/// vote; where none is, it goes without. The chain itself takes both orders.
#[test]
fn enabling_asks_for_the_vault_where_one_is_possible() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    const FOUR: [&str; 4] = ["a", "b", "c", "d"];
    let signer = |b: &Builder, seats: &[&str]| {
        let (mut a, tmp, dir) = crate::tests::stored_chain_signer(b, "a", seats);
        let caps = vec![BLOCK_V2_CAP.to_string(), CONSULATE_CAP.to_string()];
        for seat in &seats[1..] {
            a.active.as_mut().expect("active").prefs.seat_caps.insert((*seat).to_string(), caps.clone());
        }
        (a, tmp, dir)
    };
    let b = Builder::new_with_features(&FOUR, 2, &[BLOCK_V2_FEATURE], true);
    let (mut a, _tmp, _dir) = signer(&b, &FOUR);
    let alone = enabling(&a, &[CONSULATE_FEATURE]);
    let e = a.cmd_propose(Surface::Organization, alone.clone()).expect_err("the vault first");
    assert!(e.to_string().contains("needs the Vault"), "{e}");
    // an older seat put it up: still signed
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(41), surface: Surface::Organization, payload: alone });
    assert_eq!(a.sign_blocker(41), None);
    let both = enabling(&a, &["vault", CONSULATE_FEATURE]);
    a.cmd_propose(Surface::Organization, both).expect("one vote for both");

    // one block with both is a chain like any other
    let mut one = Builder::new_with_features(&FOUR, 2, &[BLOCK_V2_FEATURE], true);
    one.commit_org(1, "set_features", "vault consulate", &BOTH);
    verify_chain(&one.blocks).expect("both in one block");
    let st = genesis_seat("a", &one, one.blocks.clone());
    assert!(st.is_vault_republic() && st.consulate_enabled());

    // the vault is on
    let mut on = Builder::new_with_features(&FOUR, 2, &[BLOCK_V2_FEATURE], true);
    on.commit_org(1, "set_features", "vault", &BOTH);
    let (mut a, _tmp, _dir) = signer(&on, &FOUR);
    let vote = enabling(&a, &[CONSULATE_FEATURE]);
    a.cmd_propose(Surface::Organization, vote).expect("free");

    // no vault is possible: the bounds, then a republic without vault keys
    for (seats, vault_keys) in [(&SEATS[..], true), (&FOUR[..], false)] {
        let b = Builder::new_with_features(seats, 2, &[BLOCK_V2_FEATURE], vault_keys);
        let (mut a, _tmp, _dir) = signer(&b, seats);
        let vote = enabling(&a, &[CONSULATE_FEATURE]);
        a.cmd_propose(Surface::Organization, vote).expect("without the vault");
    }
}

/// Enabled without the vault, as older builds allowed: the switch works on
/// and another feature vote is not held to the rule.
#[test]
fn a_consulate_without_the_vault_stays() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    const FOUR: [&str; 4] = ["a", "b", "c", "d"];
    let mut b = Builder::new_with_features(&FOUR, 2, &[BLOCK_V2_FEATURE], true);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &FOUR);
    let more = enabling(&a, &["quests"]);
    a.cmd_propose(Surface::Organization, more).expect("another feature");
    for value in [ModeValue::Off, ModeValue::Paused] {
        a.cmd_consulate_mode(value).expect("the switch");
    }
}

/// Neither put up nor signed while the build's switch is off, `block-v2` is
/// missing or a seat has not announced the capability.
#[test]
fn enabling_waits_for_every_seat() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let older = vec![BLOCK_V2_CAP.to_string()];
    let newer = vec![BLOCK_V2_CAP.to_string(), CONSULATE_CAP.to_string()];
    let announce = |st: &mut crate::State, seat: &str, caps: &[String]| {
        st.active.as_mut().expect("active").prefs.seat_caps.insert(seat.to_string(), caps.to_vec());
    };
    let value = [a.effective_features(), vec![CONSULATE_FEATURE.to_string()]].concat().join(" ");
    let payload = json!({ "op": "set_features", "value": value });
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(41), surface: Surface::Organization, payload: payload.clone() });
    announce(&mut a, "b", &newer);
    announce(&mut a, "c", &newer);
    let refused = |a: &mut crate::State, why: &str| {
        assert_eq!(a.sign_blocker(41).as_deref(), Some(why), "not signed");
        let e = a.cmd_propose(Surface::Organization, payload.clone()).expect_err("not put up");
        assert_eq!(e.to_string(), format!("bad payload: {why}"));
        assert!(a.cmd_approve(ProposalId(41), None).is_err(), "not approved");
    };
    a.chain.consulate_ready_override = Some(false);
    refused(&mut a, "consulate unavailable");
    a.chain.consulate_ready_override = Some(true);
    a.active.as_mut().expect("active").prefs.seat_caps.remove("c");
    refused(&mut a, "c has not announced");
    announce(&mut a, "c", &older);
    refused(&mut a, "c runs an older build");
    announce(&mut a, "c", &newer);
    assert_eq!(a.sign_blocker(41), None, "every seat can follow");
    a.cmd_propose(Surface::Organization, payload.clone()).expect("put up");

    let old = Builder::new_with_features(&SEATS, 2, &[], false);
    let mut a = seat("a", &old);
    a.chain.consulate_ready_override = Some(true);
    assert_eq!(a.consulate_not_ready().as_deref(), Some("needs block-v2"));
}

/// Without the seam the compiled switch decides, for the announcement too.
#[test]
fn the_compiled_switch_decides() {
    let a = seat("a", &Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false));
    let why = a.consulate_not_ready().expect("no seat announced");
    assert_eq!(why == "consulate unavailable", !CONSULATE_READY, "{why}");
    assert_eq!(crate::net::mirror::own_caps(true).iter().any(|c| c == CONSULATE_CAP), CONSULATE_READY);
}

/// A founding never carries the key, a vote needs `block-v2`, an operation
/// the vote: the walk refuses the chain, and a served cut state alike.
#[test]
fn the_walk_refuses_what_no_vote_enabled() {
    let founded = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, CONSULATE_FEATURE], false);
    assert!(verify_chain(&founded.blocks).expect_err("founded with it").contains("upgrade vote"));

    let mut no_v2 = Builder::new_with_features(&SEATS, 2, &[], false);
    no_v2.commit_org(1, "set_features", CONSULATE_FEATURE, &BOTH);
    assert!(verify_chain(&no_v2.blocks).expect_err("no block-v2").contains("block-v2"));

    let mut early = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    early.commit(change(1, key(1, 1, "")), &BOTH);
    assert!(verify_chain(&early.blocks).expect_err("not enabled").contains("not enabled"));

    let b = with_history(enabled());
    let (blob, cut) = cut_of(&b);
    let served = |blob: &molt_core::CheckpointState| {
        let anchor = b.seal(cut.height, ChainChange::Checkpoint { upto: blob.upto, state_hash: checkpoint_state_hash(blob) }, &SEATS);
        verify_suffix_chain(blob, &[anchor], &b.republic_id, None)
    };
    served(&blob).expect("the honest state");
    let mut unvoted = blob.clone();
    unvoted.applied[0].1.clear();
    assert!(served(&unvoted).is_err(), "a group nobody enabled");
    let mut founded = blob;
    founded.founding_features = Some(vec![BLOCK_V2_FEATURE.to_string(), CONSULATE_FEATURE.to_string()]);
    assert!(served(&founded).is_err(), "founded with it");
}

#[test]
fn a_restore_without_the_capability_is_refused() {
    let b = enabled();
    let mut a = seat("a", &b);
    a.recovery.tickets.insert("t".to_string(), "c".to_string());
    let mut caps = vec![BLOCK_V2_CAP.to_string()];
    recover_request(&mut a, &b, caps.clone());
    assert_eq!(a.session.notice, "recover-refused:c:c's device runs an older build");
    a.session.notice.clear();
    caps.extend([CONSULATE_CAP, molt_core::ext_store::EXT_FILES_CAP].map(String::from));
    recover_request(&mut a, &b, caps);
    assert!(!a.session.notice.starts_with("recover-refused"), "{}", a.session.notice);
}

// --- bytes ------------------------------------------------------------------

/// The cut, vote and founding bytes of a republic without the feature, as
/// v0.2.0 makes them.
#[test]
fn a_republic_without_it_keeps_its_bytes() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_applied(1, &BOTH);
    b.commit_org(2, "set_name", "Chess Circle", &BOTH);
    let state = checkpoint_state(&b.blocks, 2).expect("state");
    let hash = |bytes: &[u8]| molt_storage::content_hash(bytes);
    let v2 = b.v2_from;
    let vote = signing_bytes(&b.republic_id, 2, &b.blocks[2].prev, &b.blocks[2].change, v2);
    let founding = approval_bytes(&b.republic_id, 0, &b.blocks[0].change);
    assert_eq!(
        [checkpoint_state_hash(&state), hash(&vote), hash(&founding), b.head_hash.clone()],
        [
            "dc4aaa76c4ddcaa3a9054979176643d23ff32a13ec77778b84dea6816ef1f8eb",
            "d1f764fc258467bfabffb906cb0116bbfae1966603ea58bca3948d0eef483132",
            "1f528337e1a75a4cedd1bf325f4761f67c98c5e3d37404726200d3911d295092",
            "d14e5ad32a389cd4ebb74bdbea68c50a9b94e4a65356c90d8525b420e69dea2b",
        ]
    );
}

/// Enabled and unused, or used only in vain, the state is the frozen six
/// groups on the old layout; the first operation that takes adds the group.
#[test]
fn a_cut_before_the_first_block_keeps_its_bytes() {
    let mut b = enabled();
    let unused = checkpoint_state(&b.blocks, 1).expect("state");
    let six = |s: &molt_core::CheckpointState| s.applied.iter().map(|(sf, _)| *sf).collect::<Vec<_>>() == Surface::CHECKPOINT_V7_SURFACES;
    let old = |s: &molt_core::CheckpointState| molt_core::checkpoint_canonical_bytes(s).starts_with(b"molt-chain-checkpoint-v7\0");
    assert!(six(&unused) && old(&unused));
    // an older build hashes the same state: to it the key is one more word
    let ChainChange::Applied { payload, .. } = &b.blocks[1].change else { panic!("a vote") };
    let mut by_hand = checkpoint_state(&b.blocks, 0).expect("state");
    by_hand.applied[0].1.push((1, payload.clone()));
    by_hand.consumed_ids.push(1);
    by_hand.upto = 1;
    assert_eq!(checkpoint_state_hash(&unused), checkpoint_state_hash(&by_hand));

    b.commit(change(2, revoke(9)), &BOTH);
    let vain = checkpoint_state(&b.blocks, 2).expect("state");
    assert!(six(&vain) && old(&vain), "a void first operation leaves no group");
    assert_eq!(vain.consumed_ids, [1, 2], "its id is consumed");
    b.commit(change(3, key(1, 1, "")), &BOTH);
    let used = checkpoint_state(&b.blocks, 3).expect("state");
    assert!(molt_core::checkpoint_canonical_bytes(&used).starts_with(b"molt-chain-checkpoint-v8\0"));
    assert_eq!(used.applied.last().map(|(s, l)| (*s, l.len())), Some((Surface::Consulate, 1)));
}

// --- one state on every road ------------------------------------------------

/// From genesis or from a cut at any height, folded live or rebuilt, every
/// holder has the same group, hash and effects.
#[test]
fn suffix_and_full_holder_reach_one_state() {
    let b = with_history(enabled());
    let top = head(&b);
    let full = checkpoint_state(&b.blocks, top).expect("state");
    let want: Vec<Option<Effect>> = history().into_iter().map(|(_, e)| Some(e)).collect();

    let mut live = seat("c", &b);
    assert_eq!(shown(&live, FIRST..=top), (group(&full), want.clone()), "rebuilt from the whole chain");
    let mut one_by_one = genesis_seat("c", &b, b.blocks[..2].to_vec());
    for block in &b.blocks[2..] {
        one_by_one.receive_block(block.clone());
    }
    assert_eq!(shown(&one_by_one, FIRST..=top), (group(&full), want.clone()), "folded block by block");

    for upto in 1..top {
        let mut below = b.clone();
        below.blocks.truncate(usize::try_from(upto).expect("small") + 1);
        let blob = checkpoint_state(&below.blocks, upto).expect("state");
        let blob: molt_core::CheckpointState =
            serde_json::from_slice(&serde_json::to_vec(&blob).expect("write")).expect("read");
        let rest = &b.blocks[usize::try_from(upto).expect("small") + 1..];
        let state = fold_state(blob, rest, top).expect("suffix");
        assert_eq!(checkpoint_state_hash(&state), checkpoint_state_hash(&full), "cut at {upto}");
        assert_eq!(group(&state), group(&full), "cut at {upto}");
    }

    // a seat that prunes at a cut keeps what the state holds and no more,
    // before and after a reopen
    let (blob, cut) = cut_of(&b);
    let mut on_cut = b.clone();
    on_cut.push(cut.clone());
    live.receive_block(cut);
    assert!(live.chain.checkpoint_blob.is_some(), "pruned");
    let last = on_cut.commit(change(90, vote("answer", 9, 5)), &BOTH);
    live.receive_block(last);
    let (live_group, live_effects) = shown(&live, FIRST..=top);
    assert_eq!(live_group, group(&blob));
    for (id, (e, known)) in (FIRST..).zip(want.into_iter().zip(live_effects)) {
        let kept = live_group.iter().any(|(i, _)| *i == id);
        assert_eq!(known, kept.then_some(e).flatten(), "{id}: only what the state still shows");
    }
    assert_eq!(live.consulate_effect(90), Some(Effect::Void(VoidReason::Decided)));
    let mut again = genesis_seat("c", &b, Vec::new());
    again.set_checkpoint_blob(Some(blob));
    again.adopt_chain(live.chain.blocks.clone());
    assert_eq!(again.chain.consulate, live.chain.consulate);
    assert_eq!(again.chain.applied, live.chain.applied);
}

/// The chain as the disk gives it back, whole and pruned, behind the wall.
#[test]
fn a_reopen_reaches_the_same_state() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = with_history(enabled());
    for prune in [false, true] {
        let (mut st, _tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
        if prune {
            st.receive_block(cut_of(&b).1);
            assert!(st.chain.checkpoint_blob.is_some());
        }
        assert!(st.persist_chain_now(), "durable");
        let before = (st.chain.consulate.clone(), st.chain.applied.clone());
        st.active.as_ref().expect("active").handle.clone().close(None);
        drop(st);
        let (opened, _) = molt_storage::open_workspace(&dir).expect("open");
        assert_eq!(opened.manifest.version, molt_core::STORAGE_VERSION_CONSULATE);
        let (blob, blocks) = opened.read_chain().expect("chain");
        assert_eq!(blob.is_some(), prune);
        let mut back = genesis_seat("a", &b, Vec::new());
        back.set_checkpoint_blob(blob);
        back.adopt_chain(blocks);
        assert_eq!((back.chain.consulate.clone(), back.chain.applied.clone()), before, "prune={prune}");
    }
}

/// A cut with the group present verifies on both roads, prunes, and the
/// chain goes on, whichever other features run.
#[test]
fn a_cut_works_beside_every_other_feature() {
    let names = ["a", "b", "c", "d"];
    for bits in 0..16u32 {
        let on = |i: u32| bits >> i & 1 == 1;
        let (vault, rotation, rank, hold) = (on(0), on(1), on(2), on(3));
        if rotation && !vault {
            continue;
        }
        let mut founded = vec![BLOCK_V2_FEATURE];
        if vault {
            founded.push("vault");
        }
        founded.sort_unstable();
        let mut b = Builder::new_with_features(&names, 2, &founded, vault);
        let mut id = 1;
        for (_, key) in [(rotation, VAULT_ROTATION_FEATURE), (rank, RANK_FEATURE), (hold, FINAL_HOLD_FEATURE), (true, CONSULATE_FEATURE)]
            .into_iter()
            .filter(|(on, _)| *on)
        {
            b.commit_org(id, "set_features", key, &BOTH);
            id += 1;
        }
        let first = id;
        for payload in [key(1, 1, "one"), key(1, 1, "late"), vote("answer", 7, 1)] {
            b.commit(change(id, payload), &BOTH);
            id += 1;
        }
        let label = format!("vault={vault} rotation={rotation} rank={rank} hold={hold}");
        let (blob, cut) = cut_of(&b);
        assert_eq!(group(&blob).iter().map(|(i, _)| *i).collect::<Vec<_>>(), [first, first + 2], "{label}");
        let mut st = genesis_seat("c", &b, b.blocks.clone());
        st.receive_block(cut.clone());
        assert_eq!(st.chain.blocks.len(), 1, "{label}: pruned");
        b.push(cut.clone());
        b.commit(change(id, discard(7)), &BOTH);
        b.commit(change(id + 1, discard(8)), &BOTH);
        let upto = usize::try_from(cut.height).expect("small");
        verify_chain(&b.blocks).unwrap_or_else(|e| panic!("{label}: full {e}"));
        verify_suffix_chain(&blob, &b.blocks[upto..], &b.republic_id, None).unwrap_or_else(|e| panic!("{label}: suffix {e}"));
        for block in &b.blocks[upto + 1..] {
            st.receive_block(block.clone());
        }
        assert_eq!(st.chain.head.as_ref().map(|h| h.height), Some(head(&b)), "{label}: goes on");
        let want = [Some(TOOK), None, Some(TOOK), Some(Effect::Void(VoidReason::Decided)), Some(TOOK)];
        let ids = [first, first + 1, first + 2, id, id + 1];
        assert_eq!(ids.map(|i| st.consulate_effect(i)), want, "{label}");
        let again = cut_of(&b).1;
        let mut next = b.clone();
        next.push(again);
        verify_chain(&next.blocks).unwrap_or_else(|e| panic!("{label}: a second cut {e}"));
    }
}

/// Enough signatures do not carry a group no fold makes.
#[test]
fn a_cut_with_a_group_no_fold_makes_is_refused() {
    let b = enabled();
    let anchored = |list: Vec<(u64, Value)>| {
        let mut blob = checkpoint_state(&b.blocks, 1).expect("state");
        blob.applied.push((Surface::Consulate, list));
        let cut = b.seal(2, ChainChange::Checkpoint { upto: 1, state_hash: checkpoint_state_hash(&blob) }, &SEATS);
        verify_suffix_chain(&blob, &[cut], &b.republic_id, None)
    };
    anchored(vec![(5, key(1, 1, "one"))]).expect("a sound one");
    for bad in [vec![], vec![(5, json!({ "op": "nonsense" }))], vec![(5, mode(1, "on", 0)), (6, mode(2, "on", 0))]] {
        assert!(anchored(bad.clone()).is_err(), "{bad:?}");
    }
}

/// The refusal of a build with the switch off names the build.
#[test]
fn a_switched_off_build_says_so() {
    let b = with_history(enabled());
    let (blob, cut) = cut_of(&b);
    super::consulate::NOT_FOLLOWED.with(|o| o.set(true));
    let whole = verify_chain(&b.blocks).map(|_| ());
    let suffix = verify_suffix_chain(&blob, &[cut], &b.republic_id, None).map(|_| ());
    super::consulate::NOT_FOLLOWED.with(|o| o.set(false));
    for e in [whole, suffix] {
        assert!(e.as_ref().is_err_and(|e| e.ends_with("consulate: not in this build")), "{e:?}");
    }
}

// --- checks before a signature ----------------------------------------------

/// A malformed payload rejects the chain, so it is stopped at every door.
#[test]
fn a_malformed_operation_never_reaches_a_signature() {
    let b = enabled();
    let good = key(1, 1, "one");
    let mut unknown = good.clone();
    unknown["extra"] = json!(1);
    let mut short = good.clone();
    short["pk"] = json!("ab");
    for bad in [json!({ "op": "key_set" }), json!({}), json!({ "op": "wiki_base" }), unknown, short, mode(0, "on", 0)] {
        let mut on_chain = b.clone();
        on_chain.commit(change(2, bad.clone()), &BOTH);
        assert!(verify_chain(&on_chain.blocks).is_err(), "the walk refuses {bad}");
        let mut a = seat("a", &b);
        a.receive_block(on_chain.blocks[2].clone());
        assert_eq!(a.chain.head.as_ref().map(|h| h.height), Some(1), "not appended: {bad}");

        assert!(a.propose_payload(Surface::Consulate, bad.clone()).is_err(), "not put up: {bad}");
        wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(40), surface: Surface::Consulate, payload: bad.clone() });
        assert!(!a.proposals.contains_key(&40), "not kept: {bad}");
        // a card that got in anyway, e.g. from an older log
        a.proposals.insert(41, ProposalRecord::new(Surface::Consulate, bad.clone(), "b".into()));
        assert!(a.sign_blocker(41).is_some(), "not signed: {bad}");
        a.approve_unsigned(41);
        a.rebase_pending_approvals();
        assert!(!a.own_signature_stands(41), "not signed again: {bad}");
        assert!(a.lock_forced_invalid(41, &change(41, bad.clone()), 2).is_some(), "not under the lock: {bad}");
    }
}

/// An approval given while the operation would take is not repeated once
/// another block made it void; the card stays and says why.
#[test]
fn a_superseded_card_is_not_signed_again() {
    let mut b = enabled();
    b.commit(change(2, key(1, 1, "one")), &BOTH);
    let mut a = seat("a", &b);
    for (id, desc) in [(50, "mine"), (51, "theirs")] {
        wire(&mut a, "b", id, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Consulate, payload: key(1, 2, desc) });
        a.chain_sign_and_gossip_approval(id);
        assert!(a.own_signature_stands(id));
    }
    assert_eq!(a.view(50, &a.proposals[&50]).moot, None);
    let block = b.commit(change(51, key(1, 2, "theirs")), &BOTH);
    a.receive_block(block);
    assert_eq!(a.proposals[&51].state, ProposalState::Applied);
    assert_eq!(a.proposals[&50].state, ProposalState::Proposed, "the card stays");
    assert!(!a.own_signature_stands(50), "no signature at the new height");
    assert_eq!(a.sign_blocker(50).as_deref(), Some("consulate: superseded"));
    assert!(matches!(a.cmd_approve(ProposalId(50), None), Err(MoltError::CannotSign(_))));
    assert_eq!(a.view(50, &a.proposals[&50]).moot.as_deref(), Some("superseded"));
    // under the lock: no leader proposes it and no seat accepts it freely,
    // but one a majority already accepted completes, as a void block
    let late = change(50, key(1, 2, "mine"));
    assert_eq!(a.lock_gate(50, &late, 4, false).as_deref(), Some("consulate: superseded"));
    assert_eq!(a.lock_forced_invalid(50, &late, 4), None);
    let block = b.commit(late, &["b", "c"]);
    a.receive_block(block);
    let card = a.view(50, &a.proposals[&50]);
    assert_eq!((card.state, card.void.as_deref()), (ProposalState::Applied, Some("superseded")));
    assert_eq!(a.view(51, &a.proposals[&51]).void, None);
}

/// A card that arrives before the vote waits for it.
#[test]
fn a_card_waits_for_the_enabling_vote() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(40), surface: Surface::Consulate, payload: key(1, 1, "") });
    assert_eq!(a.sign_blocker(40).as_deref(), Some("consulate: not enabled"));
    assert!(matches!(a.propose_payload(Surface::Consulate, key(1, 1, "")), Err(MoltError::FeatureDisabled(_))));
    assert!(matches!(a.cmd_approve(ProposalId(40), None), Err(MoltError::FeatureDisabled(_))));
    assert!(a.lock_forced_invalid(40, &change(40, key(1, 1, "")), 1).is_some());
    let vote = b.commit_org_block(1, "set_features", CONSULATE_FEATURE, &BOTH);
    assert_eq!(a.lock_forced_invalid(1, &vote.change, 1), None, "the vote itself seals");
    a.receive_block(vote);
    assert_eq!(a.sign_blocker(40), None);

    let old = Builder::new_with_features(&SEATS, 2, &[], false);
    let vote = old.clone().commit_org_block(1, "set_features", CONSULATE_FEATURE, &BOTH);
    let mut a = seat("a", &old);
    assert!(a.lock_forced_invalid(1, &vote.change, 1).is_some(), "without block-v2 it pins the height");
    a.receive_block(vote);
    assert_eq!(a.chain.head.as_ref().map(|h| h.height), Some(0));
}

// --- the switch -------------------------------------------------------------

/// Off leaves the switch and a revoke; paused leaves every vote.
#[test]
fn mode_votes_pass_while_off() {
    let mut b = enabled();
    b.commit(change(2, key(1, 1, "one")), &BOTH);
    b.commit(change(3, mode(1, "paused", 0)), &BOTH);
    let mut a = seat("a", &b);
    assert_eq!(a.status().consulate_mode, Some(ModeValue::Paused));
    assert!(a.feature_on(Surface::Consulate));
    a.propose_payload(Surface::Consulate, key(2, 1, "two")).expect("paused: a key");
    let behind = a.propose_payload(Surface::Consulate, vote("answer", 7, 1)).expect_err("no store here");
    assert_eq!(behind.to_string(), "consulate: waiting for the other members' data", "paused is not what stops it");
    a.cmd_select_surface(Surface::Consulate).expect("shown");

    let off = b.commit(change(4, mode(2, "off", 2)), &BOTH);
    a.receive_block(off);
    assert_eq!(a.session.surface, Surface::Chat, "the hidden pane is left");
    let status = a.status();
    assert_eq!(status.consulate_mode, Some(ModeValue::Off));
    assert!(!status.features.iter().any(|f| f == CONSULATE_FEATURE) && !a.feature_on(Surface::Consulate));
    assert!(a.effective_features().iter().any(|f| f == CONSULATE_FEATURE), "the key stays");
    assert!(a.cmd_select_surface(Surface::Consulate).is_err());
    for refused in [key(3, 1, ""), vote("answer", 8, 1), vote("approach", 8, 1), discard(8)] {
        let e = a.propose_payload(Surface::Consulate, refused).expect_err("off");
        assert!(matches!(e, MoltError::FeatureDisabled(_)), "{e}");
    }
    let open: Vec<u64> = a.proposals.iter().filter(|(_, p)| p.state == ProposalState::Proposed).map(|(id, _)| *id).collect();
    assert_eq!(open.len(), 1, "the open card stays");
    for id in open {
        assert_eq!(a.sign_blocker(id).as_deref(), Some("consulate: switched off"));
        assert_eq!(a.view(id, &a.proposals[&id]).moot, None, "switched on again it can pass");
    }
    for passes in [mode(3, "on", 2), revoke(1)] {
        let Ok(molt_core::Reply::Proposed { id, .. }) = a.propose_payload(Surface::Consulate, passes.clone()) else {
            panic!("refused while off: {passes}");
        };
        assert_eq!(a.sign_blocker(id.0), None);
        assert!(a.own_signature_stands(id.0), "signed: {passes}");
    }
    a.receive_block(b.commit(change(5, mode(3, "on", 2)), &BOTH));
    assert!(a.feature_on(Surface::Consulate));
    assert_eq!(a.consulate_mode().off_rev, 2, "requests from before stay closed");
}

/// The generic `propose` is no door, and an absent feature shows no mode.
#[test]
fn the_generic_propose_is_refused() {
    let mut a = seat("a", &enabled());
    let e = a.cmd_propose(Surface::Consulate, key(1, 1, "")).expect_err("no door");
    assert_eq!(e.to_string(), "consulate: use the consulate commands");
    assert!(!a.proposals.values().any(|p| p.surface == Surface::Consulate));
    let plain = seat("a", &Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false));
    assert_eq!(plain.status().consulate_mode, None);
    assert!(!serde_json::to_string(&plain.status()).expect("json").contains("consulate_mode"));
}

// --- what others see --------------------------------------------------------

#[test]
fn a_dropped_decision_is_irreversible() {
    let b = enabled();
    let message = json!({ "op": "message", "id": "11".repeat(32), "key": "0000000000000001" });
    let risk = |p: Value| super::branch_run::block_row(String::new(), &b.seal(2, change(2, p), &BOTH)).risk;
    assert_eq!([vote("answer", 1, 1), discard(1), message].map(risk), ["irreversible"; 3]);
    let others = [key(1, 1, ""), revoke(1), mode(1, "off", 1), vote("approach", 1, 1)];
    assert_eq!(others.map(risk), ["flagged"; 4]);
}

/// A support dump that leaves this seat names counts and the mode.
#[test]
fn a_shared_dump_carries_counts_and_the_mode_only() {
    let mut a = seat("a", &with_history(enabled()));
    a.propose_payload(Surface::Consulate, key(3, 1, "an open card")).expect("put up");
    let bytes = |r: molt_core::Reply| serde_json::to_vec(&r).expect("json");
    let state = vec![
        ("status", bytes(molt_core::Reply::Status(a.status()))),
        ("read_chain", bytes(a.cmd_read_chain().expect("chain"))),
        ("list_proposals", bytes(a.every_proposal().expect("cards"))),
    ];
    let raw = state.iter().map(|(_, b)| String::from_utf8_lossy(b).into_owned()).collect::<String>();
    let kept = crate::support_dump::Shared::default().state(&state);
    let text = kept.iter().map(|(_, b)| String::from_utf8_lossy(b).into_owned()).collect::<String>();
    let secrets = ["edited", "an open card", &format!("{:016x}", 1), &format!("{:064x}", 7), &format!("{:064x}", 2)].map(str::to_string);
    for s in secrets {
        assert!(raw.contains(&s) && !text.contains(&s), "{s}");
    }
    let status: Value = serde_json::from_slice(&kept[0].1).expect("json");
    assert_eq!(status["consulate_mode"], json!("paused"));
    let row = status["surfaces"].as_array().expect("rows").iter().find(|r| r["surface"] == "consulate").expect("a row").clone();
    assert_eq!((row["applied"].clone(), row["pending"].clone()), (json!(a.chain.consulate.group.len()), json!(1)));
}

// --- at random ------------------------------------------------------------------

/// Whole, block by block, from a checkpoint and over a branch switch.
fn folds_alike(rounds: usize) {
    let mut x = 88172645463325252u64;
    let mut n = |m: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 9) % m
    };
    for round in 0..rounds {
        let mut b = enabled();
        let start = checkpoint_state(&b.blocks, 1).expect("state");
        let mut model = start.clone();
        for h in 2..90u64 {
            let g = group(&model);
            let m = molt_core::consulate::mode_of(&g);
            let k = n(5) + 1;
            let cur = molt_core::consulate::key_of(&g, &format!("{k:016x}"));
            let p = match n(12) {
                0..=2 => {
                    let mut p = key(k, 1, "d");
                    if let Some(c) = cur {
                        p = serde_json::to_value(molt_core::consulate::ConsulateOp::KeySet(c.clone())).expect("json");
                        p["rev"] = json!(c.rev + u32::try_from(n(2)).expect("small"));
                        if n(2) == 0 {
                            let mut past = vec![c.pk.clone()];
                            past.extend(c.past.clone());
                            past.truncate(8);
                            p["gen"] = json!(c.gen + 1);
                            p["pk"] = json!(format!("{:064x}", if n(6) == 0 { k } else { h * 1000 }));
                            p["past"] = json!(past);
                            p["overlap_secs"] = json!(n(100));
                        } else {
                            p["desc"] = json!(format!("e{h}"));
                        }
                    }
                    p
                }
                3 if n(4) == 0 => revoke(k),
                4 => {
                    let v = n(3);
                    let r = m.rev + u32::try_from(n(2)).expect("small");
                    mode(r.max(1), ["on", "paused", "off"][usize::try_from(v).expect("small")], if v == 2 { r } else { m.off_rev })
                }
                5 | 6 => vote("approach", n(12), n(3)),
                7 | 8 => vote("answer", n(40), n(3)),
                9 => discard(n(40)),
                _ => json!({ "op": "settings", "rev": molt_core::consulate::settings_of(&g).rev + 1, "retention_secs": 3600 + n(9),
                    "limits": { "open": 5, "bytes": 5_000_000, "per_min": 5, "per_hour": 20, "polls_per_min": 60 } }),
            };
            // malformed or repeated ids never reach a block
            let p = if molt_core::consulate::check(&p).is_err() { discard(h + 1000) } else { p };
            b.commit(change(h, p), &BOTH);
            model = checkpoint_state(&b.blocks, h).expect("folds");
            super::consulate::check_blob(&model).expect("an honest cut is never refused");
        }
        let top = head(&b);
        let full = checkpoint_state(&b.blocks, top).expect("state");
        let whole = seat("c", &b);
        let mut steps = genesis_seat("c", &b, b.blocks[..2].to_vec());
        for block in &b.blocks[2..] {
            steps.receive_block(block.clone());
        }
        assert_eq!(shown(&whole, 2..=top), shown(&steps, 2..=top), "{round}");
        assert_eq!(whole.chain.consulate, steps.chain.consulate);
        assert_eq!(shown(&whole, 2..=top).0, group(&full), "{round}");
        for upto in (1..top).step_by(7) {
            let at = usize::try_from(upto).expect("small") + 1;
            let blob = checkpoint_state(&b.blocks[..at], upto).expect("state");
            let blob: molt_core::CheckpointState = serde_json::from_slice(&serde_json::to_vec(&blob).expect("w")).expect("r");
            let st = fold_state(blob.clone(), &b.blocks[at..], top).expect("suffix");
            assert_eq!(checkpoint_state_hash(&st), checkpoint_state_hash(&full), "{round} cut {upto}");
        }
        // a branch switch: back to a prefix and forward again
        let mut sw = genesis_seat("c", &b, b.blocks.clone());
        sw.adopt_chain(b.blocks[..40].to_vec());
        assert_eq!(group(&checkpoint_state(&b.blocks[..40], 39).expect("s")), sw.chain.consulate.group);
        sw.adopt_chain(b.blocks.clone());
        assert_eq!(sw.chain.consulate, whole.chain.consulate, "{round}");
    }
}

#[test]
fn random_histories_fold_alike() {
    folds_alike(1);
}

#[test]
#[ignore = "a minute"]
fn many_random_histories_fold_alike() {
    folds_alike(60);
}
