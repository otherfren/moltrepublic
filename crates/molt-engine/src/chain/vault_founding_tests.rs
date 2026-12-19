// SPDX-License-Identifier: GPL-3.0-or-later

//! The chain side of a vault founding (vault build plan S2): the roster-v6
//! rules at the genesis, the v5 mock left alone, and the walk's own
//! vault context (plan 1.3.8, 1.3.12, 1.3.13).

use super::test_support::*;
use super::*;
use serde_json::json;

/// A live v5 republic carrying the MOCK vault key keeps verifying, even
/// outside the vault bounds: the converse rule is for new foundings only.
#[test]
fn a_v5_genesis_with_the_mock_vault_feature_still_verifies() {
    for (members, m) in [(&["a", "b", "c", "d"][..], 2), (&["a", "b", "c"][..], 2)] {
        let b = Builder::new_with_features(members, m, &["vault"], false);
        let walk = walk_chain(&b.blocks).expect("the v5 mock verifies");
        assert!(walk.vault_ctx().is_none(), "a mock is not a vault");
    }
}

/// Historic `set_features vault` blocks keep verifying (D11 is a door
/// rule, never a block rule).
#[test]
fn a_chain_with_an_applied_mock_vault_set_features_still_verifies() {
    let mut b = Builder::new_with_features(&["a", "b", "c"], 2, &["memory"], false);
    b.commit_org(7, "set_features", "memory vault", &["a", "b"]);
    verify_chain(&b.blocks).expect("a historic set_features vault verifies");
}

/// What an older build sees: it drops the unknown `vault_pk`, recomputes
/// v5 bytes, and the founding signatures fail - the lockout rests on it.
#[test]
fn a_v6_genesis_does_not_verify_with_vault_pk_stripped() {
    let mut b = Builder::vault();
    verify_chain(&b.blocks).expect("the honest v6 genesis verifies");
    if let ChainChange::Genesis { identities, .. } = &mut b.blocks[0].change {
        for id in identities {
            id.vault_pk.clear();
        }
    }
    assert!(verify_chain(&b.blocks).is_err());
}

/// Every seat of a v6 genesis is keyed, even when every member signed.
#[test]
fn verify_genesis_rejects_a_v6_genesis_missing_a_key() {
    let mut b = Builder::vault();
    let ChainChange::Genesis { mut identities, .. } = b.blocks[0].change.clone() else {
        panic!("genesis");
    };
    identities[2].vault_pk.clear();
    b.reseal_genesis(identities);
    let err = verify_chain(&b.blocks).expect_err("a keyless seat in a v6 genesis");
    assert!(err.contains("vault key"), "{err}");
}

/// The other one-directional rules at the genesis: bounds when the vault
/// is chosen, canonical and unique keys - each over a fully re-signed table.
#[test]
fn verify_genesis_applies_the_v6_roster_rules() {
    let base = Builder::vault();
    let ChainChange::Genesis { identities, .. } = base.blocks[0].change.clone() else {
        panic!("genesis");
    };
    let mut dup = identities.clone();
    dup[1].vault_pk = dup[0].vault_pk.clone();
    let mut bad = identities;
    bad[1].vault_pk = "ff".repeat(32);
    for table in [dup, bad] {
        let mut b = base.clone();
        b.reseal_genesis(table);
        assert!(verify_chain(&b.blocks).is_err());
    }
    // E2: keys without the feature are the prepared vault, in bounds or not
    for (m, seats) in [(2, &["a", "b", "c", "d"][..]), (2, &["a", "b", "c"][..])] {
        let b = Builder::new_with_features(seats, m, &["memory"], true);
        verify_chain(&b.blocks).expect("a prepared vault verifies");
    }
    for m in [3, 1] {
        let b = Builder::new_with_features(&["a", "b", "c", "d"], m, &["vault"], true);
        let err = verify_chain(&b.blocks).expect_err("outside the bounds");
        assert!(err.contains("needs 2 <= m <= n-2"), "{err}");
    }
}

/// Plan 1.3.13: a Restored block re-keys the transport, never the vault
/// key - the walked roster keeps every founding `vault_pk`.
#[test]
fn a_membership_change_cannot_move_a_vault_pk() {
    let mut b = Builder::vault();
    let founding = verify_chain(&b.blocks).expect("genesis").identities;
    b.commit_restored("c", &molt_net::nostr_identity(&[9u8; 32], "r").1, &["a", "b"]);
    // a frame naming another key for the seat carries it nowhere
    let mut v = serde_json::to_value(&b.blocks[1].change).expect("json");
    v["vault_pk"] = json!("01".repeat(32));
    let decoded: ChainChange = serde_json::from_value(v).expect("decodes");
    assert_eq!(decoded, b.blocks[1].change, "no field carries a vault key");
    let walk = walk_chain(&b.blocks).expect("the restore verifies");
    assert_eq!(walk.head.identities, founding, "every vault key stays the founding one");
    assert_eq!(walk.vault_ctx(), crate::vault::ctx_from_founding(2, &founding).as_ref());
}

/// Plan 1.3.8: a walk takes the vault context of the chain it walks, never
/// the node's - a v5 holder walking a v6 candidate sees the v6 context,
/// and a v6 holder walking a v5 candidate sees none.
#[test]
fn the_walk_takes_the_vault_ctx_from_the_candidate_chain() {
    let v6 = Builder::vault();
    let v5 = Builder::new_with_features(&["a", "b", "c", "d"], 2, &["vault"], false);

    let holder5 = chain_peer("a", &v5, v5.blocks.clone());
    assert!(holder5.chain.head.is_some(), "the v5 holder adopted its chain");
    assert!(!holder5.is_vault_republic());
    let walk = holder5.walk_own(&v6.blocks).expect("the v6 candidate verifies");
    let ctx = walk.vault_ctx().expect("the candidate's own context").clone();
    assert_eq!(ctx.m, 2);
    assert_eq!(
        ctx.holders_in_genesis_order.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
    assert!(ctx.holders_in_genesis_order.iter().all(|h| !h.2.is_empty()));

    let holder6 = chain_peer("a", &v6, v6.blocks.clone());
    assert!(holder6.is_vault_republic());
    assert_eq!(holder6.vault_ctx(), Some(ctx));
    let walk = holder6.walk_own(&v5.blocks).expect("the v5 candidate verifies");
    assert!(walk.vault_ctx().is_none());
}

/// A v6 republic and its legacy cut at height 2 (`upto` 1), honestly signed.
fn v6_with_a_legacy_cut() -> (Builder, molt_core::CheckpointState, ChainBlock) {
    let mut b = Builder::vault();
    b.commit_applied(1, &["a", "b"]);
    let blob = checkpoint_state(&b.blocks, 1).expect("state@1");
    let cut = b.seal(
        2,
        ChainChange::Checkpoint { upto: 1, state_hash: checkpoint_state_hash(&blob) },
        &["a", "b"],
    );
    (b, blob, cut)
}

/// Only `CheckpointVault` binds `vault_pk` (checkpoint-v10), so a legacy cut
/// cannot carry the keys past the genesis: a v6 chain refuses both variants.
#[test]
fn a_v6_chain_refuses_a_legacy_checkpoint() {
    let (b, _, cut) = v6_with_a_legacy_cut();
    let mut chain = b.blocks.clone();
    chain.push(cut);
    let err = verify_chain(&chain).expect_err("a legacy cut in a v6 chain");
    assert!(err.contains("vault"), "{err}");

    let folded = ChainChange::CheckpointFolded { upto: 1, state_hash: "00".repeat(32) };
    let mut chain = b.blocks.clone();
    chain.push(b.seal(2, folded, &["a", "b"]));
    let err = verify_chain(&chain).expect_err("a folded legacy cut in a v6 chain");
    assert!(err.contains("vault"), "{err}");
}

/// No v8 anchor authenticates a `vault_pk`, so a blob carrying one never
/// bootstraps a suffix holder.
#[test]
fn a_suffix_walk_refuses_a_blob_with_vault_keys() {
    let (b, blob, cut) = v6_with_a_legacy_cut();
    let err = verify_suffix_chain(&blob, &[cut], &b.republic_id, None)
        .expect_err("a keyed blob under a v8 anchor");
    assert!(err.contains("vault"), "{err}");
}

/// The doors (S5): a vault republic proposes and co-signs only the vault
/// cut, whatever the wiki choice on the wire.
#[test]
fn a_vault_republic_proposes_and_signs_only_the_vault_cut() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::vault();
    b.commit_applied(1, &["a", "b"]);
    let mut a = chain_signer("a", &b, b.blocks.clone());
    assert!(a.is_vault_republic());
    a.cmd_propose_checkpoint().expect("the vault cut");
    assert!(a
        .chain
        .proposal_changes
        .values()
        .all(|c| matches!(c, ChainChange::CheckpointVault { wiki_folded: false, .. })));

    let mut c = chain_signer("c", &b, b.blocks.clone());
    // the legacy v8 hash is not what a vault seat attests
    let legacy = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    c.receive_checkpoint_proposal(50, 1, &legacy, false);
    assert!(c.chain.pending_sigs.is_empty(), "no co-signature on a legacy hash");
    let ours = c.own_cut_hash(1, c.cut_kind(false)).expect("own projection");
    c.receive_checkpoint_proposal(52, 1, &ours, false);
    assert!(matches!(c.chain.proposal_changes.get(&52), Some(ChainChange::CheckpointVault { .. })));
    assert!(c.chain.pending_sigs.contains_key(&52), "co-signed");
}

/// Review HIGH-1: v6 bytes of `features: None` equal those of `Some([])`,
/// so a keyed table without a feature set would let a shipper swap the
/// two under every signature. Every door refuses it.
#[test]
fn a_keyed_genesis_without_a_feature_set_is_refused() {
    let b = Builder::keyed_without_features(&["a", "b", "c", "d"], 2);
    let err = verify_chain(&b.blocks).expect_err("keys without a feature set");
    assert!(err.contains("feature set"), "{err}");
}

#[test]
fn vault_rotation_cuts_require_every_seat_in_full_and_suffix_walks() {
    let names = ["a", "b", "c", "d", "e"];
    let mut b = Builder::new_with_features(&names, 3, &["block-v2", "vault"], true);
    b.commit_org(1, "set_features", "vault-rotation", &names[..3]);
    let a = genesis_seat("a", &b, b.blocks.clone());
    let kind = a.cut_kind(false);
    let (blob, _) = a.own_cut_state(1, kind).expect("state");
    let cut = kind.change(1, checkpoint_state_hash(&blob));
    for n in [3, 4, 5] {
        let block = b.seal(2, cut.clone(), &names[..n]);
        let mut blocks = b.blocks.clone();
        blocks.push(block);
        let full = verify_chain(&blocks);
        let suffix = verify_suffix_chain(&blob, &blocks[2..], &b.republic_id, None);
        assert_eq!(full.is_ok(), n == 5, "full {n} {:?}", full.err());
        assert_eq!(suffix.is_ok(), n == 5, "suffix {n} {:?}", suffix.err());
    }
}

#[test]
fn vault_rotation_needs_an_enabled_vault_and_block_v2() {
    let names = ["a", "b", "c", "d", "e"];
    for keys in ["vault", "block-v2"] {
        let mut b = Builder::new_with_features(&names, 3, &[keys], true);
        b.commit_org(1, "set_features", "vault-rotation", &names[..3]);
        assert!(verify_chain(&b.blocks).is_err());
    }
}

#[test]
fn vault_rotation_deposits_require_the_upgrade() {
    let names = ["a", "b", "c", "d"];
    for enabled in [false, true] {
        let mut b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
        let ctx = ctx_of(&b);
        let input = molt_vault::DepositInput {
            republic_id: &b.republic_id,
            depositor: "a",
            name: "test",
            kind: "text",
            replaces: "",
            text: &molt_core::vault::SecretText("test".into()),
            ctx: &ctx,
        };
        let mut rng = crate::vault::deposit::os_rng().expect("rng");
        let (dep, _, _) = molt_vault::build_protected(&input, 100, b.key("a"), &mut rng).expect("deposit");
        if enabled {
            b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
        }
        b.commit(applied(2, op(&dep)), &names[..2]);
        let result = verify_chain(&b.blocks);
        assert_eq!(result.is_ok(), enabled, "{result:?}");
    }
}

#[test]
fn vault_rotation_checks_each_seat_before_a_vote() {
    let names = ["a", "b", "c", "d"];
    let b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
    let st = genesis_seat("a", &b, b.blocks.clone());
    let ready = cfg!(feature = "vault-lab") || molt_core::chain::VAULT_ROTATION_READY;
    assert_eq!(
        crate::net::mirror::own_caps(false).iter().any(|c| c == molt_core::chain::VAULT_ROTATION_CAP),
        ready
    );
    let refusal = st.vault_rotation_not_ready().expect("peers never announced");
    assert!(if ready { refusal.contains("has not announced") } else { refusal.contains("unavailable") }, "{refusal}");
}

#[test]
fn vault_rotation_requests_a_covering_cut_immediately() {
    let names = ["a", "b", "c", "d"];
    let mut b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
    b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
    let mut st = genesis_seat("a", &b, b.blocks.clone());
    st.maybe_auto_checkpoint();
    assert!(st.chain.proposal_changes.is_empty());
    // Exercise scheduling only. The folded hash still comes from the
    // unmodified, verified short chain.
    st.chain.applied.entry(Surface::Vault).or_default().push((Some(2), json!({"op":"rotate"})));
    st.maybe_auto_checkpoint();
    assert!(st.chain.proposal_changes.values().any(|c| matches!(c, ChainChange::CheckpointVault { .. })));
}

fn signed_epoch(
    b: &Builder,
    cert: &mut molt_core::vault::rotation::EpochCertificate,
) -> serde_json::Value {
    use molt_vault::{RotationRound, RotationStage};
    let digest = |v: &str| hex::decode(v).expect("hex").try_into().expect("digest");
    let round = RotationRound {
        republic: &b.republic_id,
        deposit: digest(&cert.secret_id),
        parent: digest(&cert.parent),
        epoch: cert.counter,
        nonce: digest(&cert.nonce),
        proposal: digest(&cert.proposal),
        depositor: &cert.depositor,
    };
    let hash = digest(&cert.digest());
    let sign = |stage, name: &str| molt_storage::identity_sign(b.key(name), &round.signing_bytes(stage, name));
    let members = genesis_of(b).0;
    cert.ready = members.iter().map(|m| sign(RotationStage::Ready, &m.member)).collect();
    cert.stored = members.iter().filter(|m| m.member != cert.depositor)
        .map(|m| sign(RotationStage::Stored(hash), &m.member)).collect();
    cert.confirmations = members.iter().map(|m| sign(RotationStage::Confirmed(hash), &m.member)).collect();
    serde_json::to_value(molt_core::vault::VaultOp::Rotate(Box::new(cert.clone()))).expect("epoch")
}

#[test]
fn vault_rotation_walk_requires_current_devices_and_a_live_parent() {
    let names = ["a", "b", "c", "d"];
    let mut b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
    b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
    let ctx = ctx_of(&b);
    let mut rng = crate::vault::deposit::os_rng().expect("rng");
    let make = |replaces: &str, rng: &mut rand_chacha::ChaCha20Rng| {
        let input = molt_vault::DepositInput {
            republic_id: &b.republic_id,
            depositor: "a",
            name: "test",
            kind: "text",
            replaces,
            text: &molt_core::vault::SecretText("test".into()),
            ctx: &ctx,
        };
        molt_vault::build_protected(&input, 100, b.key("a"), rng).expect("deposit").0
    };
    let dep = make("", &mut rng);
    let sid = molt_core::vault::secret_id(&b.republic_id, &dep);
    let replacement = make(&sid, &mut rng);
    b.commit(applied(2, op(&dep)), &names[..2]);
    let keys = genesis_of(&b).0.into_iter().map(|i| (i.member, i.nostr_pk)).collect();
    let mut cert = molt_core::vault::rotation::EpochCertificate {
        secret_id: sid.clone(),
        depositor: "a".into(),
        parent: sid,
        counter: 1,
        nonce: "ab".repeat(32),
        proposal: "cd".repeat(32),
        transcript: "ef".repeat(32),
        devices: crate::vault::rotation::device_digest(&b.republic_id, keys),
        activated_at: 150,
        commitments: vec![dep.commitments[0].clone(), replacement.commitments[1].clone()],
        ..Default::default()
    };
    let valid = signed_epoch(&b, &mut cert);
    let mut wrong = cert.clone();
    wrong.devices = "ab".repeat(32);
    let mut stale = cert.clone();
    stale.parent = "cd".repeat(32);
    stale.counter = 2;
    let st = genesis_seat("a", &b, b.blocks.clone());
    st.check_rotation_transition(&valid).expect("current version");
    let freeze = json!({"op":"freeze", "secret_id":cert.secret_id, "frozen":true});
    st.check_rotation_transition(&freeze).expect("current protected version");
    let mut invalid_freeze = freeze.clone();
    invalid_freeze["secret_id"] = json!("11".repeat(32));
    let mut frozen = b.clone();
    frozen.commit(applied(3, freeze), &names[..2]);
    verify_chain(&frozen.blocks).expect("freeze");
    let mut no_version = b.clone();
    no_version.commit(applied(3, invalid_freeze.clone()), &names[..2]);
    assert!(st.check_rotation_transition(&invalid_freeze).is_err());
    assert!(verify_chain(&no_version.blocks).is_err());
    let abort = json!({
        "op": "abort_rotation", "secret_id": cert.secret_id, "parent": cert.parent,
        "attempt": 0, "devices": cert.devices, "signatures": [],
    });
    // The contextual guard is separate from the unanimous signature check.
    st.check_rotation_transition(&abort).expect("matching abort");
    let mut stale_abort = abort.clone();
    stale_abort["attempt"] = json!(1);
    assert!(st.check_rotation_transition(&stale_abort).is_err());
    let mut a = molt_core::vault::rotation::RotationAbort {
        secret_id: cert.secret_id.clone(), parent: cert.parent.clone(),
        attempt: 0, devices: cert.devices.clone(), signatures: vec![],
    };
    a.signatures = names.iter().map(|name| {
        molt_storage::identity_sign(b.key(name), &a.signing_bytes(&b.republic_id, name))
    }).collect();
    let mut aborted = b.clone();
    let payload = serde_json::to_value(molt_core::vault::VaultOp::AbortRotation(Box::new(a))).expect("abort");
    aborted.commit(applied(3, payload), &names[..2]);
    verify_chain(&aborted.blocks).expect("unanimous abort");
    let seat = genesis_seat("a", &aborted, aborted.blocks.clone());
    let (_, folded) = seat.own_cut_state(3, seat.cut_kind(false)).expect("abort folded");
    assert_eq!(folded.vault.expect("base").deposits[0].deposit.attempt, 1);
    aborted.commit(applied(4, valid.clone()), &names[..2]);
    assert!(verify_chain(&aborted.blocks).is_err(), "pending abort excludes activation");
    let kind = st.cut_kind(false);
    let (blob, cut) = st.own_cut_state(2, kind).expect("pruned base");
    let held = Held { wiki: None, vault: cut.vault.as_ref() };
    let mut pruned = b.clone();
    pruned.commit(kind.change(2, cut.hash), &names);
    for payload in [signed_epoch(&b, &mut wrong), signed_epoch(&b, &mut stale)] {
        assert!(st.check_rotation_transition(&payload).is_err());
        let mut suffix = pruned.clone();
        suffix.commit(applied(3, payload.clone()), &names[..2]);
        assert!(walk_suffix_chain(&blob, &suffix.blocks[3..], &b.republic_id, held).is_err());
        let mut bad = b.clone();
        bad.commit(applied(3, payload), &names[..2]);
        assert!(verify_chain(&bad.blocks).is_err());
    }
    pruned.commit(applied(3, valid.clone()), &names[..2]);
    walk_suffix_chain(&blob, &pruned.blocks[3..], &b.republic_id, held).expect("valid pruned epoch");
    let mut replaced = b.clone();
    replaced.commit(applied(3, op(&replacement)), &names[..2]);
    replaced.commit(applied(4, valid.clone()), &names[..2]);
    assert!(verify_chain(&replaced.blocks).is_err());
    b.commit(applied(3, valid.clone()), &names[..2]);
    verify_chain(&b.blocks).expect("valid epoch");
    let mut pending = genesis_seat("a", &b, b.blocks.clone());
    assert!(pending.check_rotation_transition(&valid).is_err());
    assert!(pending.check_rotation_transition(&abort).is_err());
    pending.maybe_auto_checkpoint();
    assert!(pending.chain.proposal_changes.values().any(|c| matches!(c, ChainChange::CheckpointVault { .. })));
    // A restore must still be possible if a holder disappears during
    // activation. Its re-anchor invalidates just the uncut candidate.
    let mut restored = b.clone();
    restored.commit_restored("d", &"dd".repeat(32), &names[..2]);
    verify_chain(&restored.blocks).expect("restore before cut");
    let mut peer = genesis_seat("a", &restored, restored.blocks.clone());
    assert!(!peer.vault_rotation_cut_due());
    let (state, folded) = peer.own_cut_state(4, peer.cut_kind(false)).expect("restored cut");
    assert!(state.consumed_ids.contains(&3));
    assert!(folded.vault.expect("base").deposits[0].deposit.epoch.is_none());
    peer.apply_chain_to_state();
    assert!(!peer.vault_rotation_cut_due());
    b.commit(applied(4, valid), &names[..2]);
    assert!(verify_chain(&b.blocks).is_err());
}
