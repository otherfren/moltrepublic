// SPDX-License-Identifier: GPL-3.0-or-later

//! A restored seat's inbound state: the re-key merge resets it, the block
//! resets nothing, an older build's window is left alone, the operator
//! resyncs one seat - and re-delivered history never acts
//! (`delivery_guarantee.md` §11). No decision here reads a clock.

use crate::chain::test_support::{chain_peer, wire, Builder};
use super::test_support::logged_during;
use molt_core::{AcceptedWindow, ChainBlock, MessageId, ProposalId, RestoreProof, WorkspaceEvent};

const SEATS: [&str; 3] = ["petra", "walter", "dora"];
const T: u64 = 1_751_000_000;
const DAY: u64 = 86_400;

fn anchor() -> String {
    "ab".repeat(32)
}

fn chat(id: u8, body: &str) -> WorkspaceEvent {
    WorkspaceEvent::Chat(molt_core::ChatMessage::text(MessageId([id; 16]), "dora", body, T))
}

fn small(seq: u64) -> u8 {
    u8::try_from(seq).expect("small")
}

fn dora_at(st: &mut crate::State, seq: u64, ts: u64, body: WorkspaceEvent) {
    let env = molt_core::EventEnvelope { prev_seq: 0, seq, ts, by: "dora".to_string(), body };
    st.cmd_net_delivered("dora".to_string(), env, None).expect("a wire delivery acks");
}

fn block_at(st: &mut crate::State, seq: u64, ts: u64, block: ChainBlock) {
    let env =
        molt_core::EventEnvelope { prev_seq: 0, seq, ts, by: "petra".to_string(), body: WorkspaceEvent::Committed(block) };
    st.cmd_net_delivered("petra".to_string(), env, None).expect("a wire delivery acks");
}

/// Walter holding dora's window over seqs 1..=40 (first contact in this
/// build), and dora's `Restored` block, not yet applied.
fn bystander() -> (crate::State, ChainBlock) {
    let mut b = Builder::new(&SEATS, 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    for seq in 1..=40u64 {
        wire(&mut walter, "dora", seq, chat(100 + small(seq), "old"));
    }
    b.commit_restored("dora", &anchor(), &["petra", "walter"]);
    let block = b.blocks.last().expect("the restore").clone();
    (walter, block)
}

/// [`bystander`] with dora's window as an older build wrote it.
fn legacy_bystander() -> (crate::State, ChainBlock) {
    let (mut walter, block) = bystander();
    let mut w = window(&walter);
    w.proof = RestoreProof::Unknown;
    walter.delivery.accepted.insert("dora".to_string(), w);
    walter.delivery.dups.clear();
    (walter, block)
}

fn bodies(st: &crate::State, body: &str) -> usize {
    st.chat.iter().filter(|m| m.body == body).count()
}

fn window(st: &crate::State) -> AcceptedWindow {
    st.delivery.accepted.get("dora").cloned().unwrap_or_default()
}

fn streak(st: &crate::State) -> u32 {
    st.seat_syncs(&std::collections::HashSet::new())
        .into_iter()
        .find(|s| s.member == "dora")
        .map_or(0, |s| s.dup_streak)
}

/// (1) A healthy window an older build wrote, met by a resend to the group
/// days later: never reset; the repeats only raise the hint.
#[test]
fn a_legacy_window_is_never_reset_by_repeats_however_late() {
    let (mut walter, block) = legacy_bystander();
    block_at(&mut walter, 1, T + 100, block);
    walter.presence.clock_override = Some(T + 30 * DAY);
    let logs = logged_during(|| {
        for seq in 1..=40u64 {
            dora_at(&mut walter, seq, T + 30 * DAY + seq, chat(100 + small(seq), "old"));
        }
    });
    let w = window(&walter);
    assert_eq!((w.proof, w.high), (RestoreProof::Unknown, 40), "a legacy window was reset");
    assert_eq!(bodies(&walter, "old"), 40, "nothing applied twice");
    assert_eq!(logs.matches("dup_streak").count(), 1, "one hint: {logs}");
    assert!(logs.contains("first_seq=1 last_seq=32 count=32"), "{logs}");
    assert_eq!(streak(&walter), 40);
}

/// The hint counts only a legacy window, and only while nothing of the seat
/// was accepted this session: a healthy legacy window whose seat speaks,
/// then re-offers a 40-frame tail, shows nothing; a fresh frame ends a
/// shown hint.
#[test]
fn the_repeat_hint_counts_only_a_legacy_window_nothing_was_accepted_into() {
    let (mut current, _) = bystander();
    for seq in 1..=40u64 {
        dora_at(&mut current, seq, T + seq, chat(100 + small(seq), "old"));
    }
    assert_eq!(streak(&current), 0, "a window of this build never counts");
    let (mut healthy, _) = legacy_bystander();
    dora_at(&mut healthy, 41, T + 41, chat(1, "fresh"));
    for seq in 1..=40u64 {
        dora_at(&mut healthy, seq, T + seq, chat(100 + small(seq), "old"));
    }
    assert_eq!(streak(&healthy), 0, "a resend round to a seat that speaks is no hint");
    assert_eq!(window(&healthy).proof, RestoreProof::Unknown, "accepting proves nothing about the restore");
    let (mut stale, _) = legacy_bystander();
    for seq in 1..=40u64 {
        dora_at(&mut stale, seq, T + seq, chat(100 + small(seq), "old"));
    }
    assert_eq!(streak(&stale), 40, "rising repeats with nothing accepted");
    dora_at(&mut stale, 41, T + 41, chat(1, "fresh"));
    assert_eq!(streak(&stale), 0, "a fresh frame ends the hint");
}

/// The merge is THE reset; the block - live, re-applied - resets nothing,
/// in either order.
#[test]
fn the_merge_resets_once_and_the_block_resets_nothing() {
    let (mut walter, block) = bystander();
    block_at(&mut walter, 1, T + 100, block.clone());
    assert!(window(&walter).is_accepted(40), "the block reset the window");
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    assert_eq!((window(&walter).proof, window(&walter).high), (RestoreProof::Merge, 0));
    for seq in 1..=3u64 {
        dora_at(&mut walter, seq, T + 200 + seq, chat(small(seq), "new"));
    }
    walter.adopt_chain(walter.chain.blocks.clone());
    assert!(window(&walter).is_accepted(3), "a re-applied chain reset the window");
    assert_eq!(bodies(&walter, "new"), 3);
}

/// A legacy window holding the old device, past the restore block: nothing
/// resets it (no clock decides), the hint shows, the operator heals it.
#[test]
fn a_stale_legacy_window_waits_for_the_operator() {
    let (mut walter, block) = legacy_bystander();
    block_at(&mut walter, 1, T + 100, block);
    for seq in 1..=40u64 {
        dora_at(&mut walter, seq, T + 300 + seq, chat(small(seq), "lost"));
    }
    assert_eq!(bodies(&walter, "lost"), 0, "dropped as already seen");
    assert_eq!(window(&walter).proof, RestoreProof::Unknown);
    assert!(streak(&walter) >= 32, "the hint shows");
    walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
    for seq in 1..=40u64 {
        dora_at(&mut walter, seq, T + 300 + seq, chat(small(seq), "lost"));
    }
    assert_eq!(bodies(&walter, "lost"), 40, "re-delivered once each");
    assert_eq!(streak(&walter), 0);
}

/// (5) A recovered device's first-contact window, twenty minutes later and
/// after its catch-up applied the older restore: nothing is reset.
#[test]
fn a_first_contact_window_is_trusted_at_any_time() {
    let mut b = Builder::new(&SEATS, 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    b.commit_restored("dora", &anchor(), &["petra", "walter"]);
    let block = b.blocks.last().expect("the restore").clone();
    for seq in 1..=3u64 {
        dora_at(&mut walter, seq, T + seq, chat(small(seq), "new"));
    }
    walter.presence.clock_override = Some(T + 20 * 60);
    block_at(&mut walter, 1, T + 20 * 60, block);
    walter.adopt_chain(walter.chain.blocks.clone());
    let w = window(&walter);
    assert_eq!((w.proof, w.high), (RestoreProof::Current, 3));
}

/// After a reset the new incarnation is owed from its first seq: a later
/// envelope waits behind its missing predecessors instead of becoming a
/// baseline the sheet would ack everything below.
#[test]
fn a_reset_window_orders_the_new_incarnation_from_its_start() {
    let (mut walter, _block) = bystander();
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    let env = |seq: u64, prev: u64, id: u8, body: &str| molt_core::EventEnvelope {
        prev_seq: prev,
        seq,
        ts: T + 100 + seq,
        by: "dora".to_string(),
        body: chat(id, body),
    };
    walter.cmd_net_delivered("dora".to_string(), env(50, 40, 2, "later"), None).expect("ack");
    assert_eq!(bodies(&walter, "later"), 1, "shown behind its predecessor");
    assert!(!window(&walter).is_accepted(50), "not acked before what it follows");
    walter.cmd_net_delivered("dora".to_string(), env(40, 0, 1, "first"), None).expect("ack");
    assert_eq!((bodies(&walter, "first"), bodies(&walter, "later")), (1, 1));
}

/// (6) A reset window whose sender is slow - behind a relay replay, or an
/// older build that answers nothing - keeps waiting, days if need be, says
/// so, and loses nothing; only the operator ends the wait.
#[test]
fn a_reset_window_waits_for_history_until_the_operator_gives_up() {
    let (mut walter, _block) = bystander();
    walter.presence.clock_override = Some(T);
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    let far =
        molt_core::EventEnvelope { prev_seq: 2_990, seq: 3_000, ts: T, by: "dora".to_string(), body: chat(1, "far") };
    walter.cmd_net_delivered("dora".to_string(), far, None).expect("ack");
    // a re-fetch that may still walk names no remedy
    walter.inbound_gap_tick(T);
    assert!(walter.inbound_held_view().iter().any(|r| r.member == "dora" && r.from_start && r.remedy.is_empty()));
    for day in 1..=2 {
        walter.presence.clock_override = Some(T + day * DAY);
        walter.inbound_gap_tick(T + day * DAY);
    }
    walter.presence.clock_override = Some(T + 3 * DAY);
    let stuck = logged_during(|| walter.inbound_gap_tick(T + 3 * DAY));
    assert!(stuck.contains("inbound_held_stuck") && stuck.contains("remedy=\"resync_seat\""), "{stuck}");
    assert_eq!(bodies(&walter, "far"), 1, "already shown");
    let row = walter.inbound_held_view().into_iter().find(|r| r.member == "dora").expect("a row");
    assert!(row.from_start, "the hold says it waits for the history");
    assert_eq!(row.remedy, "resync_seat", "the row names its way out");
    let again = walter.cmd_resync_seat("dora".to_string(), false).expect_err("running");
    assert!(again.to_string().contains("resync_seat ends the wait"), "{again}");
    let logs = logged_during(|| {
        walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    });
    assert_eq!(bodies(&walter, "far"), 1, "no repeat");
    assert!(logs.contains("inbound_gap_lost") && logs.contains("via=\"operator\""), "{logs}");
}

/// The operator resync: refused for the own seat and a non-seat, keeps the
/// request/claim gates (the same incarnation), and a second call while the
/// history is owed changes nothing.
#[test]
fn an_operator_resync_keeps_the_incarnation_gates() {
    let (mut walter, _) = bystander();
    walter.chain.request_seq.insert("dora".to_string(), 30);
    walter.chain.peer_claim_seq.insert("dora".to_string(), 30);
    assert!(walter.cmd_resync_seat("walter".to_string(), false).is_err(), "the own seat");
    assert!(walter.cmd_resync_seat("zoe".to_string(), false).is_err(), "a non-seat");
    walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
    assert_eq!((window(&walter).proof, window(&walter).high), (RestoreProof::Operator, 0));
    assert_eq!(walter.chain.request_seq.get("dora"), Some(&30), "the request gate survived");
    assert_eq!(walter.chain.peer_claim_seq.get("dora"), Some(&30), "the claim gate survived");
    assert!(walter.cmd_resync_seat("dora".to_string(), false).is_err(), "running");
}

fn request(height: u64) -> WorkspaceEvent {
    WorkspaceEvent::chain_request(height, Vec::new())
}

fn refusal(height: u64) -> WorkspaceEvent {
    WorkspaceEvent::VoteRefused { id: ProposalId(7), voter: "walter".to_string(), head: height, height, reason: String::new() }
}

/// (4) After a merge reset and after an operator resync, history delivered
/// again - an old `ChainRequest`, an old `VoteRefused` - takes no live
/// effect, while the newest frame still does.
#[test]
fn re_delivered_history_never_acts_after_a_reset() {
    for operator in [false, true] {
        let (mut walter, _) = bystander();
        if operator {
            walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
        } else {
            walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
        }
        walter.chain.request_seq.remove("dora");
        walter.chain.peer_claim_seq.remove("dora");
        // the newest frame first (a newest-first replay), history after it
        dora_at(&mut walter, 60, T + 60, request(1));
        assert_eq!(walter.chain.request_seq.get("dora"), Some(&60), "the newest request acts");
        dora_at(&mut walter, 50, T + 50, request(1));
        assert_eq!(walter.chain.request_seq.get("dora"), Some(&60), "an old request acted");
        walter.session.notice.clear();
        dora_at(&mut walter, 55, T + 55, refusal(9));
        assert!(!walter.session.notice.starts_with("vote-refused"), "an old refusal raised a notice");
        dora_at(&mut walter, 61, T + 61, refusal(9));
        assert!(walter.session.notice.starts_with("vote-refused"), "the newest refusal still does");
    }
}

/// (M1, the field shape) A legacy window with an old high of 5000; the new
/// device speaks below it and is dropped; the operator resyncs. The seat's
/// `ChainRequest` then takes its live effects - served, its divergence mark
/// cleared, its head recorded - although its seq is far below the old high
/// and the test leaves every gate alone.
#[test]
fn after_a_resync_of_a_legacy_window_the_seats_requests_act() {
    let (mut walter, block) = bystander();
    let genesis = walter.chain.head.clone().expect("the genesis");
    block_at(&mut walter, 1, T + 100, block);
    let mut stale = AcceptedWindow::default();
    for seq in 4_990..=5_000u64 {
        assert!(stale.accept(seq));
    }
    walter.delivery.accepted.insert("dora".to_string(), stale);
    walter.delivery.inbound.clear();
    walter.delivery.dups.clear();
    walter.delivery.seen_high.clear();
    walter.delivery.chain_high.clear();
    walter.chain.request_seq.insert("dora".to_string(), 5_000);
    walter.chain.peer_claim_seq.insert("dora".to_string(), 5_000);
    // the new device holds the genesis and asks for what follows
    let known = vec![molt_core::HeightHash { height: genesis.height, hash: genesis.hash.clone() }];
    let req = |known: Vec<molt_core::HeightHash>| WorkspaceEvent::chain_request(genesis.height + 1, known);
    for seq in 1..=10u64 {
        dora_at(&mut walter, seq, T + seq, chat(small(seq), "lost"));
    }
    dora_at(&mut walter, 11, T + 11, req(known.clone()));
    assert!(!walter.chain.served_at.contains_key("dora"), "dropped as already seen");
    walter.chain.diverged.insert(
        "dora".to_string(),
        molt_core::ChainDivergence { peer: "dora".to_string(), since_height: 0, seen_ts: T },
    );
    walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
    for seq in 1..=10u64 {
        dora_at(&mut walter, seq, T + seq, chat(small(seq), "lost"));
    }
    dora_at(&mut walter, 11, T + 11, req(known));
    assert_eq!(bodies(&walter, "lost"), 10);
    assert!(walter.chain.served_at.contains_key("dora"), "the catch-up was served");
    assert!(!walter.chain.diverged.contains_key("dora"), "the mark was cleared");
    let mut seats = walter.seat_syncs(&std::collections::HashSet::new());
    walter.fill_seat_reports(&mut seats);
    let dora = seats.iter().find(|s| s.member == "dora").expect("dora's row");
    assert_eq!(dora.head_height, Some(genesis.height), "the seat head was recorded");
}

/// (M6) `give_up` ends the wait in every state it is accepted in - here with
/// nothing held at all: the row goes, the next frame is the baseline.
#[test]
fn give_up_with_nothing_held_ends_the_wait() {
    let (mut walter, _) = bystander();
    walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
    assert!(walter.inbound_held_view().iter().any(|r| r.member == "dora" && r.from_start));
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    assert!(walter.inbound_held_view().iter().all(|r| r.member != "dora"), "the waiting row stays");
    let far =
        molt_core::EventEnvelope { prev_seq: 2_990, seq: 3_000, ts: T, by: "dora".to_string(), body: chat(1, "far") };
    walter.cmd_net_delivered("dora".to_string(), far, None).expect("ack");
    assert_eq!(bodies(&walter, "far"), 1, "the next frame is the baseline");
}

/// The default call on a seat with no re-fetch running skips: what is held
/// applies, nothing stays held, the window starts over and the next frame
/// is the baseline; the loss is logged.
#[test]
fn a_skip_applies_what_is_held_and_takes_the_next_frame_as_the_baseline() {
    let (mut walter, _) = bystander();
    walter.presence.clock_override = Some(T);
    let held = molt_core::EventEnvelope { prev_seq: 0, seq: 2045, ts: T, by: "dora".to_string(), body: chat(1, "held") };
    walter.cmd_net_delivered("dora".to_string(), held, None).expect("ack");
    assert_eq!(bodies(&walter, "held"), 0, "held above the cap");
    assert!(walter.inbound_held_view().iter().any(|r| r.member == "dora" && r.held == 1 && r.remedy.is_empty()));
    let logs = logged_during(|| {
        walter.cmd_resync_seat("dora".to_string(), true).expect("skip");
    });
    assert!(logs.contains("inbound_gap_lost") && logs.contains("via=\"operator\""), "{logs}");
    assert_eq!(bodies(&walter, "held"), 1, "what was held applied");
    assert!(walter.inbound_held_view().iter().all(|r| r.member != "dora"), "nothing held");
    assert_eq!((window(&walter).proof, window(&walter).high), (RestoreProof::Current, 0));
    let far = molt_core::EventEnvelope { prev_seq: 2_990, seq: 3_000, ts: T, by: "dora".to_string(), body: chat(2, "far") };
    walter.cmd_net_delivered("dora".to_string(), far, None).expect("ack");
    assert_eq!(bodies(&walter, "far"), 1, "the next frame is the baseline");
    walter.cmd_resync_seat("dora".to_string(), true).expect("a second skip is no error");
}

fn mls_key(seed: u8) -> molt_storage::SigningKey {
    molt_storage::SigningKey::from_bytes(&[seed; 32])
}

/// walter's and petra's group states with dora in it, and dora's new
/// device's KeyPackage.
fn mls_group() -> (molt_net::MlsMember, molt_net::MlsMember, Vec<u8>) {
    let mut walter = molt_net::MlsMember::new(&mls_key(1), "walter").expect("walter");
    let mut petra = molt_net::MlsMember::new(&mls_key(2), "petra").expect("petra");
    let mut dora = molt_net::MlsMember::new(&mls_key(3), "dora").expect("dora");
    walter.create_group().expect("group");
    let welcome = walter
        .add_members(&[petra.key_package().expect("kp"), dora.key_package().expect("kp")])
        .expect("add")
        .expect("welcome");
    petra.join_from_welcome(&welcome).expect("petra joins");
    dora.join_from_welcome(&welcome).expect("dora joins");
    let dora2 = molt_net::MlsMember::new(&mls_key(4), "dora").expect("dora's new device");
    (walter, petra, dora2.key_package().expect("kp"))
}

/// The on-disk pair (dora's window, the ratchet) after `persist` ran with
/// window saves refused, then allowed: both old, then both new.
fn assert_disk_pair_moves_together(
    st: &mut crate::State,
    dir: &std::path::Path,
    mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
) {
    let disk = |st: &crate::State, dir: &std::path::Path| {
        assert!(st.active.as_ref().expect("stored").handle.flush_blocking(), "the writer drained");
        molt_storage::peek_transport_state(dir).unwrap_or_default()
    };
    let persist = |st: &mut crate::State| {
        if let Some(snap) = st.ratchet_snapshot(mls) {
            if let Some(active) = st.active.as_ref() {
                assert!(active.handle.merge_mls_async(snap, st.windows_with_ratchet()));
            }
        }
    };
    st.drop_seam.refuse_saves.store(true, std::sync::atomic::Ordering::SeqCst);
    persist(st);
    let ts = disk(st, dir);
    assert!(ts.mls.is_none(), "the merged ratchet reached the disk before the reset");
    assert_eq!(ts.accepted.get("dora").map(|w| w.high), Some(40), "both old");
    st.drop_seam.refuse_saves.store(false, std::sync::atomic::Ordering::SeqCst);
    st.save_accepted_if_due(st.presence_now());
    persist(st);
    let ts = disk(st, dir);
    assert!(ts.mls.is_some(), "the ratchet persists once the reset is queued");
    let w = ts.accepted.get("dora").cloned().unwrap_or_default();
    assert_eq!((w.proof, w.high), (RestoreProof::Merge, 0), "both new");
}

/// A stored seat holding dora's window over 1..=40, saved.
fn stored_bystander(member: &str) -> (crate::State, tempfile::TempDir, std::path::PathBuf) {
    let b = Builder::new(&SEATS, 2);
    let (mut st, tmp, dir) = crate::tests::support::stored_chain_signer(&b, member, &SEATS);
    for seq in 1..=40u64 {
        wire(&mut st, "dora", seq, chat(100 + small(seq), "old"));
    }
    st.save_accepted_now();
    assert!(st.active.as_ref().expect("stored").handle.flush_blocking(), "the old window is on disk");
    (st, tmp, dir)
}

/// (M2) THE COMMITTER: its own re-key merges inside its group state; the
/// earliest ratchet persist after it finds the re-key listed, resets the
/// window first and holds the ratchet until that reset is queued - the
/// disk pair is both-old or both-new.
#[test]
fn the_committers_ratchet_never_reaches_the_disk_before_its_reset() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, dir) = stored_bystander("walter");
    let (mut walter_mls, _petra_mls, dora2) = mls_group();
    walter_mls.restore_member("dora", &dora2).expect("the re-key");
    let mls = std::sync::Arc::new(std::sync::Mutex::new(walter_mls));
    assert_disk_pair_moves_together(&mut walter, &dir, &mls);
}

/// (M3) A BYSTANDER whose `NetPeerRekeyed` was lost (its inbox aborted
/// between the merge and the send): the group's own list still names the
/// seat; the next beat resets it and the ratchet persists again.
#[test]
fn a_lost_rekey_report_is_drained_and_the_ratchet_persists_again() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut petra, _tmp, dir) = stored_bystander("petra");
    let (mut walter_mls, mut petra_mls, dora2) = mls_group();
    let (commit, _w) = walter_mls.restore_member("dora", &dora2).expect("the re-key");
    petra_mls.decrypt(&commit).expect("petra merges");
    let mls = std::sync::Arc::new(std::sync::Mutex::new(petra_mls));
    petra.group_mls_parked = Some(mls.clone());
    assert_disk_pair_moves_together(&mut petra, &dir, &mls);
    assert!(!mls.lock().expect("mls").rekeys_pending(), "drained");
}

/// The list is drained without any report at all: by the delivery beat,
/// and by a runtime rebuild (a relay-pool change aborting the inbox).
#[test]
fn the_beat_and_a_rebuild_drain_a_listed_rekey() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    for via_rebuild in [false, true] {
        let (mut petra, _tmp, _dir) = stored_bystander("petra");
        let (mut walter_mls, mut petra_mls, dora2) = mls_group();
        let (commit, _w) = walter_mls.restore_member("dora", &dora2).expect("the re-key");
        petra_mls.decrypt(&commit).expect("petra merges");
        let mls = std::sync::Arc::new(std::sync::Mutex::new(petra_mls));
        petra.group_mls_parked = Some(mls.clone());
        if via_rebuild {
            petra.rebuild_group_net(false);
        } else {
            petra.cmd_net_delivery_tick().expect("beat");
        }
        let w = window(&petra);
        assert_eq!((w.proof, w.high), (RestoreProof::Merge, 0), "rebuild={via_rebuild}");
        assert!(!mls.lock().expect("mls").rekeys_pending());
    }
}

/// A later chain frame must still suppress the old request after restart.
#[test]
fn after_a_restart_a_gap_filler_below_the_chain_high_is_history() {
    let mut b = Builder::new(&SEATS, 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let genesis = walter.chain.head.clone().expect("the genesis");
    b.commit_restored("dora", &anchor(), &["petra", "walter"]);
    block_at(&mut walter, 1, T + 100, b.blocks.last().expect("a block").clone());
    for seq in (1..=40u64).filter(|s| *s != 25) {
        dora_at(&mut walter, seq, T + seq, chat(small(seq), "x"));
    }
    dora_at(&mut walter, 41, T + 41, refusal(1));
    assert_eq!(window(&walter).chain_high, Some(41));
    // the restart: everything runtime-only is gone
    walter.delivery.seen_high.clear();
    walter.delivery.chain_high.clear();
    walter.chain.request_seq.clear();
    walter.chain.peer_claim_seq.clear();
    walter.chain.served_at.clear();
    walter.chain.diverged.insert(
        "dora".to_string(),
        molt_core::ChainDivergence { peer: "dora".to_string(), since_height: 0, seen_ts: T },
    );
    let known = vec![molt_core::HeightHash { height: genesis.height, hash: genesis.hash.clone() }];
    dora_at(&mut walter, 25, T + 25, WorkspaceEvent::chain_request(genesis.height + 1, known));
    assert!(window(&walter).is_accepted(25), "the gap filled");
    assert!(!walter.chain.served_at.contains_key("dora"), "an old request served");
    assert!(walter.chain.diverged.contains_key("dora"), "an old request cleared the mark");
    let mut seats = walter.seat_syncs(&std::collections::HashSet::new());
    walter.fill_seat_reports(&mut seats);
    assert_eq!(seats.iter().find(|s| s.member == "dora").and_then(|s| s.head_height), None, "an old head");
}

/// (follow-up 1) A legacy window: a dropped duplicate never counts as seen -
/// its old high would make a fresh request of the new device history.
#[test]
fn a_dropped_duplicate_never_counts_as_seen() {
    let (mut walter, block) = bystander();
    let genesis = walter.chain.head.clone().expect("the genesis");
    block_at(&mut walter, 1, T + 100, block);
    let mut stale = AcceptedWindow::default();
    assert!(stale.accept(5_000));
    walter.delivery.accepted.insert("dora".to_string(), stale);
    walter.delivery.inbound.clear();
    walter.delivery.seen_high.clear();
    walter.delivery.chain_high.clear();
    walter.chain.request_seq.clear();
    dora_at(&mut walter, 5_000, T + 300, chat(1, "dup"));
    assert_eq!(bodies(&walter, "dup"), 0, "dropped");
    let known = vec![molt_core::HeightHash { height: genesis.height, hash: genesis.hash.clone() }];
    dora_at(&mut walter, 4_500, T + 301, WorkspaceEvent::chain_request(genesis.height + 1, known));
    assert!(walter.chain.served_at.contains_key("dora"), "the fresh request was taken for history");
}

/// (follow-up 2) `give_up` ends a wait held only by a missing seq - no frame
/// held, nothing accepted yet.
#[test]
fn give_up_ends_a_wait_held_only_by_a_missing_seq() {
    let (mut walter, _) = bystander();
    walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
    walter.note_missing_for_test("dora", 7);
    assert!(walter.cmd_resync_seat("dora".to_string(), false).is_err(), "running");
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    assert!(walter.inbound_held_view().iter().all(|r| r.member != "dora"), "the wait ended");
    assert!(walter.inbound_held_view().iter().all(|r| r.member != "dora"));
}

/// An unchanged sheet is not republished although its stamp moved.
#[test]
fn an_unchanged_sheet_is_the_same_sheet() {
    let mut w = AcceptedWindow::default();
    assert!(w.accept(3));
    let claims = std::collections::BTreeMap::from([("dora".to_string(), w)]);
    let mut last = molt_net::group_ack::GroupAck::new("walter".to_string(), claims.clone());
    last.at = 1;
    let mut next = molt_net::group_ack::GroupAck::new("walter".to_string(), claims);
    next.at = 2;
    assert!(crate::net::delivery::same_sheet(Some(&last), &next));
    let mut moved = next.clone();
    if let Some(w) = moved.claims.get_mut("dora") {
        assert!(w.accept(4));
    }
    assert!(!crate::net::delivery::same_sheet(Some(&last), &moved));
}


fn own_commit(st: &mut crate::State) -> molt_core::EventEnvelope {
    let me = st.member();
    st.make_env(me, WorkspaceEvent::MlsCommit { commit: "00".to_string(), stamp: 0 })
}

/// (B2) The coordinator's own re-key commit and the ratchet that merged it
/// reach the log in one writer step: the outbox's log read that returns the
/// commit finds the new epoch on disk.
#[test]
fn an_own_commit_is_logged_with_its_ratchet_in_one_write() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, dir) = stored_bystander("walter");
    let (mut walter_mls, _petra_mls, dora2) = mls_group();
    walter_mls.restore_member("dora", &dora2).expect("the re-key");
    let epoch = walter_mls.epoch();
    let mls = std::sync::Arc::new(std::sync::Mutex::new(walter_mls));
    walter.drain_rekeys(&mls);
    let env = own_commit(&mut walter);
    let seq = env.seq;
    assert!(walter.record_own_commit(env, &mls), "durable");
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    let read = rt.block_on(handle.read_log_from(seq)).expect("read");
    assert!(read.iter().any(|e| matches!(e.body, WorkspaceEvent::MlsCommit { .. })), "the commit is logged");
    let ts = molt_storage::peek_transport_state(&dir).unwrap_or_default();
    let disk = molt_net::MlsMember::restore(&ts.mls.expect("the ratchet is on disk")).expect("restores");
    assert_eq!(disk.epoch(), epoch, "at the commit's epoch");
}

/// (B3) A pair that is not durable says so: the reset not queued (saves
/// refused) holds the ratchet back, and the commit is logged without it.
#[test]
fn an_own_commit_without_its_ratchet_is_not_called_durable() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, dir) = stored_bystander("walter");
    let (mut walter_mls, _petra_mls, dora2) = mls_group();
    walter_mls.restore_member("dora", &dora2).expect("the re-key");
    let mls = std::sync::Arc::new(std::sync::Mutex::new(walter_mls));
    walter.drop_seam.refuse_saves.store(true, std::sync::atomic::Ordering::SeqCst);
    walter.drain_rekeys(&mls);
    let env = own_commit(&mut walter);
    assert!(!walter.record_own_commit(env, &mls), "a held ratchet is not durable");
    assert!(walter.active.as_ref().expect("stored").handle.flush_blocking(), "drained");
    assert!(molt_storage::peek_transport_state(&dir).unwrap_or_default().mls.is_none(), "nothing claimed");
}

/// D2 Q1-B: an own chain frame moves the sheet's `chain_seq`, and a moved
/// value is a new sheet although no claim moved; a keepalive or a foreign
/// frame in the own log does not move it.
#[test]
fn a_moved_chain_seq_sends_a_sheet() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _) = bystander();
    let me = walter.member();
    let first = walter.next_group_ack(&["dora".to_string()]).expect("a first sheet");
    assert_eq!(first.chain_seq, 0);
    walter.delivery.last_group_ack = Some(first.clone());
    assert!(walter.next_group_ack(&[]).is_none(), "nothing moved");
    let request = walter.make_env(me.clone(), WorkspaceEvent::chain_request(1, Vec::new()));
    let seq = request.seq;
    walter.record(request);
    let keepalive = walter.make_env(me, WorkspaceEvent::chain_request(u64::MAX, Vec::new()));
    walter.record(keepalive);
    let foreign = walter.make_env("dora".to_string(), WorkspaceEvent::chain_request(1, Vec::new()));
    walter.record(foreign);
    let moved = walter.next_group_ack(&[]).expect("a moved chain seq is a new sheet");
    assert_eq!(moved.chain_seq, seq);
    assert_eq!(moved.claims, first.claims);
}

fn dora_after(st: &mut crate::State, prev_seq: u64, seq: u64, body: WorkspaceEvent) {
    let env = molt_core::EventEnvelope { prev_seq, seq, ts: T, by: "dora".to_string(), body };
    st.cmd_net_delivered("dora".to_string(), env, None).expect("a wire delivery acks");
}

fn line(seq: u64) -> WorkspaceEvent {
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&seq.to_le_bytes());
    WorkspaceEvent::Chat(molt_core::ChatMessage::text(MessageId(id), "dora", format!("line {seq}"), T))
}

/// A restart: the window as its stored bytes give it back, nothing held.
fn restarted(st: &mut crate::State, proof: RestoreProof) {
    let mut w: AcceptedWindow =
        serde_json::from_slice(&serde_json::to_vec(&window(st)).expect("json")).expect("a stored window");
    w.proof = proof;
    let mut windows = st.delivery.accepted.clone();
    windows.insert("dora".to_string(), w);
    st.delivery.inbound.clear();
    st.delivery.seen_high.clear();
    st.delivery.chain_high.clear();
    st.delivery.probed.clear();
    st.resume_windows(windows);
}

fn restart(st: &mut crate::State) {
    let proof = window(st).proof;
    restarted(st, proof);
}

/// The lines in the order they were applied.
fn lines(st: &crate::State) -> Vec<u64> {
    st.chat.iter().filter_map(|m| m.body.strip_prefix("line ")?.parse().ok()).collect()
}

/// A stream owed from its start whose first frames are missing over a
/// restart still owes them: not one is claimed, all of them land.
fn the_start_stays_owed_over_a_restart(proof: RestoreProof, first: WorkspaceEvent, probe: bool) {
    const AT: u64 = 21;
    const TOP: u64 = 1_500;
    let (mut walter, _block) = bystander();
    walter.presence.clock_override = Some(T);
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    // the next owed frame shares an unowed one's predecessor
    let prev = |seq: u64, unowed: bool| if unowed && seq == AT + 1 { AT - 1 } else { seq - 1 };
    let unowed = molt_core::unowed_on_the_wire(&first);
    dora_after(&mut walter, AT - 1, AT, first);
    assert!(window(&walter).is_accepted(AT), "taken at once, it waits for nothing");
    assert_eq!(window(&walter).frontier, 0);
    restarted(&mut walter, proof);
    if probe {
        let me = walter.member();
        walter.open_probes(&me);
    }
    for seq in AT + 1..=TOP {
        dora_after(&mut walter, prev(seq, unowed), seq, line(seq));
    }
    let claimed: Vec<u64> = (1..AT).filter(|s| window(&walter).for_sheet().is_accepted(*s)).collect();
    assert_eq!(claimed, Vec::<u64>::new(), "claimed and never here ({proof:?})");
    // the sender's resend, bottom up
    for seq in (1..=TOP).filter(|s| *s != AT) {
        dora_after(&mut walter, prev(seq, unowed), seq, line(seq));
    }
    assert_eq!(lines(&walter), (AT + 1..=TOP).chain(1..AT).collect::<Vec<u64>>(), "every line once, in arrival order ({proof:?})");
}

#[test]
fn a_reset_window_still_owes_its_start_after_a_restart() {
    for proof in [RestoreProof::Merge, RestoreProof::Operator] {
        for probe in [false, true] {
            let withdrawn = WorkspaceEvent::Withdrawn { id: ProposalId(7), by: "dora".to_string() };
            the_start_stays_owed_over_a_restart(proof, withdrawn, probe);
        }
    }
}

/// The links alone say it, whatever the window's proof.
#[test]
fn a_window_with_links_and_no_frontier_owes_its_start() {
    let withdrawn = WorkspaceEvent::Withdrawn { id: ProposalId(7), by: "dora".to_string() };
    the_start_stays_owed_over_a_restart(RestoreProof::Current, withdrawn, false);
}

/// An unowed frame leaves no link; the reset window still knows.
#[test]
fn a_reset_window_whose_first_frame_was_unowed_owes_its_start() {
    let unowed = WorkspaceEvent::MlsCommit { commit: String::new(), stamp: 0 };
    assert!(molt_core::unowed_on_the_wire(&unowed));
    the_start_stays_owed_over_a_restart(RestoreProof::Merge, unowed, false);
}

/// Dora restored: 21 taken, 1..=20 missing, then a restart.
fn owing_after_a_restart() -> crate::State {
    let (mut walter, _block) = bystander();
    at(&mut walter, 0);
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    dora_after(&mut walter, 20, 21, WorkspaceEvent::Withdrawn { id: ProposalId(7), by: "dora".to_string() });
    restart(&mut walter);
    walter
}

fn at(st: &mut crate::State, secs: u64) {
    st.presence.clock_override = Some(T + secs);
}

fn tick(st: &mut crate::State, secs: u64) {
    at(st, secs);
    st.inbound_gap_tick(T + secs);
}

fn row(st: &crate::State) -> Option<molt_core::InboundHeld> {
    st.inbound_held_view().into_iter().find(|r| r.member == "dora")
}

/// Finding 1: the re-fetch stays one over a second restart, and it ends.
#[test]
fn a_refetch_survives_two_restarts_and_ends() {
    let mut walter = owing_after_a_restart();
    for seq in 1..=5 {
        dora_after(&mut walter, seq - 1, seq, line(seq));
    }
    assert_eq!((window(&walter).frontier, window(&walter).high), (5, 21));
    restart(&mut walter);
    let r = row(&walter).expect("the debt shows");
    assert!(r.from_start && r.missing_seq == 20 && r.frontier == 5, "{r:?}");
    assert!(walter.resync_running("dora"));
    dora_after(&mut walter, 21, 22, line(22));
    tick(&mut walter, 1);
    tick(&mut walter, 1 + super::delivery::REMEDY_AFTER_SECS);
    assert!(walter.cmd_resync_seat("dora".to_string(), false).is_err(), "still running");
    for seq in 6..=20 {
        dora_after(&mut walter, seq - 1, seq, line(seq));
    }
    tick(&mut walter, 3_000);
    assert_eq!((window(&walter).frontier, window(&walter).proof), (22, RestoreProof::Current), "over");
    assert!(row(&walter).is_none() && !walter.resync_running("dora"));
}

/// Finding 2: a debt the window names is asked for although the sender
/// stays quiet; it shows, and it holds a restore back.
#[test]
fn a_known_debt_is_asked_for_after_a_restart() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut walter = owing_after_a_restart();
    super::delivery_tests::attach_dead_group(&mut walter, false);
    assert!(walter.inbound_held_from("dora"), "a restore settles behind the gap");
    for s in [0, 3, 6, 9, 12] {
        tick(&mut walter, s);
    }
    assert!(walter.listing_asked_for_test("dora").is_some(), "nobody asks");
    assert!(walter.behind_peers().contains(&"dora".to_string()));
}

/// Nothing known to be missing, nothing asked: the open probe stays off.
#[test]
fn a_healthy_window_asks_for_nothing_at_open() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    for proof in [RestoreProof::Unknown, RestoreProof::Current, RestoreProof::Merge] {
        let (mut walter, _block) = bystander();
        walter.save_accepted_now();
        restarted(&mut walter, proof);
        super::delivery_tests::attach_dead_group(&mut walter, false);
        for s in 0..90 {
            tick(&mut walter, s);
        }
        assert!(walter.listing_asked_for_test("dora").is_none(), "{proof:?}");
        assert!(row(&walter).is_none() && walter.behind_peers().is_empty(), "{proof:?}");
        dora_after(&mut walter, 40, 41, line(41));
        assert_eq!(lines(&walter), [41], "{proof:?}");
    }
}

/// A restart keeps the gap open and the next line visible.
#[test]
fn a_known_gap_survives_a_restart() {
    let mut walter = owing_after_a_restart();
    dora_after(&mut walter, 21, 22, line(22));
    assert_eq!(lines(&walter), [22], "shown while still owed");
    for seq in 1..=20 {
        dora_after(&mut walter, seq - 1, seq, line(seq));
    }
    assert_eq!(lines(&walter), [22].into_iter().chain(1..=20).collect::<Vec<u64>>());
}

/// Finding 4: right after a restart the operator meets the running
/// re-fetch: no second one, and giving up ends it where it stands.
#[test]
fn resync_right_after_a_restart_meets_the_running_refetch() {
    let mut walter = owing_after_a_restart();
    let again = walter.cmd_resync_seat("dora".to_string(), false).expect_err("running");
    assert!(again.to_string().contains("resync_seat ends the wait"), "{again}");
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    let w = window(&walter);
    assert_eq!((w.high, w.frontier, w.proof), (21, 21, RestoreProof::Current), "what was accepted stays");
    restart(&mut walter);
    assert!(row(&walter).is_none() && !walter.resync_running("dora"), "given up for good");
    dora_after(&mut walter, 21, 22, line(22));
    assert_eq!(lines(&walter), [22]);
}

/// Finding 5: an older sender whose start is gone re-offers what it still
/// has; once it left the asks unanswered, a repeat proves its round.
#[test]
fn a_start_an_older_sender_lost_ends_after_a_restart() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut walter = owing_after_a_restart();
    super::delivery_tests::attach_dead_group(&mut walter, false);
    dora_after(&mut walter, 21, 22, line(22));
    dora_after(&mut walter, 20, 21, withdrawn());
    dora_after(&mut walter, 20, 21, withdrawn());
    for s in 0..70 {
        tick(&mut walter, s);
    }
    assert_eq!(window(&walter).frontier, 0, "repeats before the asks went unanswered prove nothing, then or later");
    dora_after(&mut walter, 20, 21, withdrawn());
    tick(&mut walter, 70);
    tick(&mut walter, 71 + crate::net::GAP_PASS_GRACE_SECS);
    assert_eq!(window(&walter).frontier, 22, "the round passed below 21");
    assert_eq!(lines(&walter), [22]);
}

/// The same with a sender that says nothing at all: what is held names the
/// operator's way out.
#[test]
fn a_silent_senders_lost_start_names_the_remedy_after_a_restart() {
    let mut walter = owing_after_a_restart();
    dora_after(&mut walter, 1_499, 1_500, line(1_500));
    tick(&mut walter, 1);
    tick(&mut walter, 2 + super::delivery::REMEDY_AFTER_SECS);
    assert_eq!(row(&walter).expect("a row").remedy, "resync_seat");
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    assert_eq!(lines(&walter), [1_500]);
}

/// Finding 7: given up with nothing accepted, the next frame is the
/// baseline, and no restart turns what lies below into a debt again.
#[test]
fn a_baseline_after_giving_up_owes_nothing_below_it() {
    let (mut walter, _block) = bystander();
    at(&mut walter, 0);
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    walter.note_missing_for_test("dora", 3);
    tick(&mut walter, 1);
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    dora_after(&mut walter, 20, 21, line(21));
    dora_after(&mut walter, 21, 22, line(22));
    for again in [false, true] {
        if again {
            restart(&mut walter);
        }
        assert!(row(&walter).is_none(), "restarted={again}: {:?}", row(&walter));
        assert_eq!((window(&walter).frontier, window(&walter).links.len()), (22, 0), "restarted={again}");
    }
}

fn withdrawn() -> WorkspaceEvent {
    WorkspaceEvent::Withdrawn { id: ProposalId(7), by: "dora".to_string() }
}

/// Repeats dora sent for other seats' asks prove no resend round: the
/// frontier stays below what she never offered, and it still lands.
#[test]
fn repeats_for_other_seats_skip_nothing_after_a_restart() {
    let mut walter = owing_after_a_restart();
    for _ in 0..2 {
        dora_after(&mut walter, 20, 21, withdrawn());
    }
    tick(&mut walter, 1);
    tick(&mut walter, 2 + crate::net::GAP_PASS_GRACE_SECS);
    assert_eq!(window(&walter).frontier, 0, "skipped what was never offered");
    walter.cmd_net_gap_listed(&"dora".to_string(), &"walter".to_string(), 0, 21, (1..=21).collect());
    tick(&mut walter, 20);
    for seq in 1..=20 {
        dora_after(&mut walter, seq - 1, seq, line(seq));
    }
    assert_eq!(lines(&walter), (1..=20).collect::<Vec<u64>>());
    assert_eq!(window(&walter).frontier, 21);
}

/// Giving up with nothing accepted keeps what still waits: here a line
/// behind a decline the full park refuses.
#[test]
fn giving_up_keeps_what_is_still_held() {
    let (mut walter, _block) = bystander();
    at(&mut walter, 0);
    let decline = |id: u64| WorkspaceEvent::Declined { id: ProposalId(id), by: "dora".to_string(), hash: String::new() };
    for (id, _) in (500..).zip(0..crate::proposals::PARKED_DECLINES_PER_MEMBER_MAX) {
        let _ = walter.register_decline(id, "dora", T, 0, "");
    }
    assert!(walter.decline_would_shed(900, "dora"), "the park is full");
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    dora_after(&mut walter, 1_999, 2_000, decline(900));
    dora_after(&mut walter, 2_000, 2_001, line(2_001));
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    assert_eq!(lines(&walter), [2_001], "visible behind the refused decline");
    assert_eq!(row(&walter).map(|r| (r.held, r.from_start)), Some((0, false)), "still owed, and shown");
    dora_after(&mut walter, 2_001, 2_002, line(2_002));
    assert_eq!(lines(&walter), [2_001, 2_002]);
    assert!(!window(&walter).is_accepted(2_001), "no baseline over what waits");
    tick(&mut walter, 1);
    tick(&mut walter, 2 + super::delivery::GAP_FALLBACK_SECS);
    assert_eq!(lines(&walter), [2_001, 2_002]);
}

/// A reset window that took only an unowed frame names no predecessor; it
/// asks for the listing all the same.
#[test]
fn a_start_behind_an_unowed_frame_is_asked_for() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _block) = bystander();
    at(&mut walter, 0);
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    dora_after(&mut walter, 20, 21, WorkspaceEvent::MlsCommit { commit: String::new(), stamp: 0 });
    restart(&mut walter);
    super::delivery_tests::attach_dead_group(&mut walter, false);
    for s in 0..12 {
        tick(&mut walter, s);
    }
    assert!(walter.listing_asked_for_test("dora").is_some(), "nobody asks");
}

/// A stored window of somebody who is no seat (any more) starts nothing.
#[test]
fn a_window_of_no_seat_gets_no_hold_at_open() {
    let mut walter = owing_after_a_restart();
    let stored = window(&walter);
    walter.resume_windows([("erika".to_string(), stored.clone()), ("dora".to_string(), stored)].into());
    assert!(walter.inbound_held_from("dora"));
    assert!(!walter.inbound_held_from("erika"), "asked for without end");
    assert!(walter.delivery.accepted.contains_key("erika"), "the window itself stays");
}

/// petra's frames as she seals them: `seq` and the ciphertext.
fn sealed(petra: &mut molt_net::MlsMember, seqs: std::ops::RangeInclusive<u64>) -> Vec<(u64, Vec<u8>)> {
    seqs.map(|s| (s, petra.encrypt(format!("line {s}").as_bytes()).expect("seals"))).collect()
}

/// What the runtime does with a frame: open it, hand it to the engine.
fn arrives(st: &mut crate::State, mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>, frame: &(u64, Vec<u8>)) {
    mls.lock().expect("mls").decrypt(&frame.1).expect("opens");
    let mut body = line(frame.0);
    if let WorkspaceEvent::Chat(m) = &mut body {
        m.from = "petra".to_string();
    }
    let env = molt_core::EventEnvelope { prev_seq: frame.0 - 1, seq: frame.0, ts: T, by: "petra".to_string(), body };
    st.cmd_net_delivered("petra".to_string(), env, None).expect("a wire delivery acks");
}

/// After a kill every frame is on one side: the stored windows hold it and
/// the log has its message, or the stored ratchet still opens it.
fn assert_no_frame_between(st: &crate::State, dir: &std::path::Path, frames: &[(u64, Vec<u8>)], rt: &tokio::runtime::Runtime) {
    let handle = st.active.as_ref().expect("stored").handle.clone();
    assert!(handle.flush_blocking(), "drained");
    let ts = molt_storage::peek_transport_state(dir).unwrap_or_default();
    let mut ratchet = molt_net::MlsMember::restore(&ts.mls.expect("a ratchet on disk")).expect("restores");
    let window = ts.accepted.get("petra").cloned().unwrap_or_default();
    let logged: Vec<String> = rt
        .block_on(handle.read_log_from(1))
        .expect("read")
        .into_iter()
        .filter_map(|e| if let WorkspaceEvent::Chat(m) = e.body { Some(m.body) } else { None })
        .collect();
    for (seq, wire) in frames {
        let held = window.is_accepted(*seq);
        assert!(held || ratchet.decrypt(wire).is_ok(), "seq {seq}: consumed on disk and not in the window");
        assert!(!held || logged.contains(&format!("line {seq}")), "seq {seq}: claimed and not in the log");
    }
}

/// The stored ratchet carries the windows of its own moment: a kill any
/// time after a burst began finds no frame consumed and unclaimed.
#[test]
fn a_stored_ratchet_is_never_ahead_of_the_stored_windows() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, dir) = stored_bystander("walter");
    let (walter_mls, mut petra_mls, _dora2) = mls_group();
    let frames = sealed(&mut petra_mls, 1..=60);
    let mls = super::delivery_tests::attach_dead_group_of(&mut walter, walter_mls);
    walter.presence.clock_override = Some(T);
    for (i, frame) in frames.iter().enumerate() {
        // twenty frames a second: both debounces fall into the burst
        walter.presence.clock_override = Some(T + u64::try_from(i).expect("small") / 4);
        arrives(&mut walter, &mls, frame);
        if i % 4 == 3 {
            walter.persist_mls_if_due(walter.presence_now());
            walter.save_accepted_if_due(walter.presence_now());
        }
        if i > 0 && i % 7 == 0 {
            assert_no_frame_between(&walter, &dir, &frames, &rt);
        }
    }
}

/// A save while a frame is being applied leaves that frame out: it is
/// marked, and its message is not in the log yet.
#[test]
fn a_window_stored_mid_delivery_leaves_the_frame_out() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, dir) = stored_bystander("walter");
    walter.delivery.save_mid_delivery = true;
    dora_after(&mut walter, 40, 41, line(41));
    let stored = |st: &crate::State| {
        assert!(st.active.as_ref().expect("stored").handle.flush_blocking(), "drained");
        molt_storage::peek_transport_state(&dir).unwrap_or_default().accepted.get("dora").map(|w| w.high)
    };
    assert_eq!(stored(&walter), Some(40), "claimed before it was logged");
    assert!(walter.delivery.accepted_dirty, "still to be stored");
    walter.delivery.save_mid_delivery = false;
    walter.save_accepted_now();
    assert_eq!(stored(&walter), Some(41));
}

/// A delivery inside a delivery (a re-key applies the old device's held
/// frames) leaves the outer frame out of the stored window as well.
#[test]
fn a_nested_delivery_keeps_the_outer_frame_out() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, dir) = stored_bystander("walter");
    let petra = "petra".to_string();
    assert!(walter.accept_envelope(&petra, 5));
    let before = walter.delivery.accepted.get(&petra).cloned();
    walter.delivery.landing.push(Some((petra.clone(), before)));
    assert!(walter.accept_envelope(&petra, 6));
    dora_after(&mut walter, 40, 41, line(41));
    walter.save_accepted_now();
    assert!(walter.active.as_ref().expect("stored").handle.flush_blocking(), "drained");
    let stored = molt_storage::peek_transport_state(&dir).unwrap_or_default().accepted;
    let high = |m: &str| stored.get(m).map(|w| w.high);
    assert_eq!((high("petra"), high("dora")), (Some(5), Some(41)));
    assert!(walter.delivery.accepted_dirty, "petra's frame is still to be stored");
    walter.delivery.landing.pop();
}

/// An event made before another is logged before it, also when its record
/// drains a re-key that applies held frames.
#[test]
fn a_rekey_drained_by_a_record_keeps_the_log_in_order() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    dora_after(&mut walter, 0, 2043, line(43));
    assert!(lines(&walter).is_empty(), "held behind a gap");
    let (mut walter_mls, _petra_mls, dora2) = mls_group();
    walter_mls.restore_member("dora", &dora2).expect("the re-key");
    let _mls = super::delivery_tests::attach_dead_group_of(&mut walter, walter_mls);
    walter.presence.clock_override = Some(T + 1_000);
    let me = walter.member();
    let env = walter.make_env(me, line(1));
    let seq = env.seq;
    walter.record(env);
    assert_eq!(lines(&walter).len(), 2, "both lines are here");
    assert!(handle.flush_blocking() && !handle.failed());
    let log = rt.block_on(handle.read_log_from(seq)).expect("read");
    assert_eq!(log.len(), usize::try_from(walter.next_seq - seq).expect("small"), "all of them");
}

fn seam_of(st: &crate::State) -> std::sync::Arc<molt_storage::WriterSeam> {
    st.active.as_ref().expect("stored").handle.__seam()
}

/// The seat says that its disk takes nothing, and that it is over.
#[test]
fn a_full_disk_is_said_until_it_is_over() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    seam_of(&walter).disk_full.store(true, SeqCst);
    dora_after(&mut walter, 40, 41, line(41));
    assert!(!handle.flush_blocking());
    walter.note_log_state();
    assert_eq!(walter.session.notice, "storage-failed");
    seam_of(&walter).disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    walter.note_log_state();
    assert_eq!(walter.session.notice, "");
}

/// Past the bound a peer's frame is neither taken nor acked: it comes again.
#[test]
fn a_full_backlog_takes_no_frame() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    walter.delivery.ack_due.clear();
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    assert!(handle.flush_blocking());
    for full in [true, false] {
        handle.__set_log_full(full);
        walter.delivery.inbound.clear();
        dora_after(&mut walter, 40, 41, line(41));
        let taken = walter.delivery.accepted.get("dora").is_some_and(|w| w.is_accepted(41));
        assert_eq!((taken, walter.delivery.ack_due.contains_key("dora"), lines(&walter).len()), (!full, !full, usize::from(!full)));
        assert_eq!(walter.delivery.inbound.contains_key("dora"), !full, "no trace of a refused frame");
    }
}

/// An ack claims only what the log has synced, also while more keeps coming.
#[test]
fn an_ack_waits_for_the_disk_and_not_for_a_pause() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    let dora = ["dora".to_string()];
    dora_after(&mut walter, 40, 41, line(41));
    assert!(handle.flush_blocking());
    let claimed = |st: &mut crate::State| st.next_group_ack(&dora).and_then(|a| a.claims.get("dora").map(|w| w.high));
    assert_eq!(claimed(&mut walter), Some(41));
    let synced = handle.synced_seq();
    seam_of(&walter).disk_full.store(true, SeqCst);
    dora_after(&mut walter, 41, 42, line(42));
    assert_eq!(claimed(&mut walter), None, "not on disk");
    seam_of(&walter).disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    assert!(handle.synced_seq() > synced);
    // the writer stands still again behind a newer frame
    seam_of(&walter).disk_full.store(true, SeqCst);
    dora_after(&mut walter, 42, 43, line(43));
    assert_eq!(claimed(&mut walter), Some(42), "the moment that is synced");
    assert_eq!(claimed(&mut walter), None);
    seam_of(&walter).disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    assert_eq!(claimed(&mut walter), Some(43));
}

/// A reset of the window throws the waiting ack away: it claims the old one.
#[test]
fn a_reset_window_leaves_no_old_ack_waiting() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    let dora = ["dora".to_string()];
    assert!(handle.flush_blocking());
    seam_of(&walter).disk_full.store(true, SeqCst);
    dora_after(&mut walter, 40, 41, line(41));
    assert!(walter.next_group_ack(&dora).is_none());
    walter.cmd_net_peer_rekeyed("dora".to_string(), None).expect("ack");
    seam_of(&walter).disk_full.store(false, SeqCst);
    assert!(handle.flush_blocking());
    // one more is on its way, so only a waiting moment could answer
    seam_of(&walter).disk_full.store(true, SeqCst);
    dora_after(&mut walter, 0, 1, line(1));
    let sheet = walter.next_group_ack(&dora);
    assert!(sheet.is_none(), "{sheet:?}");
}

/// A sender the last sheet did not name gets its ack, however steadily this
/// seat's own chain frames keep the disk one message behind.
#[test]
fn chain_traffic_does_not_starve_a_new_senders_ack() {
    use std::sync::atomic::Ordering::SeqCst;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    super::delivery_tests::attach_dead_group(&mut walter, false);
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    let me = walter.member();
    dora_after(&mut walter, 40, 41, line(41));
    let now = walter.presence_now() + 60;
    for _ in 0..4 {
        seam_of(&walter).disk_full.store(false, SeqCst);
        assert!(handle.flush_blocking());
        seam_of(&walter).disk_full.store(true, SeqCst);
        let request = walter.make_env(me.clone(), WorkspaceEvent::chain_request(1, Vec::new()));
        walter.record(request);
        walter.flush_due_acks(now);
    }
    let last = walter.delivery.last_group_ack.as_ref().expect("a sheet");
    assert_eq!(last.claims.get("dora").map(|w| w.high), Some(41));
}

/// After a reset nothing of the old window is claimed any more, not by a
/// sheet already queued either, and the next one is no repeat of the last.
#[test]
fn a_reset_window_leaves_the_queued_sheet() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    super::delivery_tests::attach_dead_group(&mut walter, false);
    dora_after(&mut walter, 40, 41, line(41));
    assert!(walter.active.as_ref().expect("stored").handle.flush_blocking());
    let now = walter.presence_now() + 60;
    walter.flush_due_acks(now);
    let claims = |st: &crate::State| {
        let queued = st.group_net.as_ref().expect("group").handle.__queued_ack().expect("a sheet");
        let last = st.delivery.last_group_ack.as_ref().expect("a sheet");
        (queued.claims.contains_key("dora"), last.claims.contains_key("dora"))
    };
    assert_eq!(claims(&walter), (true, true));
    walter.rekey_reset("dora");
    assert_eq!(claims(&walter), (false, false));
}

fn queued(st: &crate::State) -> Option<molt_net::group_ack::GroupAck> {
    st.group_net.as_ref().expect("group").handle.__queued_ack()
}

/// A sheet no relay took is said again, though nothing changed since.
#[test]
fn a_sheet_that_did_not_leave_is_said_again() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    super::delivery_tests::attach_dead_group(&mut walter, false);
    let now = walter.presence_now() + 60;
    walter.flush_due_acks(now);
    let first = queued(&walter).expect("a sheet");
    walter.delivery.ack_due.insert("dora".to_string(), now);
    walter.flush_due_acks(now);
    assert_eq!(queued(&walter).expect("a sheet").at, first.at, "it is on its way");
    let again = (0..600).any(|_| {
        rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(100)));
        walter.flush_due_acks(now);
        walter.delivery.ack_lost
    });
    assert!(again, "never told");
    assert_eq!(queued(&walter).expect("a sheet").at, first.at, "not at once");
    walter.flush_due_acks(now + 10);
    let next = queued(&walter).expect("a sheet");
    assert!(next.at > first.at);
    assert_eq!(next.claims, first.claims);
    // hours without a relay cost no generation per try
    let sent = |st: &crate::State| st.group_net.as_ref().expect("group").mls.lock().expect("mls").own_generation();
    let before = sent(&walter);
    for hour in 1..=48 {
        walter.flush_due_acks(now + hour * 3_600);
        for _ in 0..600 {
            if walter.delivery.ack_lost {
                break;
            }
            rt.block_on(tokio::time::sleep(std::time::Duration::from_millis(20)));
            walter.flush_due_acks(now + hour * 3_600);
        }
        assert!(walter.delivery.ack_lost, "hour {hour}: no try");
    }
    assert!(sent(&walter) - before <= 1, "{} tries were encrypted", sent(&walter) - before);
}

/// No sheet is made between a merged re-key and its window reset.
#[test]
fn no_sheet_is_made_before_a_merged_rekey_is_drained() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut petra, _tmp, _dir) = stored_bystander("petra");
    let (mut walter_mls, mut petra_mls, dora2) = mls_group();
    let (commit, _w) = walter_mls.restore_member("dora", &dora2).expect("the re-key");
    petra_mls.decrypt(&commit).expect("petra merges");
    let mls = super::delivery_tests::attach_dead_group_of(&mut petra, petra_mls);
    let now = petra.presence_now() + 60;
    petra.flush_due_acks(now);
    assert!(queued(&petra).is_none());
    assert!(petra.delivery.ack_due.contains_key("dora"), "still owed");
    petra.drain_rekeys(&mls);
    petra.delivery.ack_due.insert("dora".to_string(), now);
    petra.delivery.own_chain_seq = 1;
    petra.flush_due_acks(now);
    let high = queued(&petra).expect("a sheet").claims.get("dora").map_or(0, |w| w.high);
    assert_eq!(high, 0, "nothing of the old device");
}

/// Held messages stay held while the log takes nothing.
#[test]
fn a_full_log_leaves_held_messages_held() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut walter, _tmp, _dir) = stored_bystander("walter");
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    dora_after(&mut walter, 0, 2042, line(42));
    assert!(handle.flush_blocking());
    let held = |st: &crate::State| st.inbound_held_view().iter().map(|r| r.held).sum::<u32>();
    assert_eq!(held(&walter), 1);
    handle.__set_log_full(true);
    walter.give_up_through(&"dora".to_string(), 2041, "test");
    assert_eq!((held(&walter), lines(&walter)), (1, Vec::new()));
    handle.__set_log_full(false);
    walter.cmd_net_delivery_tick().expect("beat");
    assert_eq!((held(&walter), lines(&walter)), (0, vec![42]));
}

#[tokio::test]
async fn second_session_failed_switch_leaves_the_writer_and_group_active() {
    let (mut st, tmp, dir) = stored_bystander(SEATS[0]);
    let (mls, _, _) = mls_group();
    st.group_mls_parked = Some(std::sync::Arc::new(std::sync::Mutex::new(mls)));
    st.persist = true;
    st.session.settings.workspace_dir = tmp.path().display().to_string();
    st.session.workspaces = molt_storage::scan_workspaces(tmp.path()).iter().map(molt_storage::ScanEntry::info).collect();
    // The target is listed but locked. The active fixture has a distinct id.
    let id = st.session.workspaces[0].id.clone();
    assert!(st.cmd_open_workspace(id).is_err());
    let active = st.active.as_ref().expect("old workspace");
    active.handle.save_wallet_announced("later".into());
    let parked = st.group_mls_parked.is_some();
    st.close_active_storage();
    let ts = molt_storage::open_workspace(&dir).expect("open").0.read_transport_state();
    assert_eq!((parked, ts.wallet_announced.as_str()), (true, "later"));
}

#[test]
fn signed_approvals_and_declines_on_open_cards_wait_for_the_gap() {
    use molt_core::{ChainChange, Surface};
    let b = Builder::new(&SEATS, 2);
    let mut st = crate::chain::test_support::chain_peer_3("walter", &b);
    let id = ProposalId(7);
    let surface = Surface::Memory;
    let payload = serde_json::json!({"op":"add_note","id":7});
    let change = ChainChange::Applied { proposal_id: 7, surface, payload: payload.clone() };
    let sig = b.seal(1, change, &["dora"]).sigs[0].sig.clone();
    dora_after(&mut st, 0, 1, WorkspaceEvent::Proposed { id, surface, payload });
    dora_after(&mut st, 2, 3, WorkspaceEvent::Approved { id, by: "dora".into(), height: 1, sig });
    dora_after(&mut st, 3, 4, WorkspaceEvent::Declined { id, by: "dora".into(), hash: String::new() });
    assert!(st.inbound_held_has("dora", 3) && st.inbound_held_has("dora", 4));
    assert_eq!(st.chain_approval_count(7), 0);
    assert!(!st.stands_declined(7, "dora"));
    dora_after(&mut st, 1, 2, line(2));
    assert!(window(&st).is_accepted(3) && window(&st).is_accepted(4));
    assert!(st.stands_declined(7, "dora"));
}

#[test]
fn early_unowed_asks_inside_a_range_are_answered_before_it_joins() {
    for first in [42, 2042] {
        let (mut st, _) = bystander();
        st.lock_force(true);
        dora_after(&mut st, 41, first, line(first));
        dora_after(&mut st, first, first + 2, line(first + 2));
        assert_eq!(window(&st).early, [(41, first, first + 2)]);
        dora_after(&mut st, first, first + 1, WorkspaceEvent::LockAmnesiaAsk { nonce: 99 });
        let replies = |st: &crate::State| st.chain.lock.outbox.iter()
            .filter(|e| matches!(e.body, WorkspaceEvent::LockAmnesiaReply { nonce: 99, .. })).count();
        assert_eq!(replies(&st), usize::from(first == 42));
        dora_after(&mut st, 40, 41, line(41));
        assert_eq!(replies(&st), 1);
        assert!(window(&st).is_accepted(first + 2));
    }
}

#[test]
fn early_window_on_either_side_of_a_save_never_precedes_the_log() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut st, _tmp, dir) = stored_bystander("walter");
    let handle = st.active.as_ref().expect("stored").handle.clone();
    let disk = || {
        assert!(handle.flush_blocking());
        molt_storage::peek_transport_state(&dir).expect("stored state").accepted["dora"].clone()
    };
    st.delivery.save_mid_delivery = true;
    dora_after(&mut st, 41, 2042, line(2042));
    let before = disk();
    assert!(before.early.is_empty() && !before.is_accepted(2042));
    assert_eq!(lines(&st), [2042]);
    st.delivery.save_mid_delivery = false;
    st.save_accepted_now();
    let after = disk();
    assert_eq!(after.early, [(41, 2042, 2042)]);
    let log = rt.block_on(handle.read_log_from(1)).expect("log");
    assert_eq!(log.iter().filter(|e| matches!(&e.body, WorkspaceEvent::Chat(m) if m.body == "line 2042")).count(), 1);
    for w in [before, after] {
        st.delivery.accepted.insert("dora".into(), w);
        restart(&mut st);
        if !window(&st).early.is_empty() {
            assert_eq!((st.seen_high("dora"), st.chain_high("dora")), (2042, 0));
            assert!(st.inbound_held_from("dora"));
        }
        dora_after(&mut st, 41, 2042, line(2042));
        assert_eq!(lines(&st), [2042]);
        assert!(!window(&st).for_sheet().is_accepted(41));
    }
    dora_after(&mut st, 40, 41, line(41));
    assert_eq!(window(&st).frontier, 2042);
    assert_eq!(lines(&st), [2042, 41]);
}

#[test]
fn a_listing_cannot_join_past_a_held_message_while_the_log_is_full() {
    check_held_listing(vec![1100]);
}

#[test]
fn a_compacted_listing_cannot_join_past_a_held_message_while_the_log_is_full() {
    check_held_listing(vec![]);
}

fn check_held_listing(own: Vec<u64>) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut st, _tmp, dir) = stored_bystander("walter");
    let handle = st.active.as_ref().expect("stored").handle.clone();
    dora_after(&mut st, 0, 1100, line(1100));
    dora_after(&mut st, 1100, 3000, line(3000));
    handle.__set_log_full(true);
    let list = |st: &mut crate::State, after, through, own| {
        st.cmd_net_gap_listed(&"dora".into(), &"walter".into(), after, through, own);
    };
    list(&mut st, 40, 1064, vec![]);
    list(&mut st, 1064, 1100, own.clone());
    assert!(window(&st).frontier < 1100, "a restart would join over the unsaved line");
    handle.__set_log_full(false);
    st.save_accepted_now();
    assert!(handle.flush_blocking());
    st.delivery = Default::default();
    st.resume_windows(molt_storage::peek_transport_state(&dir).expect("stored").accepted);
    assert!(!window(&st).for_sheet().is_accepted(1100));
    dora_after(&mut st, 0, 1100, line(1100));
    list(&mut st, 1064, 1100, own);
    assert_eq!(lines(&st), [3000, 1100]);
    assert!(window(&st).is_accepted(3000));
}

#[test]
fn an_early_decision_line_waits_only_until_the_outcome_is_known() {
    let b = Builder::new(&SEATS, 2);
    let mut st = crate::chain::test_support::chain_peer_3("walter", &b);
    let id = ProposalId(7);
    let payload = serde_json::json!({"op":"add_note","id":7});
    let body = crate::State::decision_summary(7, &payload, None);
    dora_after(&mut st, 0, 1, WorkspaceEvent::Proposed { id, surface: molt_core::Surface::Memory, payload });
    let republic = &st.replica.as_ref().expect("replica").republic_id;
    let mid = crate::chat::decision_summary_id(republic, 7, false);
    let mut line = molt_core::ChatMessage::text(mid, "dora", body, T);
    line.channel = molt_core::ChannelRef::Patch { id };
    line.kind = molt_core::ChatKind::System;
    dora_after(&mut st, 2, 3, WorkspaceEvent::Chat(line));
    assert!(st.inbound_held_has("dora", 3) && window(&st).early.is_empty());
    st.proposals.get_mut(&7).expect("open card").state = molt_core::ProposalState::Applied;
    st.inbound_gap_tick(T + 1);
    assert!(st.chat_pos.contains_key(&mid));
    assert_eq!(window(&st).early, [(2, 3, 3)]);
}

#[tokio::test]
async fn loss_reopen_drops_only_the_own_commit_past_the_stored_epoch() {
    let (mut st, tmp, _) = stored_bystander("walter");
    let (mut group, _, kp) = mls_group();
    let before = group.snapshot().expect("old epoch");
    let (commit, _) = group.restore_member("dora", &kp).expect("re-key");
    let handle = st.active.take().expect("stored").handle;
    assert!(handle.merge_mls_async(before, None));
    // The kill left the synced frame and the previous transport state.
    let seq = st.next_seq;
    let env = st.make_env(st.member(), WorkspaceEvent::MlsCommit { commit: hex::encode(commit), stamp: T });
    assert!(handle.append(env));
    handle.close(None);
    st.session.settings.workspace_dir = tmp.path().display().to_string();
    let id = molt_storage::scan_workspaces(tmp.path())[0].info().id;
    st.open_stored_workspace(&id).expect("open after kill");
    let log = st.active.as_ref().expect("reopened").handle.read_log_from(1).await.expect("outbox");
    assert_eq!(log.last().expect("old log").seq, seq - 1);
    assert_eq!(st.next_seq, seq);
}

#[test]
fn loss_rekey_carries_a_reset_the_queue_refused() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut st, _tmp, dir) = stored_bystander("walter");
    let (mut group, _, kp) = mls_group();
    let (commit, welcome) = group.restore_member("dora", &kp).expect("re-key");
    let epoch = group.epoch();
    let mls = std::sync::Arc::new(std::sync::Mutex::new(group));
    st.drop_seam.refuse_saves.store(true, std::sync::atomic::Ordering::SeqCst);
    st.owe_welcome(molt_core::PendingRekeyWelcome {
        member: "dora".into(), to: anchor(), from: String::new(), height: 1,
        commit: commit.clone(), stamp: T, welcome, link_relays: vec![], founded_ts: T,
        block_v2: true, rekeyed: vec![], held: true,
    });
    let event = WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: T };
    let result = st.record_own_rekey(event, &mls, &molt_net::commit_digest(&commit));
    let disk = molt_storage::peek_transport_state(&dir).expect("state");
    let stored = molt_net::MlsMember::restore(&disk.mls.expect("epoch with the commit")).expect("restore");
    assert_eq!(stored.epoch(), epoch);
    assert_eq!(disk.accepted["dora"].proof, RestoreProof::Merge);
    assert_eq!(disk.rekey_welcomes[0].commit, commit);
    assert_eq!(result, Some(true));
}

#[tokio::test]
async fn loss_rekey_drains_the_old_device_even_at_the_backlog_limit() {
    let (mut st, _tmp, _) = stored_bystander("walter");
    let handle = st.active.as_ref().expect("stored").handle.clone();
    dora_after(&mut st, 0, 2042, line(2042));
    assert!(handle.flush_blocking());
    assert!(lines(&st).is_empty());
    handle.__set_log_full(true);
    st.reset_after_rekey("dora");
    handle.__set_log_full(false);
    assert!(handle.flush_blocking());
    assert_eq!(lines(&st), [2042]);
    assert_eq!(window(&st).high, 0);
    let log = handle.read_log_from(1).await.expect("log");
    assert!(log.iter().any(|e| matches!(&e.body, WorkspaceEvent::Chat(m) if m.body == "line 2042")));
}

#[tokio::test]
async fn loss_restart_remembers_a_gap_only_a_held_frame_showed() {
    let (mut st, _tmp, dir) = stored_bystander("walter");
    at(&mut st, 0);
    dora_after(&mut st, 0, 2042, line(2042));
    st.save_accepted_now();
    assert!(st.active.as_ref().expect("stored").handle.flush_blocking());
    st.delivery = Default::default();
    st.resume_windows(molt_storage::peek_transport_state(&dir).expect("stored").accepted);
    let debt = row(&st).expect("gap survives the hold");
    assert_eq!((debt.frontier, debt.known, debt.held), (40, 2042, 0));
    assert!(!window(&st).for_sheet().is_accepted(2042));
    super::delivery_tests::attach_dead_group(&mut st, false);
    tick(&mut st, 12);
    assert!(st.behind_peers().iter().any(|m| m == "dora"));
    assert!(st.listing_asked_for_test("dora").is_some());
    st.cmd_net_gap_listed(&"dora".into(), &"walter".into(), 40, 1064, vec![]);
    dora_after(&mut st, 0, 2042, line(2042));
    st.cmd_net_gap_listed(&"dora".into(), &"walter".into(), 1064, 2042, vec![2042]);
    tick(&mut st, 13);
    assert_eq!(lines(&st), [2042]);
    assert!(row(&st).is_none());
}

#[test]
fn loss_founding_device_owes_the_unheard_senders_start() {
    let b = Builder::new_with_features(&SEATS, 2, &["memory"], true);
    for founding in [true, false] {
        let mut st = crate::chain::test_support::genesis_seat("walter", &b, b.blocks.clone());
        let seed = if founding { Builder::seat_keys(1).0 } else { [99; 32] };
        let (sk, _) = molt_net::nostr_identity(&seed, "t");
        st.nostr = Some(crate::NostrTransport {
            sk: zeroize::Zeroizing::new(sk.to_vec()), relays: vec![], rotation_seed: [0; 32],
        });
        dora_after(&mut st, 2041, 2042, line(2042));
        assert_eq!(lines(&st), [2042]);
        assert_eq!(window(&st).for_sheet().is_accepted(2), !founding);
        if founding {
            restart(&mut st);
            dora_after(&mut st, 0, 2, line(2));
            dora_after(&mut st, 2, 2041, line(2041));
            assert_eq!(lines(&st), [2042, 2, 2041]);
            assert_eq!(window(&st).frontier, 2042);
        }
    }
}

fn reaction(target: MessageId, emoji: &str, op: Option<molt_core::ReactOp>) -> WorkspaceEvent {
    WorkspaceEvent::ChatReacted { index: 0, id: Some(target), emoji: emoji.into(), by: "dora".into(), op }
}

const TARGET: MessageId = MessageId([61; 16]);

#[tokio::test]
async fn loss_parked_reaction_survives_a_kill_by_resend() {
    parked_resend(reaction(TARGET, "👍", Some(molt_core::ReactOp::Add)));
}

#[tokio::test]
async fn loss_parked_delete_survives_a_kill_by_resend() {
    parked_resend(WorkspaceEvent::ChatDeleted { index: 0, id: Some(TARGET), by: "dora".into() });
}

#[tokio::test]
async fn loss_parked_removal_survives_a_kill_by_resend() {
    parked_resend(WorkspaceEvent::FileRemoved { index: 0, id: Some(TARGET), by: "dora".into() });
}

#[tokio::test]
async fn loss_ref_mixed_receipts_are_accepted_before_a_kill() {
    let (mut st, _tmp, dir) = stored_bystander("walter");
    at(&mut st, 0);
    wire(&mut st, "petra", 1, chat(62, "known"));
    let known = MessageId([62; 16]);
    let body = WorkspaceEvent::ChatRead { ids: vec![TARGET, known], by: "dora".into() };
    dora_after(&mut st, 40, 41, body);
    assert!(st.parked.holds(&TARGET));
    st.save_accepted_now();
    assert!(st.active.as_ref().expect("stored").handle.flush_blocking());
    let saved = molt_storage::peek_transport_state(&dir).expect("stored").accepted;
    assert!(saved["dora"].for_sheet().is_accepted(41));
    assert!(saved["dora"].pending_refs.is_empty());
    let b = Builder::new(&SEATS, 2);
    let mut back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", false);
    back.resume_windows(saved);
    assert!(back.chat[back.chat_pos[&known]].read_by.contains("dora"));
    dora_after(&mut back, 41, 42, line(42));
    assert_eq!(window(&back).frontier, 42);
}

#[test]
fn a_rekeyed_legacy_reaction_survives_replaying_the_same_saved_park() {
    let (mut st, _) = bystander();
    dora_after(&mut st, 40, 41, reaction(TARGET, "👍", None));
    st.reset_after_rekey("dora");
    let windows = st.storable_windows();
    st.post_chat_message(
        "dora".into(),
        molt_core::ChatMessage::text(TARGET, "dora", "target", T),
    );
    st.drain_chat_refs(TARGET);
    assert!(st.chat[st.chat_pos[&TARGET]].reactions.contains_key("👍"));
    st.delivery = Default::default();
    st.resume_windows(windows);
    assert!(st.chat[st.chat_pos[&TARGET]].reactions.contains_key("👍"));
}

#[test]
fn parked_operations_finish_if_target_already_landed_in_log() {
    let (mut st, _) = bystander();
    dora_after(
        &mut st,
        40,
        41,
        WorkspaceEvent::ChatDeleted {
            index: 0,
            id: Some(TARGET),
            by: "dora".into(),
        },
    );
    let windows = st.storable_windows();
    assert!(windows["dora"].for_sheet().parked_chat.is_empty());
    st.parked.clear();
    let msg = molt_core::ChatMessage::text(TARGET, "dora", "target", T);
    st.post_chat_message("dora".into(), msg);
    st.delivery = Default::default();
    st.resume_windows(windows);
    assert_eq!(
        st.chat[st.chat_pos[&TARGET]].deleted_by.as_deref(),
        Some("dora")
    );
    assert!(!st.parked.holds(&TARGET));
}

#[tokio::test]
async fn parked_operations_survive_without_a_resend() {
    for body in [
        reaction(TARGET, "👍", Some(molt_core::ReactOp::Add)),
        WorkspaceEvent::ChatDeleted {
            index: 0,
            id: Some(TARGET),
            by: "dora".into(),
        },
        WorkspaceEvent::FileRemoved {
            index: 0,
            id: Some(TARGET),
            by: "dora".into(),
        },
    ] {
        parked_restart(body, false);
    }
}

fn parked_resend(body: WorkspaceEvent) {
    parked_restart(body, true);
}

fn parked_restart(body: WorkspaceEvent, resend: bool) {
    use WorkspaceEvent::*;
    let target = TARGET;
    let (mut st, _tmp, dir) = stored_bystander("walter");
    at(&mut st, 0);
    dora_after(&mut st, 41, 42, body.clone());
    assert!(st.inbound_held_has("dora", 42));
    // The target is still in flight when the sender reports it gone.
    at(&mut st, 20);
    st.cmd_net_gap_answered("dora".into(), "walter".into(), vec![], vec![41]);
    tick(&mut st, crate::net::GAP_FALLBACK_SECS - 1);
    assert!(st.parked.holds(&target));
    st.save_accepted_now();
    assert!(st.active.as_ref().expect("stored").handle.flush_blocking());
    let saved = molt_storage::peek_transport_state(&dir).expect("stored").accepted;
    assert!(!saved["dora"].for_sheet().is_accepted(42), "{body:?}");
    let b = Builder::new(&SEATS, 2);
    let mut back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", false);
    back.resume_windows(saved);
    let mut msg = molt_core::ChatMessage::text(target, "dora", "target", T);
    if matches!(body, FileRemoved { .. }) {
        msg.file = Some(test_share());
    }
    dora_after(&mut back, 40, 41, Chat(msg));
    if resend {
        dora_after(&mut back, 41, 42, body.clone());
    }
    assert!(window(&back).is_accepted(42));
    let m = &back.chat[back.chat_pos[&target]];
    match body {
        ChatReacted { .. } => assert_eq!(m.reactions["👍"], ["dora"]),
        ChatDeleted { .. } => assert_eq!(m.deleted_by.as_deref(), Some("dora")),
        FileRemoved { .. } => assert!(!m.file.as_ref().expect("share").available),
        _ => unreachable!(),
    }
}

#[test]
fn loss_newer_reaction_wins_before_and_after_the_target() {
    for parked in [true, false] {
        let (mut st, _) = bystander();
        let id = MessageId([61; 16]);
        if !parked {
            wire(&mut st, "petra", 1, chat(61, "target"));
        }
        at(&mut st, 0);
        dora_after(&mut st, 41, 42, reaction(id, "🎉", Some(molt_core::ReactOp::Add)));
        tick(&mut st, 61);
        dora_after(&mut st, 40, 41, reaction(id, "👍", Some(molt_core::ReactOp::Add)));
        if parked {
            wire(&mut st, "petra", 1, chat(61, "target"));
        }
        let m = &st.chat[st.chat_pos[&id]];
        assert!(m.reactions.contains_key("🎉"), "parked={parked}");
    }
}

#[tokio::test]
async fn loss_legacy_toggle_survives_a_window_behind_the_log() {
    let (mut st, _tmp, dir) = stored_bystander("walter");
    let id = MessageId([101; 16]);
    let body = reaction(id, "👍", None);
    dora_after(&mut st, 40, 41, body.clone());
    let b = Builder::new(&SEATS, 2);
    let mut back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", false);
    back.resume_windows(molt_storage::peek_transport_state(&dir).expect("stored").accepted);
    assert!(!window(&back).is_accepted(41));
    dora_after(&mut back, 40, 41, body.clone());
    assert!(back.chat[back.chat_pos[&id]].reactions.contains_key("👍"));
    dora_after(&mut back, 41, 42, body);
    assert!(back.chat[back.chat_pos[&id]].reactions.is_empty());
}

#[test]
fn loss_old_park_does_not_order_the_new_devices_reactions() {
    let (mut st, _) = bystander();
    dora_after(&mut st, 40, 41, reaction(TARGET, "👍", Some(molt_core::ReactOp::Add)));
    st.reset_after_rekey("dora");
    wire(&mut st, "petra", 1, chat(61, "target"));
    dora_after(&mut st, 0, 1, reaction(TARGET, "🎉", Some(molt_core::ReactOp::Add)));
    assert!(st.chat[st.chat_pos[&TARGET]].reactions.contains_key("🎉"));
}

#[tokio::test]
async fn loss_review_reset_still_orders_the_new_device_after_a_kill() {
    let (mut st, _tmp, dir) = stored_bystander("walter");
    let id = MessageId([101; 16]);
    dora_after(&mut st, 40, 41, reaction(id, "👍", Some(molt_core::ReactOp::Add)));
    st.reset_after_rekey("dora");
    let b = Builder::new(&SEATS, 2);
    let mut back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", false);
    back.resume_windows(molt_storage::peek_transport_state(&dir).expect("stored").accepted);
    dora_after(&mut back, 0, 1, reaction(id, "🎉", Some(molt_core::ReactOp::Add)));
    assert!(back.chat[back.chat_pos[&id]].reactions.contains_key("🎉"));
}

#[test]
fn loss_review_resend_after_a_live_drain_only_accepts_the_deletion() {
    let (mut st, _) = bystander();
    let delete = WorkspaceEvent::ChatDeleted { index: 0, id: Some(TARGET), by: "dora".into() };
    dora_after(&mut st, 0, 42, delete.clone());
    dora_after(&mut st, 40, 41, chat(61, "target"));
    assert!(st.chat[st.chat_pos[&TARGET]].deleted_by.is_some());
    let seq = st.next_seq;
    dora_after(&mut st, 0, 42, delete);
    assert!(window(&st).is_accepted(42));
    assert_eq!(st.next_seq, seq);
}

#[test]
fn loss_review_resend_after_a_live_drain_only_accepts_the_removal() {
    let (mut st, _) = bystander();
    let remove = WorkspaceEvent::FileRemoved { index: 0, id: Some(TARGET), by: "dora".into() };
    dora_after(&mut st, 0, 42, remove.clone());
    let mut msg = molt_core::ChatMessage::text(TARGET, "dora", "target", T);
    msg.file = Some(test_share());
    dora_after(&mut st, 40, 41, WorkspaceEvent::Chat(msg));
    assert!(!st.chat[st.chat_pos[&TARGET]].file.as_ref().expect("share").available);
    let seq = st.next_seq;
    dora_after(&mut st, 0, 42, remove);
    assert!(window(&st).is_accepted(42));
    assert_eq!(st.next_seq, seq);
}

#[test]
fn loss_review_remove_overtaking_a_switch_leaves_no_reaction() {
    let (mut st, _) = bystander();
    let id = MessageId([101; 16]);
    at(&mut st, 0);
    dora_after(&mut st, 40, 41, reaction(id, "👍", Some(molt_core::ReactOp::Add)));
    dora_after(&mut st, 42, 43, reaction(id, "🎉", Some(molt_core::ReactOp::Remove)));
    tick(&mut st, 61);
    dora_after(&mut st, 41, 42, reaction(id, "🎉", Some(molt_core::ReactOp::Add)));
    assert!(st.chat[st.chat_pos[&id]].reactions.is_empty());
}

fn test_share() -> molt_core::FileMeta {
    molt_core::FileMeta {
        name: "a.bin".into(), size: 1, kind: "bin".into(), modified: T, available: true,
        checksum: String::new(), key_b64: String::new(), pieces: 0, root: String::new(),
    }
}

#[test]
fn loss_ref_absent_target_releases_a_vote_and_block_beyond_the_window() {
    use molt_core::{ChainChange, Surface};
    let mut b = Builder::new(&SEATS, 2);
    let mut st = crate::chain::test_support::chain_peer_3("walter", &b);
    at(&mut st, 0);
    let id = ProposalId(7);
    let surface = Surface::Memory;
    let payload = serde_json::json!({"op":"add_note","id":7});
    let change = ChainChange::Applied { proposal_id: 7, surface, payload: payload.clone() };
    let sig = b.seal(1, change.clone(), &["dora"]).sigs[0].sig.clone();
    dora_after(&mut st, 0, 1, WorkspaceEvent::Proposed { id, surface, payload });
    dora_after(&mut st, 1, 2, reaction(TARGET, "👍", None));
    for seq in 3..=1102 {
        dora_after(&mut st, seq - 1, seq, line(seq));
    }
    dora_after(&mut st, 1102, 1103, WorkspaceEvent::Approved { id, by: "dora".into(), height: 1, sig });
    tick(&mut st, crate::net::GAP_FALLBACK_SECS - 1);
    assert!(!window(&st).is_accepted(2) && st.inbound_held_has("dora", 1103));
    tick(&mut st, crate::net::GAP_FALLBACK_SECS);
    assert_eq!(st.chain_approval_count(7), 1);
    let block = b.commit(change, &["dora", "petra"]);
    dora_after(&mut st, 1103, 1104, WorkspaceEvent::Committed(block));
    assert_eq!(st.chain.blocks.len(), 2);
    assert_eq!(window(&st).frontier, 1104);
    assert_eq!(lines(&st).len(), 1100);
    assert!(st.parked.holds(&TARGET));
}

#[test]
fn loss_ref_restored_seat_accepts_old_receipts_from_every_peer() {
    let mut b = Builder::new(&SEATS, 2);
    b.commit_restored("walter", &anchor(), &["petra", "dora"]);
    let mut st = crate::chain::test_support::genesis_seat("walter", &b, b.blocks.clone());
    at(&mut st, 0);
    for peer in ["petra", "dora"] {
        wire(&mut st, peer, 2042, WorkspaceEvent::ChatRead { by: peer.into(), ids: vec![TARGET] });
        assert!(st.delivery.accepted[peer].for_sheet().is_accepted(2042));
        for seq in 2043..=3142 {
            wire(&mut st, peer, seq, WorkspaceEvent::ChatRead { by: peer.into(), ids: vec![TARGET] });
        }
        let w = &st.delivery.accepted[peer];
        assert_eq!((w.high, w.frontier, w.known), (3142, 3142, 0));
    }
    tick(&mut st, 12);
    assert!(st.behind_peers().is_empty());
    assert!(st.chat.is_empty() && st.parked.holds(&TARGET));
}

#[test]
fn loss_ref_forgotten_thread_does_not_hold_its_author() {
    let (mut st, _) = bystander();
    let now = crate::now_secs();
    st.presence.clock_override = Some(now);
    let msg = molt_core::ChatMessage::text(TARGET, "dora", "topic", now)
        .with_channel(molt_core::ChannelRef::Topic { name: "a".into() });
    dora_after(&mut st, 40, 41, WorkspaceEvent::Chat(msg));
    st.cmd_thread_forget("a".into()).expect("forget");
    assert!(st.chat_pos.contains_key(&TARGET));
    st.compact_chat_at(1, now).expect("drop the thread");
    assert!(!st.chat_pos.contains_key(&TARGET));
    dora_after(&mut st, 41, 42, WorkspaceEvent::ChatDeleted { index: 0, id: Some(TARGET), by: "dora".into() });
    dora_after(&mut st, 42, 43, line(43));
    st.inbound_gap_tick(now + crate::net::GAP_FALLBACK_SECS);
    assert_eq!(window(&st).frontier, 43);
    assert!(!st.chat_pos.contains_key(&TARGET));
}

#[test]
fn loss_ref_resend_and_restart_keep_the_first_refusal_and_sparse_link() {
    let (mut st, _) = bystander();
    let remove = WorkspaceEvent::FileRemoved { index: 0, id: Some(TARGET), by: "dora".into() };
    at(&mut st, 0);
    dora_after(&mut st, 40, 80, remove.clone());
    at(&mut st, 20);
    dora_after(&mut st, 40, 80, remove);
    let saved = serde_json::to_vec(&st.storable_windows()).expect("windows");
    st.delivery = Default::default();
    st.parked.clear();
    at(&mut st, 40);
    st.resume_windows(serde_json::from_slice(&saved).expect("stored"));
    tick(&mut st, crate::net::GAP_FALLBACK_SECS - 1);
    assert!(!window(&st).for_sheet().is_accepted(80));
    tick(&mut st, crate::net::GAP_FALLBACK_SECS);
    assert_eq!(window(&st).frontier, 80);
    assert!(window(&st).for_sheet().is_accepted(80));
    assert!(st.delivery.ack_due.contains_key("dora"));
}

#[test]
fn loss_ref_mixed_batch_is_accepted_before_either_missing_target() {
    let (mut st, _) = bystander();
    at(&mut st, 0);
    let ids = vec![MessageId([101; 16]), TARGET, MessageId([62; 16])];
    dora_after(&mut st, 40, 41, WorkspaceEvent::ChatRead { ids, by: "dora".into() });
    assert!(window(&st).for_sheet().is_accepted(41));
    assert_eq!(window(&st).frontier, 41);
    assert!(st.delivery.ack_due.contains_key("dora"));
    st.delivery.ack_due.clear();
    wire(&mut st, "petra", 1, chat(61, "first"));
    wire(&mut st, "petra", 2, chat(62, "last"));
    assert!(!st.delivery.ack_due.contains_key("dora"));
    for id in [TARGET, MessageId([62; 16])] {
        assert!(st.chat[st.chat_pos[&id]].read_by.contains("dora"));
    }
}

#[test]
fn loss_ref_first_after_skip_sets_the_baseline() {
    let (mut st, _) = bystander();
    at(&mut st, 0);
    st.cmd_resync_seat("dora".into(), true).expect("skip");
    dora_after(&mut st, 2041, 2042, reaction(TARGET, "👍", None));
    assert_eq!((window(&st).frontier, window(&st).known), (2041, 2042));
    wire(&mut st, "petra", 1, chat(61, "target"));
    assert_eq!((window(&st).frontier, window(&st).known), (2042, 0));
}

#[tokio::test]
async fn loss_ref_level_listing_ends_a_stale_known_without_advancing() {
    let (mut st, _) = bystander();
    at(&mut st, 0);
    dora_after(&mut st, 0, 2042, line(2042));
    let saved = st.storable_windows();
    st.delivery = Default::default();
    st.resume_windows(saved);
    super::delivery_tests::attach_dead_group(&mut st, false);
    tick(&mut st, 12);
    let asked = st.listing_asked_for_test("dora").expect("listing ask");
    st.cmd_net_gap_listed(&"dora".into(), &"walter".into(), 39, 39, vec![]);
    assert_eq!(window(&st).known, 2042);
    st.cmd_net_gap_listed(&"dora".into(), &"walter".into(), 40, 40, vec![]);
    tick(&mut st, 60);
    assert_eq!(st.listing_asked_for_test("dora"), Some(asked));
    assert_eq!((window(&st).known, window(&st).frontier), (0, 40));
    assert!(!window(&st).is_accepted(2042));
    assert!(row(&st).is_none());
}

#[tokio::test]
async fn loss_ref_a_save_during_the_next_frame_keeps_the_wait() {
    let (mut st, _tmp, dir) = stored_bystander("walter");
    at(&mut st, 0);
    dora_after(&mut st, 40, 41, reaction(TARGET, "👍", None));
    st.delivery.save_mid_delivery = true;
    dora_after(&mut st, 41, 42, line(42));
    assert!(st.active.as_ref().expect("stored").handle.flush_blocking());
    let saved = molt_storage::peek_transport_state(&dir).expect("stored").accepted;
    st.delivery = Default::default();
    st.parked.clear();
    st.resume_windows(saved);
    tick(&mut st, crate::net::GAP_FALLBACK_SECS);
    assert_eq!(window(&st).frontier, 41);
    assert!(!window(&st).is_accepted(42));
}

#[test]
fn loss_ref_first_receipt_does_not_make_the_next_one_wait() {
    let (mut st, _) = bystander();
    at(&mut st, 0);
    st.cmd_resync_seat("dora".into(), true).expect("skip");
    for seq in [2042, 2043] {
        dora_after(&mut st, seq - 1, seq, WorkspaceEvent::ChatRead { ids: vec![TARGET], by: "dora".into() });
    }
    assert!(!st.inbound_held_has("dora", 2043));
    assert_eq!(window(&st).frontier, 2043);
}

#[test]
fn loss_ref_time_in_the_hold_counts_from_each_arrival() {
    let (mut st, _) = bystander();
    at(&mut st, 0);
    dora_after(&mut st, 41, 42, reaction(TARGET, "👍", None));
    at(&mut st, 10);
    dora_after(&mut st, 42, 43, WorkspaceEvent::ChatDeleted { index: 0, id: Some(TARGET), by: "dora".into() });
    assert!(st.inbound_held_has("dora", 42) && st.inbound_held_has("dora", 43));
    at(&mut st, 20);
    dora_after(&mut st, 40, 41, line(41));
    tick(&mut st, crate::net::GAP_FALLBACK_SECS);
    assert_eq!(window(&st).frontier, 42);
    assert!(!window(&st).is_accepted(43));
    tick(&mut st, crate::net::GAP_FALLBACK_SECS + 10);
    assert_eq!(window(&st).frontier, 43);
}

#[test]
fn loss_ref_a_backlog_crosses_the_window_in_one_minute() {
    let (mut st, _) = bystander();
    at(&mut st, 0);
    for seq in 41..=1140 {
        dora_after(&mut st, seq - 1, seq, WorkspaceEvent::FileRemoved { index: 0, id: Some(TARGET), by: "dora".into() });
    }
    assert!(st.inbound_held_has("dora", 1140));
    tick(&mut st, crate::net::GAP_FALLBACK_SECS);
    assert_eq!(window(&st).frontier, 1140);
    assert!(st.parked.holds(&TARGET));
}

#[test]
fn loss_ref_local_decision_drains_reactions_and_receipts() {
    let (mut st, _) = bystander();
    let republic = &st.replica.as_ref().expect("republic").republic_id;
    let id = crate::chat::decision_summary_id(republic, 7, false);
    dora_after(&mut st, 40, 41, reaction(id, "👍", None));
    wire(&mut st, "petra", 1, WorkspaceEvent::ChatRead { ids: vec![id], by: "petra".into() });
    assert!(st.parked.holds(&id) && !window(&st).is_accepted(41));
    st.post_decision_summary(7, &serde_json::json!({"op":"add_note","id":7}), None);
    let msg = &st.chat[st.chat_pos[&id]];
    assert!(!st.parked.holds(&id));
    assert_eq!(msg.reactions["👍"], ["dora"]);
    assert!(msg.read_by.contains("petra"));
    assert_eq!(window(&st).frontier, 41);
}
