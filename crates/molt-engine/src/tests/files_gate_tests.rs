// SPDX-License-Identifier: GPL-3.0-or-later
//! G3 of the effect gate (`docs/chain/effect_gate_plan.md` E-F, E-M):
//! forgetting a share path and dropping mirrored pieces wait for the
//! fold at the final height `F`.

use crate::chain::block_hash;
use crate::chain::test_support::*;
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

/// E-M keystone: a persist sealed above F starts no mirror, so a fork
/// that displaces it finds no piece to delete.
#[test]
fn a_persist_block_displaced_by_a_fork_never_deletes_a_mirrored_piece() {
    let (mut walter, b) = walter_at_two();
    let persist = b.seal(3, files(30, "persist", "petra"), &["petra", "walter"]);
    walter.receive_block_from("petra", persist.clone());
    assert!(walter.is_persistent_share(&S), "the current fold reads it persistent");
    let (now, at_final) = walter.settle_gone_shares();
    assert!(walter.mirror_candidate(&now, &at_final).is_none(), "not final: no fetch starts");

    walter.receive_block_from("dora", winner_over(&b, 3, &persist));
    assert!(!walter.is_persistent_share(&S), "the persist was displaced");
    let (now, at_final) = walter.settle_gone_shares();
    assert!(walter.mirror_candidate(&now, &at_final).is_none());
    assert!(walter.files.mirror.jobs.is_empty(), "nothing was ever fetched");
}

/// The other half: a persist that is final is mirrored.
#[test]
fn a_final_persist_is_a_mirror_candidate() {
    let (mut walter, _) = walter_mirroring();
    walter.files.mirror.jobs.clear();
    let (now, at_final) = walter.settle_gone_shares();
    assert_eq!(walter.mirror_candidate(&now, &at_final).map(|(id, _)| id), Some(S));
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
