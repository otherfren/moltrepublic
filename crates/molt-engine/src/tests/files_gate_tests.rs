// SPDX-License-Identifier: GPL-3.0-or-later
//! G3 of the effect gate (`docs_archive/chain/effect_gate_plan.md` E-F, E-M):
//! forgetting a share path and dropping mirrored pieces wait for the
//! fold at the final height `F`.

use crate::chain::block_hash;
use crate::chain::test_support::*;
use super::support::stored_chain_signer;
use molt_core::{ChainBlock, ChainChange, HeightHash, MessageId, MirrorJob, Surface, WorkspaceEvent};
use serde_json::json;

const S: MessageId = MessageId([5u8; 16]);

/// A Files change for share `S` shared by `by`, with series material.
fn files(pid: u64, op: &str, by: &str) -> ChainChange {
    files_of(S, pid, op, by)
}

/// [`files`] for share `id`.
fn files_of(id: MessageId, pid: u64, op: &str, by: &str) -> ChainChange {
    ChainChange::Applied {
        proposal_id: pid,
        surface: Surface::Files,
        payload: json!({
            "op": op, "id": id.to_string(), "by": by, "name": "a.bin", "kind": "BIN",
            "size": 1, "checksum": "ab".repeat(32), "shared_ts": 1,
            "key_b64": "A".repeat(43) + "=", "pieces": 1, "root": "cd".repeat(32)
        }),
    }
}

/// Walter holding genesis + two notes of a 2-of-3 chain.
fn walter_at_two() -> (crate::State, Builder) {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    let walter = chain_peer_3("walter", &b);
    (walter, b)
}

/// `seat` shows the block at `height` of `b` on walter's branch.
fn report(walter: &mut crate::State, b: &Builder, seat: &str, seq: u64, height: u64) {
    let block = b.blocks.iter().find(|x| x.height == height).expect("a block");
    let known = vec![HeightHash { height, hash: block_hash(&b.republic_id, block) }];
    wire(walter, seat, seq, WorkspaceEvent::chain_request(height + 1, known));
}

/// A note at `height` that wins the tie-break over `lose`.
fn winner_over(b: &Builder, height: u64, lose: &ChainBlock) -> ChainBlock {
    let rid = &b.republic_id;
    (100..400)
        .map(|i| {
            let change = ChainChange::Applied {
                proposal_id: i,
                surface: Surface::Memory,
                payload: json!({ "op": "add_note", "title": i }),
            };
            b.seal(height, change, &["petra", "dora"])
        })
        .find(|w| block_hash(rid, w) < block_hash(rid, lose))
        .expect("a winning competitor")
}

fn a_job() -> MirrorJob {
    MirrorJob {
        count: 1,
        size: 1,
        root: "cd".repeat(32),
        key: vec![0; 32],
        started_at: 1,
        held: vec![1],
        complete: true,
        bytes: 1,
    }
}

/// E-F keystone: the delete applied, then lost its height to a fork -
/// the sharer still knows the file.
#[test]
fn a_files_delete_whose_block_is_displaced_never_forgets_the_path() {
    let (mut walter, b) = walter_at_two();
    walter.files.share_paths.insert(S, std::path::PathBuf::from("/nonexistent/a.bin"));
    let delete = b.seal(3, files(30, "delete", "walter"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete.clone());
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3, "the delete applied");
    assert!(walter.share_deleted(&S), "the current fold reads it deleted");
    assert!(walter.files.share_paths.contains_key(&S), "not final: the path stays");
    walter.settle_gone_shares();
    assert!(walter.files.share_paths.contains_key(&S), "a beat before final forgets nothing");

    walter.receive_block_from("dora", winner_over(&b, 3, &delete));
    assert!(!walter.share_deleted(&S), "the delete was displaced");
    walter.settle_gone_shares();
    assert!(walter.files.share_paths.contains_key(&S), "the displaced delete never forgets");
}

/// E-F: a delete that turned final forgets the path on the next beat.
#[test]
fn a_final_files_delete_forgets_the_path_within_one_beat() {
    let (mut walter, mut b) = walter_at_two();
    walter.files.share_paths.insert(S, std::path::PathBuf::from("/nonexistent/a.bin"));
    let delete = b.commit(files(30, "delete", "walter"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete);
    assert!(walter.files.share_paths.contains_key(&S));
    report(&mut walter, &b, "petra", 10, 3);
    report(&mut walter, &b, "dora", 10, 3);
    assert_eq!(walter.final_height(), 3);
    walter.settle_gone_shares();
    assert!(!walter.files.share_paths.contains_key(&S), "final: the sharer forgets it");
}

/// Walter mirrors petra's share, persisted in a FINAL block at 3.
fn walter_mirroring() -> (crate::State, Builder) {
    let (mut walter, mut b) = walter_at_two();
    let persist = b.commit(files(30, "persist", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", persist);
    report(&mut walter, &b, "petra", 10, 3);
    report(&mut walter, &b, "dora", 10, 3);
    assert_eq!(walter.final_height(), 3);
    walter.files.mirror.jobs.insert(S.to_string(), a_job());
    (walter, b)
}

/// E-M keystone: a job on a persist above F - its folder on disk - survives
/// the fork that displaces the persist.
#[tokio::test]
async fn a_persist_block_displaced_by_a_fork_never_deletes_a_mirrored_piece() {
    let (mut walter, b) = walter_at_two();
    let (mut stored, tmp, _) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    walter.active = stored.active.take();
    walter.next_seq = stored.next_seq;
    let root = tmp.path().join("mirror");
    if let Some(active) = walter.active.as_mut() {
        active.prefs.mirror_dir = root.display().to_string();
    }
    let folder = root.join(S.to_string());
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("0"), b"piece").expect("piece");

    let persist = b.seal(3, files(30, "persist", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", persist.clone());
    walter.files.mirror.jobs.insert(S.to_string(), a_job());
    assert!(!walter.is_final(3), "the persist sits above F");
    walter.receive_block_from("dora", winner_over(&b, 3, &persist));
    assert!(!walter.is_persistent_share(&S), "the persist was displaced");
    walter.settle_gone_shares();
    tokio::task::yield_now().await;
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "the job survives");
    assert!(folder.join("0").is_file(), "the pieces survive");
}

/// A mirror starts on a persist that is not final yet: waiting costs disk,
/// never durability.
#[test]
fn a_mirror_starts_on_a_persist_that_is_not_yet_final() {
    let (mut walter, b) = walter_at_two();
    let persist = b.seal(3, files(30, "persist", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", persist);
    assert!(!walter.is_final(3));
    let (now, _) = walter.settle_gone_shares();
    assert_eq!(walter.mirror_candidate(&now).map(|(id, _)| id), Some(S));
}

/// After a restart F is back at the anchor: an incomplete job resumes.
#[test]
fn an_incomplete_job_resumes_after_a_restart_while_f_is_at_the_anchor() {
    let (_, mut b) = walter_at_two();
    b.commit(files(30, "persist", "petra"), &["petra", "walter"]);
    let mut walter = chain_peer_3("walter", &b);
    assert_eq!(walter.final_height(), 0, "no report yet");
    walter.files.mirror.jobs.insert(S.to_string(), MirrorJob { complete: false, held: vec![0], ..a_job() });
    let (now, _) = walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "kept");
    assert_eq!(walter.mirror_candidate(&now).map(|(id, _)| id), Some(S), "resumed");
}

/// The chat window says nothing about a job: it exists only for a share
/// that was persistent once.
#[test]
fn an_orphan_job_is_never_dropped_by_its_chat_window() {
    let (mut walter, _) = walter_at_two();
    let (young, old) = (MessageId([6u8; 16]), MessageId([7u8; 16]));
    let ages = [(young, crate::now_secs()), (old, crate::now_secs() - 400 * 86_400)];
    for (id, ts) in ages {
        let env = walter.make_env(
            "petra".to_string(),
            WorkspaceEvent::Chat(molt_core::ChatMessage::text(id, "petra", "a share", ts)),
        );
        walter.apply(&env);
        walter.files.mirror.jobs.insert(id.to_string(), a_job());
    }
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&young.to_string()), "window open: kept");
    assert!(walter.files.mirror.jobs.contains_key(&old.to_string()), "window ended: kept");
}

const T: u64 = 1_800_000_000;
const HOUR: u64 = 3_600;

fn persist_payload() -> serde_json::Value {
    let ChainChange::Applied { payload, .. } = files(30, "persist", "petra") else {
        panic!("an applied change");
    };
    payload
}

/// `seat` shows `block` on walter's branch.
fn report_block(walter: &mut crate::State, b: &Builder, seat: &str, seq: u64, block: &ChainBlock) {
    let known = vec![HeightHash { height: block.height, hash: block_hash(&b.republic_id, block) }];
    wire(walter, seat, seq, WorkspaceEvent::chain_request(block.height + 1, known));
}

/// Walter's mirror folder for `S` under a stored workspace, one piece in it.
fn mirror_folder(walter: &mut crate::State, b: &Builder) -> (tempfile::TempDir, std::path::PathBuf) {
    let (mut stored, tmp, _) = stored_chain_signer(b, "walter", &["petra", "walter", "dora"]);
    walter.active = stored.active.take();
    walter.next_seq = stored.next_seq;
    let root = tmp.path().join("mirror");
    if let Some(active) = walter.active.as_mut() {
        active.prefs.mirror_dir = root.display().to_string();
    }
    let folder = root.join(S.to_string());
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("0"), b"piece").expect("piece");
    (tmp, folder)
}

/// Walter's persist of `S` at 3 displaced, F at the winner (the head);
/// `card` registers the vote first (else the card is materialized).
fn displaced_persist(card: bool) -> (crate::State, Builder) {
    let (mut walter, b) = walter_at_two();
    walter.presence.clock_override = Some(T);
    if card {
        assert!(walter.receive_proposed(30, Surface::Files, persist_payload(), "petra"));
    }
    let persist = b.seal(3, files(30, "persist", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", persist.clone());
    walter.files.mirror.jobs.insert(S.to_string(), a_job());
    let win = winner_over(&b, 3, &persist);
    walter.receive_block_from("dora", win.clone());
    report_block(&mut walter, &b, "petra", 20, &win);
    report_block(&mut walter, &b, "dora", 20, &win);
    assert!(!walter.is_persistent_share(&S), "the persist was displaced");
    assert_eq!(walter.final_height(), 3, "F at the head");
    (walter, b)
}

fn open_card(walter: &crate::State) -> bool {
    walter.proposals.values().any(|p| {
        p.surface == Surface::Files
            && p.state == molt_core::ProposalState::Proposed
            && p.payload.get("id").and_then(serde_json::Value::as_str) == Some(S.to_string().as_str())
    })
}

/// Review probe A: an old share whose persist card reopened on
/// displacement keeps its job and pieces.
#[tokio::test]
async fn an_old_share_with_its_card_open_again_keeps_its_pieces() {
    let (mut walter, b) = displaced_persist(true);
    let (_tmp, folder) = mirror_folder(&mut walter, &b);
    let env = walter.make_env(
        "petra".to_string(),
        WorkspaceEvent::Chat(molt_core::ChatMessage::text(S, "petra", "a share", T - 400 * 86_400)),
    );
    walter.apply(&env);
    assert!(open_card(&walter), "the displaced card is open again");
    walter.presence.clock_override = Some(T + 48 * HOUR);
    walter.settle_gone_shares();
    tokio::task::yield_now().await;
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "the job stays");
    assert!(folder.join("0").is_file(), "the pieces stay");
}

/// Review probe B: a materialized card is gone on displacement; the job
/// stays through the grace and goes after 24 h as a continuous orphan.
#[test]
fn an_orphan_with_a_materialized_card_goes_only_after_the_grace() {
    let (mut walter, _) = displaced_persist(false);
    assert!(!open_card(&walter), "this seat never heard the vote");
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "the grace starts");
    walter.presence.clock_override = Some(T + 23 * HOUR);
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "within the grace");
    walter.presence.clock_override = Some(T + 24 * HOUR);
    walter.settle_gone_shares();
    assert!(!walter.files.mirror.jobs.contains_key(&S.to_string()), "24 h an orphan: dropped");
}

/// The grace restarts when a card naming the share opens in between.
#[test]
fn the_orphan_grace_restarts_when_a_card_opens() {
    let (mut walter, _) = displaced_persist(false);
    walter.settle_gone_shares();
    walter.presence.clock_override = Some(T + 12 * HOUR);
    assert!(walter.receive_proposed(31, Surface::Files, persist_payload(), "petra"));
    walter.settle_gone_shares();
    walter.presence.clock_override = Some(T + 13 * HOUR);
    walter.proposals.remove(&31);
    walter.settle_gone_shares();
    walter.presence.clock_override = Some(T + 36 * HOUR);
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "23 h since the card closed");
    walter.presence.clock_override = Some(T + 37 * HOUR);
    walter.settle_gone_shares();
    assert!(!walter.files.mirror.jobs.contains_key(&S.to_string()), "24 h continuous: dropped");
}

/// A job of unknown age is an orphan only with F at the head and no open
/// Files card naming the share.
#[test]
fn an_orphan_job_of_unknown_age_needs_f_at_the_head_and_no_open_card() {
    let (mut walter, b) = walter_at_two();
    walter.presence.clock_override = Some(T);
    walter.files.mirror.jobs.insert(S.to_string(), a_job());
    walter.settle_gone_shares();
    walter.presence.clock_override = Some(T + 48 * HOUR);
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "F below the head: kept");

    assert!(walter.receive_proposed(30, Surface::Files, persist_payload(), "petra"), "the card registers");
    report(&mut walter, &b, "petra", 10, 2);
    report(&mut walter, &b, "dora", 10, 2);
    assert_eq!(walter.final_height(), 2, "F at the head");
    walter.settle_gone_shares();
    walter.presence.clock_override = Some(T + 96 * HOUR);
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "an open card: kept");

    walter.proposals.remove(&30);
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "the grace starts");
    walter.presence.clock_override = Some(T + 120 * HOUR);
    walter.settle_gone_shares();
    assert!(!walter.files.mirror.jobs.contains_key(&S.to_string()), "orphaned for good: dropped");
}

/// `dora` delivers a block of another branch above walter's head.
fn dora_diverges(walter: &mut crate::State, b: &Builder, seq: u64, height: u64) {
    let other = b.seal_on(height, &"cd".repeat(32), files_of(MessageId([9u8; 16]), 90, "persist", "dora"), &["petra", "dora"]);
    wire(walter, "dora", seq, WorkspaceEvent::Committed(other));
    assert!(walter.chain.diverged.contains_key("dora"));
}

/// Review lane H #2: the reached F stands at the head, yet a seat on
/// another branch freezes the orphan drop; it runs again once the fork
/// closes.
#[test]
fn with_the_reached_f_at_the_head_a_diverged_seat_holds_the_orphan_drop() {
    let (mut walter, b) = walter_at_two();
    walter.presence.clock_override = Some(T);
    walter.files.mirror.jobs.insert(S.to_string(), a_job());
    report(&mut walter, &b, "petra", 10, 2);
    report(&mut walter, &b, "dora", 10, 2);
    assert_eq!(walter.final_height(), 2);
    dora_diverges(&mut walter, &b, 11, 3);
    assert_eq!(walter.final_height(), 2, "status keeps the reached F");
    walter.settle_gone_shares();
    walter.presence.clock_override = Some(T + 48 * HOUR);
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "a fork is open: kept");

    report(&mut walter, &b, "dora", 12, 2);
    assert!(!walter.chain.diverged.contains_key("dora"), "back on the branch");
    rival_expires(&mut walter, T + 49 * HOUR);
    walter.settle_gone_shares();
    walter.presence.clock_override = Some(T + 96 * HOUR);
    walter.settle_gone_shares();
    assert!(!walter.files.mirror.jobs.contains_key(&S.to_string()), "the fork closed: dropped");
}

/// Review lane H #2: a delete at or below the reached F that has not
/// fired yet waits while a seat is on another branch.
#[test]
fn a_pending_forget_below_the_reached_f_waits_while_a_fork_is_open() {
    let (mut walter, mut b) = walter_at_two();
    walter.files.share_paths.insert(S, std::path::PathBuf::from("/nonexistent/a.bin"));
    let delete = b.commit(files(30, "delete", "walter"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete);
    report(&mut walter, &b, "petra", 10, 3);
    report(&mut walter, &b, "dora", 10, 3);
    assert_eq!(walter.final_height(), 3);
    dora_diverges(&mut walter, &b, 11, 4);
    walter.settle_gone_shares();
    assert!(walter.files.share_paths.contains_key(&S), "a fork is open: the path stays");
    report(&mut walter, &b, "dora", 12, 3);
    rival_expires(&mut walter, T);
    walter.settle_gone_shares();
    assert!(!walter.files.share_paths.contains_key(&S), "the fork closed: forgotten");
}

/// The rival dora delivered is a branch nobody holds any more: it expires.
fn rival_expires(walter: &mut crate::State, at: u64) {
    walter.presence.clock_override = Some(at);
    walter.chain_heal_tick();
    walter.presence.clock_override = Some(at + HOUR);
    walter.chain_heal_tick();
    assert!(walter.chain.fork_candidates.is_empty(), "the fork closed");
}

/// A deleted share is not advertised as held.
#[test]
fn a_deleted_share_leaves_the_own_holds() {
    let (mut walter, b) = walter_mirroring();
    assert!(walter.own_mirror_holds().iter().any(|h| h.id == S));
    let delete = b.seal(4, files(40, "delete", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete);
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "not final: kept on disk");
    assert!(!walter.own_mirror_holds().iter().any(|h| h.id == S), "but not advertised");
}

/// E-M: a delete above F keeps the pieces, and keeps them when a fork
/// displaces it.
#[test]
fn a_files_delete_whose_block_is_displaced_never_drops_a_mirrored_piece() {
    let (mut walter, b) = walter_mirroring();
    let delete = b.seal(4, files(40, "delete", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete.clone());
    assert!(walter.share_deleted(&S));
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "not final: the pieces stay");

    walter.receive_block_from("dora", winner_over(&b, 4, &delete));
    assert!(walter.is_persistent_share(&S), "the delete was displaced");
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "the displaced delete never drops");
}

/// E-M keystone: a delete that is final drops the pieces within one beat.
#[test]
fn a_final_files_delete_drops_the_pieces_within_one_planning_beat() {
    let (mut walter, mut b) = walter_mirroring();
    let delete = b.commit(files(40, "delete", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete);
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()));
    report(&mut walter, &b, "petra", 11, 4);
    report(&mut walter, &b, "dora", 11, 4);
    assert_eq!(walter.final_height(), 4);
    walter.settle_gone_shares();
    assert!(!walter.files.mirror.jobs.contains_key(&S.to_string()), "final: one beat drops it");
}

// --- G6: the waiting line and the operator release ---

/// Walter's own share.
const MINE: MessageId = MessageId([8u8; 16]);

fn status(st: &mut crate::State) -> molt_core::StatusView {
    match st.handle(molt_core::Command::Status).expect("status") {
        molt_core::Reply::Status(s) => s,
        other => panic!("unexpected: {other:?}"),
    }
}

fn session(st: &mut crate::State) -> molt_core::SessionView {
    match st.handle(molt_core::Command::ReadSession).expect("session") {
        molt_core::Reply::Session(s) => *s,
        other => panic!("unexpected: {other:?}"),
    }
}

fn released(st: &mut crate::State) -> usize {
    match st.handle(molt_core::Command::ReleaseEffects).expect("release") {
        molt_core::Reply::Released { count } => count,
        other => panic!("unexpected: {other:?}"),
    }
}

fn waiting(st: &mut crate::State) -> Vec<(molt_core::GatedEffect, String, u64)> {
    status(st).effects_waiting.iter().cloned().map(|e| (e.effect, e.id, e.height)).collect()
}

/// G6 KEYSTONE: with dora silent, status names her in `final_wait` and the
/// line reads `2 effects wait for dora`; a release forgets the path and
/// drops the pieces once, a second release fires nothing.
#[test]
fn with_one_seat_silent_the_line_names_it_and_a_release_fires_the_pending_once() {
    use molt_core::GatedEffect as E;
    let (mut walter, mut b) = walter_mirroring();
    walter.files.share_paths.insert(MINE, std::path::PathBuf::from("/nonexistent/b.bin"));
    walter.receive_block_from("petra", b.commit(files_of(MINE, 40, "delete", "walter"), &["petra", "walter"]));
    walter.receive_block_from("petra", b.commit(files(50, "delete", "petra"), &["petra", "walter"]));
    report(&mut walter, &b, "petra", 11, 5);
    walter.settle_gone_shares();
    assert_eq!(walter.final_height(), 3, "dora last showed 3");

    let s = status(&mut walter);
    assert_eq!(s.chain_sync.final_wait, vec!["dora".to_string()]);
    assert_eq!(
        waiting(&mut walter),
        vec![(E::FileForget, MINE.to_string(), 4), (E::MirrorDrop, S.to_string(), 5)]
    );
    let line = session(&mut walter).effects_wait;
    assert_eq!((line.count, line.line.as_str()), (2, "2 effects wait for dora"));

    assert_eq!(released(&mut walter), 2);
    assert!(!walter.files.share_paths.contains_key(&MINE), "the path is forgotten");
    assert!(!walter.files.mirror.jobs.contains_key(&S.to_string()), "the pieces are dropped");
    assert_eq!(released(&mut walter), 0, "a second release fires nothing");
    assert!(waiting(&mut walter).is_empty());
    assert!(session(&mut walter).effects_wait.is_none(), "the line is gone");
}

/// M2: a waited-for seat on another branch, or a fork candidate, means the
/// current fold may lose: the release is refused and fires nothing; once
/// settled it fires.
#[test]
fn a_release_is_refused_while_a_fork_is_open() {
    let (mut walter, mut b) = walter_mirroring();
    walter.files.share_paths.insert(MINE, std::path::PathBuf::from("/nonexistent/b.bin"));
    walter.receive_block_from("petra", b.commit(files_of(MINE, 40, "delete", "walter"), &["petra", "walter"]));
    report(&mut walter, &b, "petra", 11, 4);
    let refused = |st: &mut crate::State| {
        matches!(st.handle(molt_core::Command::ReleaseEffects), Err(molt_core::MoltError::Branch(r)) if r == "a fork is open")
    };
    let other = molt_core::ChainDivergence { peer: "dora".to_string(), since_height: 2, seen_ts: 1 };
    walter.chain.diverged.insert("dora".to_string(), other);
    assert!(refused(&mut walter), "dora, waited for, is on another branch");
    assert!(walter.files.share_paths.contains_key(&MINE), "nothing fired");
    let line = session(&mut walter).effects_wait;
    assert_eq!(line.line, "1 effect waits for dora - other branch");
    assert_eq!(line.other_branch, vec!["dora".to_string()]);
    let s = status(&mut walter);
    assert_eq!(s.chain_sync.final_wait_diverged, vec!["dora".to_string()]);
    assert!(s.chain_sync.fork_open);
    walter.chain.diverged.clear();
    let rival = b.seal(4, files(41, "delete", "petra"), &["petra", "dora"]);
    walter.chain.fork_candidates.insert(4, rival);
    assert!(refused(&mut walter), "a fork candidate is buffered");
    assert!(status(&mut walter).chain_sync.fork_open);
    walter.chain.fork_candidates.clear();
    assert!(!status(&mut walter).chain_sync.fork_open);
    assert_eq!(released(&mut walter), 1, "settled: it fires");
    assert!(!walter.files.share_paths.contains_key(&MINE));
}

/// E-F: a displaced delete is never pending and never released.
#[test]
fn a_release_never_forgets_the_path_of_a_displaced_delete() {
    let (mut walter, b) = walter_at_two();
    walter.files.share_paths.insert(S, std::path::PathBuf::from("/nonexistent/a.bin"));
    let delete = b.seal(3, files(30, "delete", "walter"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete.clone());
    assert_eq!(waiting(&mut walter), vec![(molt_core::GatedEffect::FileForget, S.to_string(), 3)]);
    walter.receive_block_from("dora", winner_over(&b, 3, &delete));
    assert!(waiting(&mut walter).is_empty(), "displaced: no longer pending");
    assert_eq!(released(&mut walter), 0);
    assert!(walter.files.share_paths.contains_key(&S), "the path stays");
}

/// E-F: a final delete is the beat's, not the release's.
#[test]
fn a_final_delete_is_not_pending() {
    let (mut walter, mut b) = walter_at_two();
    walter.files.share_paths.insert(S, std::path::PathBuf::from("/nonexistent/a.bin"));
    walter.receive_block_from("petra", b.commit(files(30, "delete", "walter"), &["petra", "walter"]));
    report(&mut walter, &b, "petra", 10, 3);
    report(&mut walter, &b, "dora", 10, 3);
    assert!(waiting(&mut walter).is_empty());
}

/// E-M: a displaced delete keeps the pieces through a release.
#[test]
fn a_release_never_drops_pieces_of_a_displaced_delete() {
    let (mut walter, b) = walter_mirroring();
    let delete = b.seal(4, files(40, "delete", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", delete.clone());
    assert_eq!(waiting(&mut walter), vec![(molt_core::GatedEffect::MirrorDrop, S.to_string(), 4)]);
    walter.receive_block_from("dora", winner_over(&b, 4, &delete));
    assert!(waiting(&mut walter).is_empty());
    assert_eq!(released(&mut walter), 0);
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "the pieces stay");
}

/// E-M: a displaced persist (an orphan job) is never released: a re-seal
/// may bring the share back.
#[test]
fn a_release_never_drops_an_orphan_job() {
    let (mut walter, _) = displaced_persist(false);
    walter.settle_gone_shares();
    assert!(waiting(&mut walter).is_empty());
    assert_eq!(released(&mut walter), 0);
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()));
}

fn session_changes(rx: &mut tokio::sync::broadcast::Receiver<molt_core::Event>) -> usize {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|e| matches!(e, molt_core::Event::SessionChanged { .. }))
        .count()
}

/// F passes on a head report alone: the 1 s tick tells the frontends,
/// once, so the line and its button do not go stale.
#[test]
fn a_head_report_that_raises_f_refreshes_the_frontends_once() {
    let (mut walter, mut b) = walter_at_two();
    walter.files.share_paths.insert(S, std::path::PathBuf::from("/nonexistent/a.bin"));
    walter.receive_block_from("petra", b.commit(files(30, "delete", "walter"), &["petra", "walter"]));
    report(&mut walter, &b, "petra", 10, 3);
    walter.effects_tick();
    let mut rx = walter.subscribe_events();
    walter.effects_tick();
    assert_eq!(session_changes(&mut rx), 0, "nothing changed: no event");
    report(&mut walter, &b, "dora", 10, 3);
    assert_eq!(walter.final_height(), 3);
    session_changes(&mut rx);
    walter.effects_tick();
    assert_eq!(session_changes(&mut rx), 1, "F passed: one refresh");
    walter.effects_tick();
    assert_eq!(session_changes(&mut rx), 0);
}

/// A stale button still gets an answer: a release with nothing to fire
/// refreshes the frontends.
#[test]
fn a_release_with_nothing_to_fire_still_refreshes() {
    let (mut walter, _) = walter_at_two();
    let mut rx = walter.subscribe_events();
    assert_eq!(released(&mut walter), 0);
    assert_eq!(session_changes(&mut rx), 1);
}

/// A delete final at F is the beat's, even before the beat ran: neither
/// listed nor released, the pieces stay for the beat.
#[test]
fn a_final_mirror_drop_is_neither_listed_nor_released() {
    let (mut walter, mut b) = walter_mirroring();
    walter.receive_block_from("petra", b.commit(files(40, "delete", "petra"), &["petra", "walter"]));
    report(&mut walter, &b, "petra", 11, 4);
    report(&mut walter, &b, "dora", 11, 4);
    assert_eq!(walter.final_height(), 4);
    assert!(waiting(&mut walter).is_empty());
    assert_eq!(released(&mut walter), 0);
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "left to the beat");
}

/// A release on an abandoned branch is refused and fires nothing.
#[test]
fn a_release_on_an_abandoned_branch_fires_no_file_effect() {
    let (mut walter, b) = walter_at_two();
    walter.files.share_paths.insert(S, std::path::PathBuf::from("/nonexistent/a.bin"));
    walter.receive_block_from("petra", b.seal(3, files(30, "delete", "walter"), &["petra", "walter"]));
    walter.chain.branch.file.abandoned =
        Some(molt_core::branch::BranchAbandoned { base_height: 1, by: vec!["petra".into()], height: 3 });
    assert!(matches!(walter.handle(molt_core::Command::ReleaseEffects), Err(molt_core::MoltError::Branch(_))));
    assert!(walter.files.share_paths.contains_key(&S));
}
