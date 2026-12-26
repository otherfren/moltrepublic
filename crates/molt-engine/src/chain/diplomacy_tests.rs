// SPDX-License-Identifier: GPL-3.0-or-later

//! Diplomacy on the chain: enabling, key records under real signatures, the
//! group every seat reaches, and what is checked before a signature.

use molt_core::chain::{
    BLOCK_V2_CAP, BLOCK_V2_FEATURE, CONSULATE_CAP, CONSULATE_FEATURE, FINAL_HOLD_FEATURE, RANK_FEATURE,
    VAULT_ROTATION_FEATURE,
};
use molt_core::diplomacy::{
    founding_table_hash, key_of, Effect, ModeValue, VoidReason, DIPLOMACY_CAP, DIPLOMACY_FEATURE,
    DIPLOMACY_READY,
};
use molt_core::{MoltError, ProposalId, ProposalRecord, ProposalState, Surface, WorkspaceEvent};
use molt_daokey::dkg;
use serde_json::{json, Value};

use super::rank_tests::{recover_request, seat, SEATS};
use super::test_support::*;
use super::*;

const BOTH: [&str; 2] = ["a", "b"];
const TOOK: Effect = Effect::Took;

/// 2-of-3 with `block-v2`, Diplomacy enabled at 1.
fn enabled() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", DIPLOMACY_FEATURE, &BOTH);
    b
}

fn change(id: u64, payload: Value) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Diplomacy, payload }
}

fn head(b: &Builder) -> u64 {
    b.blocks.last().expect("blocks").height
}

/// Commits `payload` under its height as the id.
fn push(b: &mut Builder, payload: Value) -> ChainBlock {
    let id = head(b) + 1;
    b.commit(change(id, payload), &BOTH)
}

pub(super) fn init(gen: u32, reason: &str) -> Value {
    json!({ "op": "key_init", "gen": gen, "reason": reason })
}

pub(super) fn mode(rev: u32, value: &str, off_rev: u32) -> Value {
    json!({ "op": "mode", "rev": rev, "value": value, "off_rev": off_rev })
}

fn contact(p: u64, rev: u32) -> Value {
    json!({ "op": "contact", "peer": format!("{p:016x}"), "rev": rev, "pk": format!("{:064x}", 900 + p),
            "name": "partner", "nonce": format!("{:064x}", 800 + p), "relays": ["wss://a.example"] })
}

pub(super) fn message(id: u64, epoch: u32) -> Value {
    json!({ "op": "message", "id": format!("{id:064x}"), "peer": format!("{:016x}", 1), "reply_to": null,
            "version": format!("{:064x}", 7_777), "epoch": epoch })
}

fn separate(p: u64) -> Value {
    json!({ "op": "separate", "peer": format!("{p:016x}"), "history": "keep" })
}

fn limit(p: u64) -> Value {
    json!({ "op": "limit", "peer": format!("{p:016x}"), "rev": 1, "bytes": 2_000_000, "was": 5_000_000, "saw": 0 })
}

fn bytes32(hex_text: &str) -> [u8; 32] {
    hex::decode(hex_text).expect("hex").try_into().expect("32 bytes")
}

/// The run of a vote, from block 0 as a reader of the design would take it.
fn run_of(b: &Builder, gen: u32, init: u64, t: u16) -> dkg::Run {
    run_at(b, gen, init, t, [9; 32])
}

fn run_at(b: &Builder, gen: u32, init: u64, t: u16, nonce: [u8; 32]) -> dkg::Run {
    let ChainChange::Genesis { identities, .. } = &b.blocks[0].change else { panic!("a genesis") };
    let n = u16::try_from(identities.len()).expect("few");
    dkg::Run::new(bytes32(&b.republic_id), init, gen, nonce, t, n, founding_table_hash(identities)).expect("a run")
}

/// A record whose attestations sign `altered(message)`. Its key is `t` real
/// points, not a dealt one: the record cannot tell.
fn record_over(b: &Builder, gen: u32, init: u64, t: u16, altered: &dyn Fn(Vec<u8>) -> Vec<u8>) -> Value {
    record_at(b, gen, init, t, [9; 32], altered)
}

pub(crate) fn record_at(b: &Builder, gen: u32, init: u64, t: u16, nonce: [u8; 32], altered: &dyn Fn(Vec<u8>) -> Vec<u8>) -> Value {
    let points: Vec<String> = (0..t)
        .map(|i| molt_storage::derive_identity_key(&[u8::try_from(i).expect("few"); 32], &format!("{gen}/{init}")).1)
        .collect();
    let commitment: Vec<[u8; 32]> = points.iter().map(|p| bytes32(p)).collect();
    let said = altered(dkg::attestation_message(&run_at(b, gen, init, t.max(2), nonce), &[5; 32], &commitment));
    let attest: Vec<String> = b.keys.iter().map(|(_, sk)| molt_storage::identity_sign(sk, &said)).collect();
    json!({ "op": "key_set", "gen": gen, "init": init, "run": hex::encode(nonce), "transcript": "05".repeat(32),
            "dao": points, "attest": attest })
}

fn record(b: &Builder, gen: u32, init: u64) -> Value {
    record_over(b, gen, init, 2, &|m| m)
}

/// Every kind of operation, void ones among them, and a seat restored on a
/// new device in between; `None` is that block.
fn history(b: &Builder) -> Vec<Option<(Value, Effect)>> {
    let mut forged = record(b, 1, 2);
    forged["attest"][2] = forged["attest"][1].clone();
    let steps = vec![
        Some((init(1, "first"), TOOK)),
        Some((forged, Effect::Void(VoidReason::KeyProof))),
        Some((record(b, 1, 2), TOOK)),
        Some((record(b, 1, 2), Effect::Void(VoidReason::Stale))),
        Some((contact(1, 1), TOOK)),
        None,
        Some((message(1, 0), TOOK)),
        Some((init(2, "planned"), TOOK)),
        Some((record(b, 2, 9), TOOK)),
        Some((mode(1, "off", 1), TOOK)),
        Some((message(2, 0), Effect::Void(VoidReason::Off))),
        Some((init(3, "compromise"), TOOK)),
        Some((record(b, 3, 13), Effect::Void(VoidReason::Off))),
        Some((mode(2, "paused", 1), TOOK)),
        Some((record(b, 3, 13), TOOK)),
        Some((separate(1), TOOK)),
        Some((limit(1), Effect::Void(VoidReason::Separated))),
    ];
    assert!(matches!(&steps[7], Some((p, _)) if p["gen"] == 2) && matches!(&steps[11], Some((p, _)) if p["gen"] == 3));
    steps
}

/// The first height of [`history`] on [`enabled`].
const FIRST: u64 = 2;

fn with_history(mut b: Builder) -> Builder {
    for step in history(&b) {
        match step {
            Some((payload, _)) => {
                push(&mut b, payload);
            }
            None => b.commit_restored("c", &"dd".repeat(32), &BOTH),
        }
    }
    b
}

pub(super) fn group(state: &molt_core::CheckpointState) -> Vec<(u64, Value)> {
    state.applied.iter().find(|(s, _)| *s == Surface::Diplomacy).map(|(_, l)| l.clone()).unwrap_or_default()
}

/// What a seat shows: the group on both of its roads and each block's effect.
pub(super) fn shown(st: &crate::State, ids: std::ops::RangeInclusive<u64>) -> (Vec<(u64, Value)>, Vec<Option<Effect>>) {
    let live = st.chain.diplomacy.group.clone();
    let readers: Vec<(u64, Value)> =
        st.chain.applied.get(&Surface::Diplomacy).into_iter().flatten().map(|(id, p)| (id.expect("an id"), p.clone())).collect();
    assert_eq!(live, readers, "the generic readers see the same group");
    (live, ids.map(|id| st.diplomacy_effect(id)).collect())
}

/// A cut over `b`'s head in the kind its republic needs, by every seat.
pub(crate) fn cut_of(b: &Builder) -> (molt_core::CheckpointState, ChainBlock) {
    let seats: Vec<&str> = b.keys.iter().map(|(m, _)| m.as_str()).collect();
    let st = genesis_seat(seats[0], b, b.blocks.clone());
    let kind = st.cut_kind(false);
    let (blob, folded) = st.own_cut_state(head(b), kind).expect("state");
    let block = b.seal(head(b) + 1, kind.change(head(b), folded.hash), &seats);
    (blob, block)
}

// --- enabling ---------------------------------------------------------------

/// Neither put up nor signed while the build's switch is off, `block-v2` is
/// missing or a seat has not announced the capability.
#[test]
fn not_ready_means_no_vote() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let older = vec![BLOCK_V2_CAP.to_string(), CONSULATE_CAP.to_string()];
    let newer = vec![BLOCK_V2_CAP.to_string(), DIPLOMACY_CAP.to_string()];
    let foreign = vec![BLOCK_V2_CAP.to_string(), "molt-diplomacy-v0".to_string()];
    let announce = |st: &mut crate::State, seat: &str, caps: &[String]| {
        st.active.as_mut().expect("active").prefs.seat_caps.insert(seat.to_string(), caps.to_vec());
    };
    let value = [a.effective_features(), vec![DIPLOMACY_FEATURE.to_string()]].concat().join(" ");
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
    a.chain.diplomacy_ready_override = Some(false);
    refused(&mut a, "diplomacy unavailable");
    a.chain.diplomacy_ready_override = Some(true);
    a.active.as_mut().expect("active").prefs.seat_caps.remove("c");
    refused(&mut a, "c has not announced");
    for behind in [&older, &foreign] {
        announce(&mut a, "c", behind);
        refused(&mut a, "c runs an older build");
    }
    announce(&mut a, "c", &newer);
    assert_eq!(a.sign_blocker(41), None, "every seat can follow");
    a.cmd_propose(Surface::Organization, payload.clone()).expect("put up");

    let mut a = seat("a", &Builder::new_with_features(&SEATS, 2, &[], false));
    a.chain.diplomacy_ready_override = Some(true);
    assert_eq!(a.diplomacy_not_ready().as_deref(), Some("needs block-v2"));
}

/// Without the seam the compiled switch decides, for the announcement too.
#[test]
fn the_compiled_switch_decides() {
    let a = seat("a", &Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false));
    let why = a.diplomacy_not_ready().expect("no seat announced");
    assert_eq!(why == "diplomacy unavailable", !DIPLOMACY_READY, "{why}");
    assert_eq!(crate::net::mirror::own_caps(true).iter().any(|c| c == DIPLOMACY_CAP), DIPLOMACY_READY);
}

/// A founding never carries the key, a vote needs `block-v2`, an operation
/// the vote: the walk refuses the chain, and a served cut state alike.
#[test]
fn the_walk_refuses_what_no_vote_enabled() {
    let founded = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, DIPLOMACY_FEATURE], false);
    assert!(verify_chain(&founded.blocks).expect_err("founded with it").contains("upgrade vote"));

    let mut no_v2 = Builder::new_with_features(&SEATS, 2, &[], false);
    no_v2.commit_org(1, "set_features", DIPLOMACY_FEATURE, &BOTH);
    assert!(verify_chain(&no_v2.blocks).expect_err("no block-v2").contains("block-v2"));

    let mut early = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    early.commit(change(1, init(1, "first")), &BOTH);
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
    let mut founded = blob.clone();
    founded.founding_features = Some(vec![BLOCK_V2_FEATURE.to_string(), DIPLOMACY_FEATURE.to_string()]);
    assert!(served(&founded).is_err(), "founded with it");
    let mut no_v2 = blob.clone();
    no_v2.founding_features = Some(Vec::new());
    super::diplomacy::check_blob(&blob).expect("with block-v2");
    super::diplomacy::check_blob(&no_v2).expect_err("without block-v2");
    let mut unproven = blob;
    let (_, list) = unproven.applied.last_mut().expect("the group");
    let (_, key) = list.iter_mut().find(|(_, p)| p["op"] == "key_set").expect("a key");
    key["dao"][0] = json!(b.pk("a"));
    assert!(served(&unproven).is_err(), "a key its seats never attested");
}

/// The refusal of a build with the switch off names the build.
#[test]
fn a_switched_off_build_says_so() {
    let b = with_history(enabled());
    let (blob, cut) = cut_of(&b);
    super::diplomacy::NOT_FOLLOWED.with(|o| o.set(true));
    let whole = verify_chain(&b.blocks).map(|_| ());
    let suffix = verify_suffix_chain(&blob, &[cut], &b.republic_id, None).map(|_| ());
    super::diplomacy::NOT_FOLLOWED.with(|o| o.set(false));
    for e in [whole, suffix] {
        assert!(e.as_ref().is_err_and(|e| e.ends_with("diplomacy: not in this build")), "{e:?}");
    }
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
    caps.extend([DIPLOMACY_CAP, molt_core::ext_store::EXT_FILES_CAP].map(String::from));
    recover_request(&mut a, &b, caps.clone());
    assert!(!a.session.notice.starts_with("recover-refused"), "{}", a.session.notice);

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let restored = "c".to_string();
    a.replace_gate_caps(&restored, &caps);
    // the prefs keep only what this build announces itself
    let ours = crate::net::mirror::own_caps(true);
    caps.retain(|c| ours.contains(c));
    assert_eq!(a.active.as_ref().expect("active").prefs.seat_caps.get(&restored), Some(&caps), "kept with the seat");
}

/// Enabled and unused, or used only in vain, the state is the frozen six
/// groups on the old layout; the first operation that takes adds the group.
#[test]
fn a_group_without_blocks_keeps_its_bytes() {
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

    push(&mut b, separate(9));
    let vain = checkpoint_state(&b.blocks, 2).expect("state");
    assert!(six(&vain) && old(&vain), "a void first operation leaves no group");
    assert_eq!(vain.consumed_ids, [1, 2], "its id is consumed");
    push(&mut b, contact(1, 1));
    let used = checkpoint_state(&b.blocks, 3).expect("state");
    assert!(molt_core::checkpoint_canonical_bytes(&used).starts_with(b"molt-chain-checkpoint-v8\0"));
    assert_eq!(used.applied.last().map(|(s, l)| (*s, l.len())), Some((Surface::Diplomacy, 1)));
}

// --- key records ------------------------------------------------------------

/// `m` decides, but no seat alone ever holds the DAO key.
#[test]
fn an_old_chain_with_m_1_gets_a_threshold_of_2() {
    let mut b = Builder::new_with_features(&SEATS, 1, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", DIPLOMACY_FEATURE, &["a"]);
    push(&mut b, init(1, "first"));
    let alone = record_over(&b, 1, 2, 1, &|m| m);
    let shared = record(&b, 1, 2);
    push(&mut b, alone);
    push(&mut b, shared.clone());
    let live = seat("a", &b);
    assert_eq!(shown(&live, 3..=4).1, [Some(Effect::Void(VoidReason::KeyProof)), Some(TOOK)]);
    let state = checkpoint_state(&b.blocks, 4).expect("state");
    assert_eq!(group(&state), live.chain.diplomacy.group);
    assert_eq!(key_of(&group(&state)).map(|k| json!(k.dao)), Some(shared["dao"].clone()));
}

/// The record a real run among the seats leaves, under their roster keys.
#[test]
fn the_record_of_a_finished_run_is_taken() {
    use std::collections::BTreeMap;
    fn done<S, T>(r: Result<dkg::Unstored<S>, Box<dkg::Refused<T>>>) -> S {
        r.unwrap_or_else(|e| panic!("{}", e.error)).stored()
    }
    let mut b = enabled();
    push(&mut b, init(1, "first"));
    let ChainChange::Genesis { identities, .. } = b.blocks[0].change.clone() else { panic!("a genesis") };
    let run = seat("a", &b).diplomacy_run(2, 1, [9; 32]).expect("the chain names the run");
    assert_eq!(run, run_of(&b, 1, 2, 2));
    let sig = |hex_text: String| <[u8; 64]>::try_from(hex::decode(hex_text).expect("hex")).expect("64 bytes");
    let sign = |s: u16, m: &[u8]| sig(molt_storage::identity_sign(&b.keys[usize::from(s) - 1].1, m));
    let by_roster = |s: u16, m: &[u8], sig: &[u8; 64]| {
        molt_storage::identity_verify(&identities[usize::from(s) - 1].identity_pk, m, &hex::encode(sig))
    };
    let dealing: Vec<_> = (1..=3u16)
        .map(|s| {
            let mut rng = <rand_chacha::ChaCha20Rng as rand_chacha::rand_core::SeedableRng>::from_seed([u8::try_from(s).expect("few"); 32]);
            dkg::Dealing::start(run.clone(), s, &mut rng, |m: &[u8]| sign(s, m)).expect("start").stored()
        })
        .collect();
    let first: BTreeMap<u16, Vec<u8>> = dealing.iter().map(|d| (d.seat(), d.round1())).collect();
    let fixed: Vec<_> = dealing
        .into_iter()
        .map(|d| {
            let others = first.iter().filter(|(s, _)| **s != d.seat());
            let others = others.map(|(s, f)| (*s, dkg::Round1::check(&run, *s, f, &by_roster).expect("round 1"))).collect();
            done(d.fix(&others))
        })
        .collect();
    let second: BTreeMap<u16, _> = fixed.iter().map(|f| (f.seat(), f.round2().expect("round 2"))).collect();
    let held: Vec<_> = fixed
        .into_iter()
        .map(|f| {
            let others = second.iter().filter(|(s, _)| **s != f.seat());
            let others = others.map(|(s, to)| (*s, f.check_round2(*s, &to[&f.seat()]).expect("round 2"))).collect();
            done(f.hold(&others))
        })
        .collect();
    let attest: Vec<String> = held
        .iter()
        .map(|h| hex::encode(sign(h.seat(), &dkg::attestation_message(&run, h.transcript(), h.commitment()))))
        .collect();
    let dao: Vec<String> = held[0].commitment().iter().map(hex::encode).collect();
    let record = json!({ "op": "key_set", "gen": 1, "init": 2, "run": "09".repeat(32),
                         "transcript": hex::encode(held[0].transcript()), "dao": dao, "attest": attest });
    push(&mut b, record);
    let a = seat("a", &b);
    assert_eq!(a.diplomacy_effect(3), Some(TOOK));
    let key = key_of(&a.chain.diplomacy.group).expect("a key");
    assert_eq!(key.key(), hex::encode(held[0].group().key()), "the DAO key is the group's");
}

// --- one state on every road ------------------------------------------------

/// From genesis or from a cut at any height, folded live or rebuilt, every
/// holder has the same group, hash and effects - keys attested after the cut
/// and after a restore included.
#[test]
fn suffix_and_full_holder_reach_one_state() {
    let b = with_history(enabled());
    let top = head(&b);
    let full = checkpoint_state(&b.blocks, top).expect("state");
    let want: Vec<Option<Effect>> = history(&b).into_iter().map(|s| s.map(|(_, e)| e)).collect();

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

    // one seat prunes at a cut, one keeps the whole chain; the next key
    // reaches both
    let (blob, cut) = cut_of(&b);
    let mut on_cut = b.clone();
    on_cut.push(cut.clone());
    let mut whole = one_by_one;
    live.receive_block(cut);
    assert!(live.chain.checkpoint_blob.is_some(), "pruned");
    assert_eq!(live.diplomacy_run(7, 1, [1; 32]), whole.diplomacy_run(7, 1, [1; 32]));
    assert_eq!(shown(&live, FIRST..=top).0, group(&blob));
    let next_init = push(&mut on_cut, init(4, "planned"));
    let good = record(&on_cut, 4, top + 2);
    let mut forged = good.clone();
    forged["attest"][0] = forged["attest"][1].clone();
    let after = [next_init, push(&mut on_cut, forged), push(&mut on_cut, good)];
    let mut pruned_walk = blob.clone();
    for block in &after {
        live.receive_block(block.clone());
        fold_one(&mut pruned_walk, block, None).expect("follows");
    }
    whole.chain.checkpoint_blob = None;
    whole.adopt_chain(on_cut.blocks.clone());
    let late = [Some(TOOK), Some(Effect::Void(VoidReason::KeyProof)), Some(TOOK)];
    assert_eq!(shown(&live, top + 2..=top + 4).1, late, "from the cut");
    assert_eq!(shown(&whole, top + 2..=top + 4).1, late, "from genesis");
    assert_eq!(live.chain.diplomacy.group, whole.chain.diplomacy.group);
    assert_eq!(live.chain.diplomacy.group, group(&pruned_walk));

    let mut again = genesis_seat("c", &b, Vec::new());
    again.set_checkpoint_blob(Some(blob));
    again.adopt_chain(live.chain.blocks.clone());
    assert_eq!(again.chain.diplomacy, live.chain.diplomacy);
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
        let before = (st.chain.diplomacy.clone(), st.chain.applied.clone());
        assert!(!before.0.group.is_empty());
        st.active.as_ref().expect("active").handle.clone().close(None);
        drop(st);
        let (opened, _) = molt_storage::open_workspace(&dir).expect("open");
        assert_eq!(opened.manifest.version, molt_core::STORAGE_VERSION_DIPLOMACY);
        let (blob, blocks) = opened.read_chain().expect("chain");
        assert_eq!(blob.is_some(), prune);
        let mut back = genesis_seat("a", &b, Vec::new());
        back.set_checkpoint_blob(blob);
        back.adopt_chain(blocks);
        assert_eq!((back.chain.diplomacy.clone(), back.chain.applied.clone()), before, "prune={prune}");
    }
}

/// A cut with the group present verifies on both roads, prunes, and the
/// chain goes on, whichever other features run.
#[test]
fn a_cut_works_beside_every_other_feature() {
    let names = ["a", "b", "c", "d"];
    for bits in 0..32u32 {
        let on = |i: u32| bits >> i & 1 == 1;
        let (vault, rotation, rank, hold, consulate) = (on(0), on(1), on(2), on(3), on(4));
        if rotation && !vault {
            continue;
        }
        let mut founded = vec![BLOCK_V2_FEATURE];
        if vault {
            founded.push("vault");
        }
        founded.sort_unstable();
        let mut b = Builder::new_with_features(&names, 2, &founded, vault);
        let votes = [
            (rotation, VAULT_ROTATION_FEATURE),
            (rank, RANK_FEATURE),
            (hold, FINAL_HOLD_FEATURE),
            (consulate, CONSULATE_FEATURE),
            (true, DIPLOMACY_FEATURE),
        ];
        for (_, key) in votes.into_iter().filter(|(on, _)| *on) {
            let id = head(&b) + 1;
            b.commit_org(id, "set_features", key, &BOTH);
        }
        let first = head(&b) + 1;
        push(&mut b, init(1, "first"));
        let key = record(&b, 1, first);
        push(&mut b, key);
        push(&mut b, separate(5));
        if consulate {
            let id = head(&b) + 1;
            let paused = json!({ "op": "mode", "rev": 1, "value": "paused", "off_rev": 0 });
            b.commit(ChainChange::Applied { proposal_id: id, surface: Surface::Consulate, payload: paused }, &BOTH);
        }
        let label = format!("vault={vault} rotation={rotation} rank={rank} hold={hold} consulate={consulate}");
        let (blob, cut) = cut_of(&b);
        assert_eq!(group(&blob).iter().map(|(i, _)| *i).collect::<Vec<_>>(), [first, first + 1], "{label}");
        let mut st = genesis_seat("c", &b, b.blocks.clone());
        st.receive_block(cut.clone());
        assert_eq!(st.chain.blocks.len(), 1, "{label}: pruned");
        b.push(cut.clone());
        let last = push(&mut b, contact(1, 1)).height;
        let upto = usize::try_from(cut.height).expect("small");
        verify_chain(&b.blocks).unwrap_or_else(|e| panic!("{label}: full {e}"));
        verify_suffix_chain(&blob, &b.blocks[upto..], &b.republic_id, None).unwrap_or_else(|e| panic!("{label}: suffix {e}"));
        for block in &b.blocks[upto + 1..] {
            st.receive_block(block.clone());
        }
        assert_eq!(st.chain.head.as_ref().map(|h| h.height), Some(head(&b)), "{label}: goes on");
        let ids = [first, first + 1, first + 2, last];
        assert_eq!(ids.map(|i| st.diplomacy_effect(i)), [Some(TOOK), Some(TOOK), None, Some(TOOK)], "{label}");
        let again = cut_of(&b).1;
        b.push(again);
        verify_chain(&b.blocks).unwrap_or_else(|e| panic!("{label}: a second cut {e}"));
    }
}

// --- checks before a signature ----------------------------------------------

/// A malformed payload rejects the chain, so it is stopped at every door.
#[test]
fn a_malformed_operation_never_reaches_a_signature() {
    let b = enabled();
    let mut unknown = contact(1, 1);
    unknown["extra"] = json!(1);
    let mut short = contact(1, 1);
    short["pk"] = json!("ab");
    for bad in [json!({ "op": "key_set" }), json!({}), json!({ "op": "wiki_base" }), unknown, short, mode(0, "on", 0)] {
        let mut on_chain = b.clone();
        push(&mut on_chain, bad.clone());
        assert!(verify_chain(&on_chain.blocks).is_err(), "the walk refuses {bad}");
        let mut a = seat("a", &b);
        a.receive_block(on_chain.blocks[2].clone());
        assert_eq!(a.chain.head.as_ref().map(|h| h.height), Some(1), "not appended: {bad}");

        assert!(a.propose_payload(Surface::Diplomacy, bad.clone()).is_err(), "not put up: {bad}");
        wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(40), surface: Surface::Diplomacy, payload: bad.clone() });
        assert!(!a.proposals.contains_key(&40), "not kept: {bad}");
        // a card that got in anyway, e.g. from an older log
        a.proposals.insert(41, ProposalRecord::new(Surface::Diplomacy, bad.clone(), "b".into()));
        assert!(a.sign_blocker(41).is_some(), "not signed: {bad}");
        a.approve_unsigned(41);
        a.rebase_pending_approvals();
        assert!(!a.own_signature_stands(41), "not signed again: {bad}");
        assert!(a.lock_forced_invalid(41, &change(41, bad.clone()), 2).is_some(), "not under the lock: {bad}");
    }
}

/// A key record that does not prove its key is not put up or signed; what the
/// vote check says is what the fold does.
#[test]
fn an_unproven_key_is_not_signed() {
    let mut b = enabled();
    push(&mut b, init(1, "first"));
    let mut a = seat("a", &b);
    let good = record(&b, 1, 2);
    for seat in 0..SEATS.len() {
        let mut forged = good.clone();
        forged["attest"][seat] = good["attest"][(seat + 1) % SEATS.len()].clone();
        let e = a.diplomacy_refusal(&forged).expect("refused").to_string();
        assert_eq!(e, "key not proven", "every seat attests, {seat} too");
    }
    let mut forged = good.clone();
    forged["attest"][0] = forged["attest"][2].clone();
    let e = a.propose_payload(Surface::Diplomacy, forged.clone()).expect_err("not put up");
    assert_eq!(e.to_string(), "diplomacy: key not proven");
    for (id, payload, why) in [(50, forged, Some("diplomacy: key not proven")), (51, good, None)] {
        wire(&mut a, "b", id, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Diplomacy, payload });
        assert_eq!(a.sign_blocker(id).as_deref(), why);
    }
}

/// However often a card is looked at, its proof is checked once; another
/// record, a changed one and one of another run are each checked for themselves.
#[test]
fn a_proof_is_checked_once() {
    let runs = || super::diplomacy::PROOFS_RUN.with(std::cell::Cell::take);
    let mut b = enabled();
    push(&mut b, init(1, "first"));
    let a = seat("a", &b);
    // a run no other test looks at
    let good = record_at(&b, 1, 2, 2, [0x51; 32], &|m| m);
    let mut forged = good.clone();
    forged["attest"][0] = good["attest"][1].clone();
    let mut moved = good.clone();
    moved["run"] = json!("0a".repeat(32));
    runs();
    for (payload, taken) in [(&good, true), (&forged, false), (&moved, false), (&good, true), (&forged, false)] {
        for _ in 0..3 {
            assert_eq!(a.diplomacy_refusal(payload).is_none(), taken);
        }
    }
    assert_eq!(runs(), 3);
}

/// Over the bound no seat puts up or signs a key, and none pays for its proof;
/// a chain that holds one is followed all the same.
#[test]
fn a_republic_of_too_many_seats_makes_no_key() {
    assert!([(2, 3), (40, 40), (28, 55)].iter().all(|(t, n)| crate::diplomacy::key_fits(*t, *n)));
    assert!([(41, 40), (29, 56), (255, 255)].iter().all(|(t, n)| !crate::diplomacy::key_fits(*t, *n)));
    let names: Vec<String> = (0..56).map(|i| format!("s{i:02}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut b = Builder::new_with_features(&names, 29, &[BLOCK_V2_FEATURE], false);
    let signers = &names[..29];
    b.commit_org(1, "set_features", DIPLOMACY_FEATURE, signers);
    let mut a = seat("s00", &b);
    let set = json!({ "op": "key_set", "gen": 1, "init": 2, "run": "01".repeat(32), "transcript": "02".repeat(32),
                      "dao": vec!["03".repeat(32); 29], "attest": vec!["04".repeat(64); 56] });
    super::diplomacy::PROOFS_RUN.with(|c| c.set(0));
    for p in [init(1, "first"), set] {
        assert_eq!(a.diplomacy_refusal(&p).expect("refused").to_string(), "too many seats for a key");
        assert_eq!(a.diplomacy_moot(&p).as_deref(), Some("too many seats for a key"));
        assert!(a.propose_payload(Surface::Diplomacy, p).is_err());
    }
    assert_eq!(super::diplomacy::PROOFS_RUN.with(std::cell::Cell::get), 0);
    let block = b.commit(change(2, init(1, "first")), signers);
    verify_chain(&b.blocks).expect("the walk knows no bound");
    a.receive_block(block);
    assert_eq!(a.diplomacy_effect(2), Some(TOOK));
}

/// An approval given while the operation would take is not repeated once
/// another block made it void; the card stays and says why.
#[test]
fn a_superseded_card_is_not_signed_again() {
    let mut b = enabled();
    push(&mut b, contact(1, 1));
    let mut a = seat("a", &b);
    let edit = |name: &str| {
        let mut c = contact(1, 2);
        c["name"] = json!(name);
        c
    };
    for (id, name) in [(50, "mine"), (51, "theirs")] {
        wire(&mut a, "b", id, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Diplomacy, payload: edit(name) });
        a.chain_sign_and_gossip_approval(id);
        assert!(a.own_signature_stands(id));
    }
    assert_eq!(a.view(50, &a.proposals[&50]).moot, None);
    a.receive_block(b.commit(change(51, edit("theirs")), &BOTH));
    assert_eq!(a.proposals[&51].state, ProposalState::Applied);
    assert_eq!(a.proposals[&50].state, ProposalState::Proposed, "the card stays");
    assert!(!a.own_signature_stands(50), "no signature at the new height");
    assert_eq!(a.sign_blocker(50).as_deref(), Some("diplomacy: superseded"));
    assert!(matches!(a.cmd_approve(ProposalId(50), None), Err(MoltError::CannotSign(_))));
    assert_eq!(a.view(50, &a.proposals[&50]).moot.as_deref(), Some("superseded"));
    // under the lock: no leader proposes it and no seat accepts it freely,
    // but one a majority already accepted completes, as a void block
    let late = change(50, edit("mine"));
    assert_eq!(a.lock_gate(50, &late, 4, false).as_deref(), Some("diplomacy: superseded"));
    assert_eq!(a.lock_forced_invalid(50, &late, 4), None);
    a.receive_block(b.commit(late, &["b", "c"]));
    let card = a.view(50, &a.proposals[&50]);
    assert_eq!((card.state, card.void.as_deref()), (ProposalState::Applied, Some("superseded")));
    assert_eq!(a.view(51, &a.proposals[&51]).void, None);
}

/// A card that arrives before the vote waits for it.
#[test]
fn a_card_waits_for_the_enabling_vote() {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let mut a = seat("a", &b);
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(40), surface: Surface::Diplomacy, payload: contact(1, 1) });
    assert_eq!(a.sign_blocker(40).as_deref(), Some("diplomacy: not enabled"));
    assert!(matches!(a.propose_payload(Surface::Diplomacy, contact(1, 1)), Err(MoltError::FeatureDisabled(_))));
    assert!(matches!(a.propose_payload(Surface::Diplomacy, mode(1, "paused", 0)), Err(MoltError::FeatureDisabled(_))));
    assert!(matches!(a.cmd_approve(ProposalId(40), None), Err(MoltError::FeatureDisabled(_))));
    assert!(a.lock_forced_invalid(40, &change(40, contact(1, 1)), 1).is_some());
    let vote = b.commit_org_block(1, "set_features", DIPLOMACY_FEATURE, &BOTH);
    assert_eq!(a.lock_forced_invalid(1, &vote.change, 1), None, "the vote itself seals");
    a.receive_block(vote);
    assert_eq!(a.sign_blocker(40), None);

    let old = Builder::new_with_features(&SEATS, 2, &[], false);
    let vote = old.clone().commit_org_block(1, "set_features", DIPLOMACY_FEATURE, &BOTH);
    let mut a = seat("a", &old);
    assert!(a.lock_forced_invalid(1, &vote.change, 1).is_some(), "without block-v2 it pins the height");
    a.receive_block(vote);
    assert_eq!(a.chain.head.as_ref().map(|h| h.height), Some(0));
}

// --- the switch -------------------------------------------------------------

/// Off leaves the switch, a separation and giving up the key; paused leaves
/// every vote.
#[test]
fn only_three_votes_pass_while_off() {
    let mut b = enabled();
    push(&mut b, contact(1, 1));
    push(&mut b, mode(1, "paused", 0));
    push(&mut b, init(1, "first"));
    let key = record(&b, 1, 4);
    push(&mut b, key);
    let mut a = seat("a", &b);
    assert_eq!(a.status().diplomacy_mode, Some(ModeValue::Paused));
    assert!(a.feature_on(Surface::Diplomacy));
    a.propose_payload(Surface::Diplomacy, contact(2, 1)).expect("paused: a contact");
    a.propose_payload(Surface::Diplomacy, message(1, 0)).expect("paused: a message");
    a.cmd_select_surface(Surface::Diplomacy).expect("shown");

    a.receive_block(push(&mut b, mode(2, "off", 2)));
    assert_eq!(a.session.surface, Surface::Chat, "the hidden pane is left");
    let status = a.status();
    assert_eq!(status.diplomacy_mode, Some(ModeValue::Off));
    assert!(!status.features.iter().any(|f| f == DIPLOMACY_FEATURE) && !a.feature_on(Surface::Diplomacy));
    assert!(a.effective_features().iter().any(|f| f == DIPLOMACY_FEATURE), "the key stays");
    assert!(a.cmd_select_surface(Surface::Diplomacy).is_err());
    for refused in [contact(3, 1), message(2, 2), limit(1), init(2, "planned")] {
        let e = a.propose_payload(Surface::Diplomacy, refused).expect_err("off");
        assert!(matches!(e, MoltError::FeatureDisabled(_)), "{e}");
    }
    let open: Vec<u64> = a.proposals.iter().filter(|(_, p)| p.state == ProposalState::Proposed).map(|(id, _)| *id).collect();
    assert_eq!(open.len(), 2, "the open cards stay");
    for id in open {
        assert_eq!(a.sign_blocker(id).as_deref(), Some("diplomacy: switched off"));
        assert_eq!(a.view(id, &a.proposals[&id]).moot, None, "switched on again it can pass");
    }
    for passes in [mode(3, "on", 2), separate(1), init(2, "compromise")] {
        let Ok(molt_core::Reply::Proposed { id, .. }) = a.propose_payload(Surface::Diplomacy, passes.clone()) else {
            panic!("refused while off: {passes}");
        };
        assert_eq!(a.sign_blocker(id.0), None);
        assert!(a.own_signature_stands(id.0), "signed: {passes}");
    }
    a.receive_block(push(&mut b, mode(3, "on", 2)));
    assert!(a.feature_on(Surface::Diplomacy));
    assert_eq!(a.diplomacy_mode().off_rev, 2, "messages from before stay cancelled");

    a.reset_workspace_state();
    assert_eq!(a.chain.diplomacy, DiplomacyLive::default(), "nothing reaches the next workspace");
}

/// A seat that catches up over a served cut leaves the hidden pane too.
#[test]
fn an_off_behind_a_served_cut_leaves_the_pane() {
    let mut b = enabled();
    let mut a = seat("a", &b);
    a.cmd_select_surface(Surface::Diplomacy).expect("shown");
    push(&mut b, contact(1, 1));
    let (blob, cut) = cut_of(&b);
    b.push(cut.clone());
    let off = push(&mut b, mode(1, "off", 1));
    for block in [cut, off] {
        a.chain.pending_blocks.insert(block.height, block);
    }
    a.chain.served_blobs.insert("b".to_string(), std::sync::Arc::new(blob));
    a.try_adopt_from_blob();
    assert_eq!((a.diplomacy_mode().value, a.session.surface), (ModeValue::Off, Surface::Chat));
}

/// The generic `propose` is no door, and an absent feature shows no mode.
#[test]
fn the_generic_propose_is_refused() {
    let mut a = seat("a", &enabled());
    let e = a.cmd_propose(Surface::Diplomacy, contact(1, 1)).expect_err("no door");
    assert_eq!(e.to_string(), "diplomacy: use the diplomacy commands");
    assert!(!a.proposals.values().any(|p| p.surface == Surface::Diplomacy));
    let plain = seat("a", &Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false));
    assert_eq!(plain.status().diplomacy_mode, None);
    assert!(!serde_json::to_string(&plain.status()).expect("json").contains("diplomacy_mode"));
}

// --- what others see --------------------------------------------------------

/// What a partner may have heard, and a deletion, are not taken back by
/// dropping the block.
#[test]
fn what_left_the_dao_is_irreversible() {
    let b = enabled();
    let risk = |p: Value| super::branch_run::block_row(String::new(), &b.seal(2, change(2, p), &BOTH)).risk;
    let purge = json!({ "op": "purge", "peer": format!("{:016x}", 1) });
    let left = [message(1, 0), contact(1, 1), limit(1), separate(1), record(&b, 1, 1), purge];
    assert_eq!(left.map(risk), ["irreversible"; 6]);
    let profile = json!({ "op": "profile", "rev": 1, "name": "one", "desc": "", "logo": false });
    let cancel = json!({ "op": "cancel", "id": format!("{:064x}", 1) });
    assert_eq!([init(1, "first"), mode(1, "off", 1), profile, cancel].map(risk), ["flagged"; 4]);
}

/// A support dump that leaves this seat names counts and the mode.
#[test]
fn a_shared_dump_carries_counts_and_the_mode_only() {
    let mut a = seat("a", &with_history(enabled()));
    // the pre-check would leave out the name before the dump does
    a.session.settings.consulate_check = false;
    let mut open = contact(2, 1);
    open["name"] = json!("an open card");
    a.propose_payload(Surface::Diplomacy, open).expect("put up");
    let bytes = |r: molt_core::Reply| serde_json::to_vec(&r).expect("json");
    let state = vec![
        ("status", bytes(molt_core::Reply::Status(a.status()))),
        ("read_chain", bytes(a.cmd_read_chain().expect("chain"))),
        ("list_proposals", bytes(a.every_proposal().expect("cards"))),
    ];
    let raw = state.iter().map(|(_, b)| String::from_utf8_lossy(b).into_owned()).collect::<String>();
    let kept = crate::support_dump::Shared::default().state(&state);
    let text = kept.iter().map(|(_, b)| String::from_utf8_lossy(b).into_owned()).collect::<String>();
    let secrets =
        ["partner", "an open card", "a.example", &format!("{:016x}", 1), &format!("{:064x}", 901), &format!("{:064x}", 1)].map(str::to_string);
    for s in secrets {
        assert!(raw.contains(&s) && !text.contains(&s), "{s}");
    }
    let status: Value = serde_json::from_slice(&kept[0].1).expect("json");
    assert_eq!(status["diplomacy_mode"], json!("paused"));
    let row = status["surfaces"].as_array().expect("rows").iter().find(|r| r["surface"] == "diplomacy").expect("a row").clone();
    assert_eq!((row["applied"].clone(), row["pending"].clone()), (json!(a.chain.diplomacy.group.len()), json!(1)));
}
