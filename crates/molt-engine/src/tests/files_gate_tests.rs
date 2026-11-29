// SPDX-License-Identifier: GPL-3.0-or-later
//! G3 of the effect gate (`docs/chain/effect_gate_plan.md` E-F, E-M):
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
    ChainChange::Applied {
        proposal_id: pid,
        surface: Surface::Files,
        payload: json!({
            "op": op, "id": S.to_string(), "by": by, "name": "a.bin", "kind": "BIN",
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
    wire(walter, seat, seq, WorkspaceEvent::ChainRequest { from_height: height + 1, known });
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

/// Orphan rule (a): a job no fold knows goes once its chat window ended.
#[test]
fn an_orphan_job_goes_once_its_chat_window_ended() {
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
    assert!(walter.final_height() < 2, "rule (a) needs no final head");
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&young.to_string()), "window open: kept");
    assert!(!walter.files.mirror.jobs.contains_key(&old.to_string()), "window ended: dropped");
}

/// Orphan rule (b): a job of unknown age goes only with F at the head and
/// no open Files card naming the share.
#[test]
fn an_orphan_job_of_unknown_age_goes_only_when_final_at_the_head_and_no_card_is_open() {
    let (mut walter, b) = walter_at_two();
    walter.files.mirror.jobs.insert(S.to_string(), a_job());
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "F below the head: kept");

    let ChainChange::Applied { payload, .. } = files(30, "persist", "petra") else {
        panic!("an applied change");
    };
    assert!(walter.receive_proposed(30, Surface::Files, payload, "petra"), "the card registers");
    report(&mut walter, &b, "petra", 10, 2);
    report(&mut walter, &b, "dora", 10, 2);
    assert_eq!(walter.final_height(), 2, "F at the head");
    walter.settle_gone_shares();
    assert!(walter.files.mirror.jobs.contains_key(&S.to_string()), "an open card: kept");

    walter.proposals.remove(&30);
    walter.settle_gone_shares();
    assert!(!walter.files.mirror.jobs.contains_key(&S.to_string()), "orphaned for good: dropped");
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
