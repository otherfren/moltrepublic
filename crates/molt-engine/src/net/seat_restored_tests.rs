// SPDX-License-Identifier: GPL-3.0-or-later

//! N3: an old device stops on a sealed restore of its own seat that it
//! learns by catch-up, derived from the chain's working anchor.

use crate::chain::test_support::{genesis_seat, propose, wire, Builder};
use molt_core::{ChainChange, ChannelRef, Command, MembershipOp, MoltError, ProposalId, Surface, WorkspaceEvent};
use serde_json::json;

/// Dora's founding device key (seat index 2 of the keyed builder).
fn old_device() -> zeroize::Zeroizing<Vec<u8>> {
    let (entropy, npk, _) = Builder::seat_keys(2);
    let (sk, pk) = molt_net::nostr_identity(&entropy, "t");
    assert_eq!(pk, npk, "the founding anchor is this device's key");
    zeroize::Zeroizing::new(sk.to_vec())
}

/// The key a restore by link brings.
fn new_device() -> (zeroize::Zeroizing<Vec<u8>>, String) {
    let (sk, pk) = molt_net::nostr_identity(&[9u8; 32], "t");
    (zeroize::Zeroizing::new(sk.to_vec()), pk)
}

fn on_device(st: &mut crate::State, sk: zeroize::Zeroizing<Vec<u8>>) {
    st.nostr = Some(crate::NostrTransport { sk, relays: vec!["ws://relay.example".to_string()], rotation_seed: [0u8; 32] });
}

fn restore_of_dora(b: &Builder, npk: &str) -> ChainChange {
    ChainChange::Membership {
        op: MembershipOp::Restored,
        member: "dora".to_string(),
        identity_pk: b.pk("dora"),
        nostr_pk: Some(npk.to_string()),
        relays: Vec::new(),
        consent: None,
    }
}

/// Dora's old device with its own card open (its signature stands at 1);
/// the founding builder, and the builder with dora's restore sealed at 1.
fn old_device_with_open_card() -> (Builder, Builder, crate::State, u64) {
    let base = Builder::new_with_features(&["petra", "walter", "dora"], 2, &["memory"], true);
    let mut st = genesis_seat("dora", &base, base.blocks.clone());
    on_device(&mut st, old_device());
    let id = propose(&mut st, Surface::Memory, json!({ "op": "add_note", "title": "one" }));
    assert!(st.own_signature_stands(id), "dora co-signed its own card at 1");
    let mut restored = base.clone();
    restored.commit(restore_of_dora(&base, &new_device().1), &["petra", "walter"]);
    (base, restored, st, id)
}

/// The restore reaches the old device by catch-up, not by a re-key merge.
fn learn_restore(st: &mut crate::State, restored: &Builder) {
    wire(st, "petra", 10, WorkspaceEvent::Committed(restored.blocks[1].clone()));
    assert_eq!(st.chain.head.as_ref().expect("head").height, 1, "the restore applied");
}

fn chat() -> Command {
    Command::Chat { body: "hi".to_string(), quote: None, channel: ChannelRef::Group }
}

/// A decision at 1 sealed by petra and walter that beats the restore.
fn lower_contender(base: &Builder, restored: &Builder) -> molt_core::ChainBlock {
    let than = crate::chain::block_hash(&base.republic_id, &restored.blocks[1]);
    (0..40u64)
        .map(|i| {
            let change = ChainChange::Applied {
                proposal_id: 900 + i,
                surface: Surface::Memory,
                payload: json!({ "op": "add_note", "id": i }),
            };
            base.seal(1, change, &["petra", "walter"])
        })
        .find(|c| crate::chain::block_hash(&base.republic_id, c) < than)
        .expect("a lower contender")
}

/// **N3:** a restore of its own seat that the old device learns by
/// catch-up stops it: notice, status, no command that publishes, its
/// standing approval is not re-signed, and peers' signatures do not make
/// it seal.
#[test]
fn an_old_device_stops_on_its_own_restore_learned_by_catch_up() {
    let (_, restored, mut st, id) = old_device_with_open_card();
    assert!(!st.seat_restored_elsewhere());
    learn_restore(&mut st, &restored);
    assert!(st.seat_restored_elsewhere());
    assert_eq!(st.session.notice, "seat-restored-elsewhere");
    assert!(st.status().restored_elsewhere, "status names it");
    assert!(!st.status().evicted, "not the final eviction");
    assert!(!st.own_signature_stands(id), "the standing approval is not re-signed at 2");
    let mine_at_2 = st
        .chain
        .pending_sigs
        .get(&id)
        .is_some_and(|p| p.height == 2 && p.sigs.iter().any(|a| a.member == "dora"));
    assert!(!mine_at_2, "no signature of dora at 2");
    assert!(st.sign_blocker(id).is_some(), "the signing gate is closed");
    for cmd in [chat(), Command::Approve { proposal: ProposalId(id), note: None }, Command::ProposeCheckpoint] {
        let what = format!("{cmd:?}");
        assert!(matches!(st.handle(cmd), Err(MoltError::SeatEvicted)), "{what} refused");
    }
    // the peers' signatures at 2 complete the card: this device seals nothing
    let change = ChainChange::Applied { proposal_id: id, surface: Surface::Memory, payload: st.proposals[&id].payload.clone() };
    let bytes = st.signing_bytes_at(2, &change);
    // no seal pacing round in the way
    st.presence.clock_override = Some(10_000);
    st.chain.head_moved_at = 0;
    for m in ["petra", "walter"] {
        st.receive_approval(id, m, 2, &molt_storage::identity_sign(restored.key(m), &bytes));
    }
    assert_eq!(st.chain.head.as_ref().expect("head").height, 1, "no seal from a stopped device");
}

/// The restored device holds the working anchor: it does not stop.
#[test]
fn the_restored_device_does_not_stop() {
    let (_, restored, _, _) = old_device_with_open_card();
    let mut st = genesis_seat("dora", &restored, restored.blocks.clone());
    on_device(&mut st, new_device().0);
    assert!(!st.seat_restored_elsewhere());
    assert!(!st.seat_stopped());
    let id = propose(&mut st, Surface::Memory, json!({ "op": "add_note", "title": "two" }));
    assert!(st.own_signature_stands(id), "it signs at 2");
}

/// A restore displaced by a fork gives the old device its seat back: the
/// working anchor is its key again, the notice clears and the standing
/// approval signs at the new head.
#[test]
fn a_displaced_restore_lets_the_old_device_act_again() {
    let (base, restored, mut st, id) = old_device_with_open_card();
    learn_restore(&mut st, &restored);
    assert!(st.seat_stopped());
    let other = lower_contender(&base, &restored);
    wire(&mut st, "walter", 11, WorkspaceEvent::Committed(other.clone()));
    assert_eq!(st.chain.blocks[1].change, other.change, "the restore lost its height");
    assert!(!st.seat_restored_elsewhere());
    assert!(!st.seat_stopped());
    assert!(st.session.notice.is_empty(), "notice cleared: {:?}", st.session.notice);
    assert!(!st.status().restored_elsewhere);
    assert!(st.own_signature_stands(id), "the standing approval signs at 2");
    assert!(!matches!(st.handle(chat()), Err(MoltError::SeatEvicted)));
}

/// Nothing is latched: a restart derives the stop from the stored chain
/// and the device key, and says so again.
#[test]
fn a_restart_derives_the_stop_again() {
    let (_, restored, _, _) = old_device_with_open_card();
    let mut back = genesis_seat("dora", &restored, restored.blocks.clone());
    on_device(&mut back, old_device());
    back.note_seat_restored_at_open();
    assert!(back.seat_stopped());
    assert_eq!(back.session.notice, "seat-restored-elsewhere");
    assert!(matches!(back.handle(chat()), Err(MoltError::SeatEvicted)));
}

/// A seat without a Nostr transport has no device anchor: N3 does not
/// apply, only the MLS eviction stops it.
#[test]
fn a_seat_without_a_transport_key_never_stops_by_the_chain() {
    let (_, restored, _, _) = old_device_with_open_card();
    let mut st = genesis_seat("dora", &restored, restored.blocks.clone());
    st.note_seat_restored_at_open();
    assert!(!st.seat_restored_elsewhere());
    assert!(st.session.notice.is_empty());
}

/// A device whose MLS leaf was removed stays evicted when the restore is
/// displaced: that eviction is final.
#[test]
fn a_removed_leaf_stays_evicted_after_a_displacement() {
    let (base, restored, mut st, id) = old_device_with_open_card();
    learn_restore(&mut st, &restored);
    st.delivery.evicted = true;
    wire(&mut st, "walter", 11, WorkspaceEvent::Committed(lower_contender(&base, &restored)));
    assert!(!st.seat_restored_elsewhere(), "the chain anchors this device again");
    assert!(st.seat_stopped(), "the leaf is gone");
    assert!(st.sign_blocker(id).is_some());
    assert!(!st.own_signature_stands(id));
    assert!(matches!(st.handle(chat()), Err(MoltError::SeatEvicted)));
}
