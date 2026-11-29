// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent Uploads (`docs_archive/files/persistent_uploads.md`): a vote pins a
//! share for good, a second vote lets it expire again.

use super::support::*;
use crate::*;
use serde_json::json;

fn one_of_three() -> GroupConfig {
    GroupConfig {
        threshold: 1,
        self_cosign: false,
        ..GroupConfig::demo()
    }
}

async fn uploads(w: &WalletHandle) -> Vec<molt_core::UploadView> {
    match w.execute(Command::ReadUploads).await.expect("uploads") {
        Reply::Uploads { uploads } => uploads,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn propose(
    w: &WalletHandle,
    payload: serde_json::Value,
) -> Result<molt_core::ProposalId, MoltError> {
    match w
        .execute(Command::Propose {
            surface: Surface::Files,
            payload,
        })
        .await?
    {
        Reply::Proposed { id, .. } => Ok(id),
        other => panic!("unexpected: {other:?}"),
    }
}

/// The engine fills the file identity into the persist proposal, the
/// applied vote moves the share to the persistent table with no expiry,
/// and an unpersist vote moves it back with a fresh window.
#[test]
fn a_persist_vote_pins_the_share_and_an_unpersist_vote_restarts_its_clock() {
    rt().block_on(async {
        let tmp = tempfile::tempdir().expect("tmp");
        let w = spawn(one_of_three(), SessionView::default());
        let id = share_temp_file(&w, tmp.path(), "protokoll.pdf", b"minutes").await;
        let before = uploads(&w).await;
        assert_eq!(before.len(), 1);
        assert!(!before[0].persistent);
        assert!(before[0].expires_ts > 0);

        let pid = propose(&w, json!({"op": "persist", "id": id.to_string()}))
            .await
            .expect("a live share may be persisted");
        let pending = read_surface(&w, Surface::Files).await.pending;
        assert_eq!(pending.len(), 1);
        let payload = &pending[0].payload;
        assert_eq!(payload["name"], json!("protokoll.pdf"), "the engine filled the identity");
        assert_eq!(payload["size"], json!(7));
        assert_eq!(payload["by"], json!("me"));
        assert!(!payload["checksum"].as_str().unwrap_or("").is_empty());
        assert!(
            matches!(
                propose(&w, json!({"op": "persist", "id": id.to_string()})).await,
                Err(MoltError::BadPayload(_))
            ),
            "a second persist while one is pending is refused"
        );

        w.execute(Command::Approve { proposal: pid, note: None }).await.expect("approve");
        let after = uploads(&w).await;
        assert_eq!(after.len(), 1, "one share, one row");
        assert!(after[0].persistent, "the vote pinned it");
        assert_eq!(after[0].expires_ts, 0, "no deadline");
        assert_eq!(after[0].name, "protokoll.pdf");
        assert!(
            matches!(
                propose(&w, json!({"op": "persist", "id": id.to_string()})).await,
                Err(MoltError::BadPayload(_))
            ),
            "persisting a persistent share is refused"
        );

        let at = now_secs();
        let pid = propose(&w, json!({"op": "unpersist", "id": id.to_string(), "at": at}))
            .await
            .expect("a persistent share may be unpersisted");
        w.execute(Command::Approve { proposal: pid, note: None }).await.expect("approve");
        let back = uploads(&w).await;
        assert_eq!(back.len(), 1);
        assert!(!back[0].persistent);
        assert_eq!(
            back[0].expires_ts,
            at + 7 * 86_400,
            "the clock restarts at the unpersist stamp (default 7-day window)"
        );
        assert!(
            matches!(
                propose(&w, json!({"op": "unpersist", "id": id.to_string(), "at": at})).await,
                Err(MoltError::BadPayload(_))
            ),
            "unpersisting a temporary share is refused"
        );
    });
}

/// Refusals: an unknown id, a missing op, an unpersist stamp off the clock.
#[test]
fn files_proposals_are_validated_against_the_live_table() {
    rt().block_on(async {
        let w = spawn(one_of_three(), SessionView::default());
        let ghost = "cd".repeat(16);
        assert!(matches!(
            propose(&w, json!({"op": "persist", "id": ghost})).await,
            Err(MoltError::BadPayload(_))
        ));
        assert!(matches!(
            propose(&w, json!({"op": "unpersist", "id": ghost, "at": 1})).await,
            Err(MoltError::BadPayload(_))
        ));
        assert!(matches!(
            propose(&w, json!({"op": "note", "title": "x"})).await,
            Err(MoltError::BadPayload(_))
        ));
    });
}

/// A persisted share outlives the chat retention window: its message is
/// aged out of the chat read, the row still lists from the block's
/// identity, and the download gate lets it through.
#[test]
fn a_persisted_share_outlives_the_chat_window() {
    let mut st = plain_state();
    let id = molt_core::MessageId([5u8; 16]);
    let old = now_secs() - 30 * 86_400;
    let mut msg = molt_core::ChatMessage::text(id, "me", "a share", old);
    msg.file = Some(molt_core::FileMeta {
        name: "plan.pdf".to_string(),
        size: 9,
        kind: "PDF".to_string(),
        modified: 100,
        available: true,
        checksum: "ab".repeat(32),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    let env = st.make_env("me".to_string(), molt_core::WorkspaceEvent::Chat(msg));
    st.apply(&env);
    assert!(st.uploads_view().is_empty(), "aged out: not in the temporary table");

    st.applied.entry(Surface::Files).or_default().push((None, json!({
        "op": "persist", "id": id.to_string(), "name": "plan.pdf", "kind": "PDF",
        "size": 9, "checksum": "ab".repeat(32), "by": "me", "shared_ts": old
    })));
    let rows = st.uploads_view();
    assert_eq!(rows.len(), 1, "the block keeps it listed");
    assert!(rows[0].persistent);
    assert_eq!(rows[0].expires_ts, 0);
    assert_eq!(rows[0].name, "plan.pdf");
    assert!(!st.share_expired(&id), "no deadline for the download gate");

    // …and an unpersisted share expires at its own stamp, not the message's
    let at = now_secs() - 3 * 86_400;
    st.applied.entry(Surface::Files).or_default().push((None, json!({
        "op": "unpersist", "id": id.to_string(), "at": at
    })));
    let rows = st.uploads_view();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].persistent);
    assert_eq!(rows[0].expires_ts, at + 7 * 86_400);
    assert!(!st.share_expired(&id));
    // a stamp older than the window: gone from the table, refused at the gate
    st.applied.entry(Surface::Files).or_default().push((None, json!({
        "op": "unpersist", "id": id.to_string(), "at": old
    })));
    assert!(st.uploads_view().is_empty());
    assert!(st.share_expired(&id));
}

/// A checkpoint keeps only the latest op per share: a log holding just
/// the unpersist (with its identity) must still fold, and its stamp never
/// restarts the window before the share existed.
#[test]
fn an_unpersist_alone_folds_from_its_own_identity() {
    let mut st = plain_state();
    let id = molt_core::MessageId([6u8; 16]);
    let shared = now_secs() - 2 * 86_400;
    st.applied.entry(Surface::Files).or_default().push((None, json!({
        "op": "unpersist", "id": id.to_string(), "at": shared - 86_400,
        "name": "cut.pdf", "kind": "PDF", "size": 3, "checksum": "cd".repeat(32),
        "by": "me", "shared_ts": shared
    })));
    let rows = st.uploads_view();
    assert_eq!(rows.len(), 1, "the unpersist carries what the fold needs");
    assert!(!rows[0].persistent);
    assert_eq!(rows[0].name, "cut.pdf");
    assert_eq!(rows[0].expires_ts, shared + 7 * 86_400, "floored at the share's stamp");
}

/// The wire door: the shape every seat can check without state.
#[test]
fn files_payloads_are_validated_at_the_wire_door() {
    use crate::files_state::validate_files_payload;
    let id = "ef".repeat(16);
    let good = json!({"op": "persist", "id": id, "by": "me", "name": "a.txt", "size": 1});
    assert!(validate_files_payload(&good).is_ok());
    let unpersist = json!({"op": "unpersist", "id": id, "by": "me", "name": "a.txt", "size": 1, "at": 5});
    assert!(validate_files_payload(&unpersist).is_ok());
    for bad in [
        json!({"op": "note", "id": id, "by": "me", "name": "a", "size": 1}),
        json!({"op": "persist", "id": "nope", "by": "me", "name": "a", "size": 1}),
        json!({"op": "persist", "id": id, "by": "me", "name": "a"}),
        json!({"op": "persist", "id": id, "by": "", "name": "a", "size": 1}),
        json!({"op": "unpersist", "id": id, "by": "me", "name": "a", "size": 1}),
    ] {
        assert!(validate_files_payload(&bad).is_err(), "{bad}");
    }
}

/// The approve door: a proposal that arrived over the wire naming a
/// different file than this seat has under that id gets no signature.
#[test]
fn an_approve_refuses_a_files_vote_that_names_a_different_file() {
    let mut st = plain_state();
    let id = molt_core::MessageId([7u8; 16]);
    let mut msg = molt_core::ChatMessage::text(id, "peer-1", "a share", now_secs());
    msg.file = Some(molt_core::FileMeta {
        name: "real.pdf".to_string(),
        size: 9,
        kind: "PDF".to_string(),
        modified: 100,
        available: true,
        checksum: "ab".repeat(32),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    let env = st.make_env("peer-1".to_string(), molt_core::WorkspaceEvent::Chat(msg));
    st.apply(&env);
    let forged = json!({
        "op": "persist", "id": id.to_string(), "by": "peer-1", "name": "real.pdf",
        "kind": "PDF", "size": 9, "checksum": "ff".repeat(32), "shared_ts": env.ts
    });
    assert!(
        matches!(st.check_files_vote(&forged), Err(MoltError::BadPayload(_))),
        "a foreign checksum is refused"
    );
    let honest = json!({
        "op": "persist", "id": id.to_string(), "by": "peer-1", "name": "real.pdf",
        "kind": "PDF", "size": 9, "checksum": "ab".repeat(32), "shared_ts": env.ts
    });
    assert!(st.check_files_vote(&honest).is_ok(), "the matching identity passes");
}

/// A pinned share is the republic's: its sharer can neither remove the
/// file nor tombstone the message until an unpersist vote frees it.
#[test]
fn a_persistent_share_cannot_be_removed_or_deleted_by_its_sharer() {
    rt().block_on(async {
        let tmp = tempfile::tempdir().expect("tmp");
        let w = spawn(one_of_three(), SessionView::default());
        let id = share_temp_file(&w, tmp.path(), "pinned.txt", b"keep").await;
        let pid = propose(&w, json!({"op": "persist", "id": id.to_string()}))
            .await
            .expect("persist");
        w.execute(Command::Approve { proposal: pid, note: None }).await.expect("approve");
        assert!(matches!(
            w.execute(Command::RemoveFile { id }).await,
            Err(MoltError::BadPayload(_))
        ));
        assert!(matches!(
            w.execute(Command::DeleteChat { id }).await,
            Err(MoltError::BadPayload(_))
        ));
        assert!(uploads(&w).await[0].persistent, "still listed as persistent");
    });
}

/// The persist block copies the series-v2 material with the identity
/// (members ratify the key and root along with the file), and a legacy
/// payload without it still validates.
#[test]
fn the_persist_payload_carries_the_series_material() {
    rt().block_on(async {
        let tmp = tempfile::tempdir().expect("tmp");
        let w = spawn(one_of_three(), SessionView::default());
        let id = share_temp_file(&w, tmp.path(), "v2.bin", b"pinned bytes").await;
        propose(&w, json!({"op": "persist", "id": id.to_string()}))
            .await
            .expect("persist");
        let pending = read_surface(&w, Surface::Files).await.pending;
        let p = &pending[0].payload;
        assert_eq!(p["pieces"], json!(1));
        assert_eq!(p["root"].as_str().map(str::len), Some(64));
        assert_eq!(p["key_b64"].as_str().map(str::len), Some(44));
        let legacy = json!({"op": "persist", "id": "ab".repeat(16), "by": "me", "name": "old", "size": 3});
        assert!(crate::files_state::validate_files_payload(&legacy).is_ok());
    });
}

/// `file_cap_bytes`: absent = no cap, 0 = sharing off, n = a cap.
#[test]
fn the_file_cap_reads_absent_as_no_cap() {
    use crate::net::files::FileCap;
    let mut st = plain_state();
    st.session.settings.file_cap_bytes = None;
    assert_eq!(st.effective_file_cap(), FileCap::Unlimited);
    st.session.settings.file_cap_bytes = Some(0);
    assert_eq!(st.effective_file_cap(), FileCap::Off);
    st.session.settings.file_cap_bytes = Some(9);
    assert_eq!(st.effective_file_cap(), FileCap::Limit(9));
}

/// The approve gate wants the series material THIS seat has: an older
/// build's persist for a v2 share is refused (it would pin the share
/// without its key), a legacy share needs none, and a claim inventing
/// material for a legacy share is a different file.
#[test]
fn the_approve_gate_requires_the_series_material_this_seat_has() {
    let mut st = plain_state();
    let key_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode([9u8; 32])
    };
    let share = |id: molt_core::MessageId, name: &str, material: bool| {
        let mut msg = molt_core::ChatMessage::text(id, "peer-1", "a share", now_secs());
        msg.file = Some(molt_core::FileMeta {
            name: name.to_string(),
            size: 9,
            kind: "PDF".to_string(),
            modified: 100,
            available: true,
            checksum: "ab".repeat(32),
            key_b64: if material { key_b64.clone() } else { String::new() },
            pieces: u32::from(material),
            root: if material { "cd".repeat(32) } else { String::new() },
        });
        msg
    };
    let v2 = molt_core::MessageId([8u8; 16]);
    let env = st.make_env("peer-1".to_string(), molt_core::WorkspaceEvent::Chat(share(v2, "v2.pdf", true)));
    st.apply(&env);
    let legacy = molt_core::MessageId([9u8; 16]);
    let env_legacy =
        st.make_env("peer-1".to_string(), molt_core::WorkspaceEvent::Chat(share(legacy, "v1.pdf", false)));
    st.apply(&env_legacy);

    let old_build = json!({
        "op": "persist", "id": v2.to_string(), "by": "peer-1", "name": "v2.pdf",
        "kind": "PDF", "size": 9, "checksum": "ab".repeat(32), "shared_ts": env.ts
    });
    match st.check_files_vote(&old_build) {
        Err(MoltError::BadPayload(m)) => assert!(m.contains("lacks the series material"), "{m}"),
        other => panic!("an old build's persist for a v2 share must be refused: {other:?}"),
    }
    let current = json!({
        "op": "persist", "id": v2.to_string(), "by": "peer-1", "name": "v2.pdf",
        "kind": "PDF", "size": 9, "checksum": "ab".repeat(32), "shared_ts": env.ts,
        "key_b64": key_b64, "pieces": 1, "root": "cd".repeat(32)
    });
    assert!(st.check_files_vote(&current).is_ok(), "the full identity passes");
    let legacy_claim = json!({
        "op": "persist", "id": legacy.to_string(), "by": "peer-1", "name": "v1.pdf",
        "kind": "PDF", "size": 9, "checksum": "ab".repeat(32), "shared_ts": env_legacy.ts
    });
    assert!(st.check_files_vote(&legacy_claim).is_ok(), "a legacy share needs no material");
    let invented = json!({
        "op": "persist", "id": legacy.to_string(), "by": "peer-1", "name": "v1.pdf",
        "kind": "PDF", "size": 9, "checksum": "ab".repeat(32), "shared_ts": env_legacy.ts,
        "key_b64": key_b64, "pieces": 1, "root": "cd".repeat(32)
    });
    assert!(
        matches!(st.check_files_vote(&invented), Err(MoltError::BadPayload(_))),
        "material invented for a legacy share is a different file"
    );
}

/// The wire door checks the series material's shape when a payload
/// carries any of it: key length, root hex, the piece count vs the size.
#[test]
fn files_payloads_check_the_series_material_shape() {
    use crate::files_state::validate_files_payload;
    let id = "ef".repeat(16);
    let key = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode([1u8; 32])
    };
    let base = |extra: serde_json::Value| {
        let mut v = json!({"op": "persist", "id": id, "by": "me", "name": "a.bin", "size": 44_001});
        for (k, val) in extra.as_object().expect("object") {
            v[k] = val.clone();
        }
        v
    };
    assert!(validate_files_payload(&base(json!({}))).is_ok(), "legacy: no material");
    assert!(validate_files_payload(&base(json!({"key_b64": key, "pieces": 2, "root": "ab".repeat(32)}))).is_ok());
    for bad in [
        json!({"key_b64": "c2hvcnQ=", "pieces": 2, "root": "ab".repeat(32)}),
        json!({"key_b64": key, "pieces": 2, "root": "zz".repeat(32)}),
        json!({"key_b64": key, "pieces": 1, "root": "ab".repeat(32)}),
        json!({"root": "ab".repeat(32)}),
    ] {
        assert!(validate_files_payload(&base(bad.clone())).is_err(), "{bad}");
    }
}

/// A legacy (v1) fetch is bounded by the configured cap, with sharing
/// off by the old 4 MiB default, else by the 1 GiB floor - "no cap" is
/// never stricter than a raised cap was.
#[test]
fn the_v1_fetch_bound_follows_the_cap() {
    use crate::net::files::{v1_fetch_bound, FileCap};
    assert_eq!(v1_fetch_bound(FileCap::Limit(50 * 1024 * 1024)), 50 * 1024 * 1024);
    assert_eq!(v1_fetch_bound(FileCap::Unlimited), 1024 * 1024 * 1024);
    assert_eq!(v1_fetch_bound(FileCap::Off), 4 * 1024 * 1024, "off: the old default bound");
}

/// A block from a build that predates the series material never strips
/// what an earlier block pinned: the fold keeps key, pieces and root
/// through a material-less persist or unpersist.
#[test]
fn the_fold_keeps_the_series_material_through_a_material_less_block() {
    use crate::files_state::FileState;
    let mut st = plain_state();
    let id = molt_core::MessageId([8u8; 16]);
    let key = base64_key();
    let with = json!({
        "op": "persist", "id": id.to_string(), "by": "me", "name": "v2.bin", "kind": "BIN",
        "size": 5, "checksum": "ab".repeat(32), "shared_ts": 1_700_000_000,
        "key_b64": key, "pieces": 1, "root": "cd".repeat(32)
    });
    let mut without = with.clone();
    for k in ["key_b64", "pieces", "root"] {
        without.as_object_mut().expect("object").remove(k);
    }
    let mut unpersist = without.clone();
    unpersist["op"] = json!("unpersist");
    unpersist["at"] = json!(1_700_000_100u64);
    let files = st.applied.entry(Surface::Files).or_default();
    files.push((None, with));
    files.push((None, unpersist));
    files.push((None, without));
    let states = st.files_state();
    let Some(FileState::Persistent(meta)) = states.get(&id) else {
        panic!("the last persist wins");
    };
    assert_eq!(meta.key_b64, key, "the material of the first block survives");
    assert_eq!(meta.pieces, 1);
    assert_eq!(meta.root, "cd".repeat(32));
}

/// A stale persist vote without the series material (an older build's,
/// refused at every current approve door) does not block a current
/// build from proposing the same share; a vote WITH material still does.
#[test]
fn a_material_less_open_vote_does_not_block_a_current_re_propose() {
    let mut st = plain_state();
    let id = molt_core::MessageId([9u8; 16]);
    let mut msg = molt_core::ChatMessage::text(id, "peer-1", "a share", now_secs());
    msg.file = Some(molt_core::FileMeta {
        name: "v2.bin".to_string(),
        size: 5,
        kind: "BIN".to_string(),
        modified: 100,
        available: true,
        checksum: "ab".repeat(32),
        key_b64: base64_key(),
        pieces: 1,
        root: "cd".repeat(32),
    });
    let env = st.make_env("peer-1".to_string(), molt_core::WorkspaceEvent::Chat(msg));
    st.apply(&env);
    let stale = molt_core::ProposalRecord::new(Surface::Files, json!({
            "op": "persist", "id": id.to_string(), "by": "peer-1", "name": "v2.bin",
            "kind": "BIN", "size": 5, "checksum": "ab".repeat(32), "shared_ts": env.ts
        }), "peer-2".to_string());
    st.proposals.insert(1, stale);
    let mut payload = json!({"op": "persist", "id": id.to_string()});
    st.prepare_files_proposal(&mut payload)
        .expect("a current build proposes past the stale vote");
    assert_eq!(payload["key_b64"], json!(base64_key()));
    // …but an open vote that carries the material blocks a second one
    let mut current = st.proposals.get(&1).expect("stale").clone();
    current.payload = payload.clone();
    st.proposals.insert(2, current);
    let mut again = json!({"op": "persist", "id": id.to_string()});
    assert!(
        matches!(st.prepare_files_proposal(&mut again), Err(MoltError::BadPayload(_))),
        "a real open vote still blocks"
    );
}

fn base64_key() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode([3u8; 32])
}

/// A member's status arrives in pages: nothing replaces the stored copy
/// until every page of the generation landed, a newer generation drops a
/// half-collected one, and a single page replaces at once.
#[test]
fn a_paged_mirror_status_replaces_the_copy_only_when_complete() {
    let mut st = plain_state();
    let peer = st.roster().into_iter().find(|m| *m != st.member()).expect("a peer in the roster");
    let hold = |n: u8| molt_core::MirrorHold { id: molt_core::MessageId([n; 16]), held: 2, of: 2 };
    st.cmd_net_mirror_status(&peer, vec![hold(1)], 10, 0, 2).expect("page 0");
    assert!(!st.files.mirror.status.contains_key(&peer), "half a generation is nothing");
    // a newer generation restarts the collection
    st.cmd_net_mirror_status(&peer, vec![hold(3)], 11, 1, 2).expect("page 1 of gen 11");
    st.cmd_net_mirror_status(&peer, vec![hold(1)], 10, 1, 2).expect("a straggler of gen 10");
    // a straggler with ANOTHER page count must not reset the newer generation
    st.cmd_net_mirror_status(&peer, vec![hold(1)], 10, 2, 3).expect("a straggler of gen 10, 3 pages");
    assert!(!st.files.mirror.status.contains_key(&peer), "the stragglers complete nothing");
    assert_eq!(st.files.mirror_pages.get(&peer).map(|e| (e.0, e.1)), Some((11, 2)), "gen 11 kept");
    st.cmd_net_mirror_status(&peer, vec![hold(2)], 11, 0, 2).expect("page 0 of gen 11");
    let got: Vec<u8> = st.files.mirror.status.get(&peer).expect("complete").iter().map(|h| h.id.0[0]).collect();
    assert_eq!(got, vec![2, 3], "the pages in page order");
    st.cmd_net_mirror_status(&peer, vec![hold(9)], 12, 0, 1).expect("one page");
    let got: Vec<u8> = st.files.mirror.status.get(&peer).expect("replaced").iter().map(|h| h.id.0[0]).collect();
    assert_eq!(got, vec![9]);
    assert!(st.files.mirror_pages.is_empty());
}

/// A persisted share pinned by a block, shared by `by`.
fn persisted(st: &mut State, n: u8, by: &str) -> molt_core::MessageId {
    let id = molt_core::MessageId([n; 16]);
    let payload = json!({
        "op": "persist", "id": id.to_string(), "by": by, "name": "a.bin", "kind": "BIN",
        "size": 5, "checksum": "ab".repeat(32), "shared_ts": now_secs(),
        "key_b64": base64_key(), "pieces": 1, "root": "cd".repeat(32)
    });
    st.applied.entry(Surface::Files).or_default().push((None, payload));
    id
}

fn whole(id: molt_core::MessageId) -> molt_core::MirrorHold {
    molt_core::MirrorHold { id, held: 1, of: 1 }
}

/// Gap 24: a persisted share one seat alone holds names that seat; a
/// second holder clears it.
#[test]
fn a_persisted_share_with_one_holder_names_it() {
    let mut st = plain_state();
    let peers: Vec<MemberId> = st.roster().into_iter().filter(|m| *m != st.member()).collect();
    let (a, b) = (peers[0].clone(), peers[1].clone());
    let id = persisted(&mut st, 21, &a);
    let row = |st: &State| st.uploads_view().into_iter().find(|u| u.id == id).expect("the row");
    assert_eq!((row(&st).mirrors, row(&st).only_on.as_str()), (0, ""), "no holder known");
    st.cmd_net_mirror_status(&a, vec![whole(id)], 1, 0, 1).expect("status");
    assert_eq!((row(&st).mirrors, row(&st).only_on.clone()), (1, a.clone()));
    st.cmd_net_mirror_status(&b, vec![whole(id)], 1, 0, 1).expect("status");
    assert_eq!((row(&st).mirrors, row(&st).only_on.as_str()), (2, ""));
}

/// Gap 24: the holder that drops a persisted share it alone held is
/// reported (a restored seat's new device holds nothing); a share another
/// seat still holds is not.
#[test]
fn a_sole_holder_dropping_a_persisted_share_is_reported() {
    let mut st = plain_state();
    let peers: Vec<MemberId> = st.roster().into_iter().filter(|m| *m != st.member()).collect();
    let (a, b) = (peers[0].clone(), peers[1].clone());
    let alone = persisted(&mut st, 22, &a);
    let backed = persisted(&mut st, 23, &a);
    st.cmd_net_mirror_status(&a, vec![whole(alone), whole(backed)], 1, 0, 1).expect("status");
    st.cmd_net_mirror_status(&b, vec![whole(backed)], 1, 0, 1).expect("status");
    assert_eq!(st.sole_holds_dropped(&a, &[]), vec![alone]);
    assert!(st.sole_holds_dropped(&a, &[whole(alone)]).is_empty(), "still held");
    assert!(st.sole_holds_dropped(&b, &[]).is_empty(), "a still holds it");
}

#[derive(Clone, Default)]
struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn captured<T>(f: impl FnOnce() -> T) -> (T, String) {
    let cap = Captured::default();
    let sink = cap.clone();
    let subscriber = tracing_subscriber::fmt().with_writer(move || sink.clone()).finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8(cap.0.lock().expect("lock").clone()).expect("utf8");
    (out, text)
}

/// Gap 24 review: the replacing status itself raises the WARN - the drop
/// is judged against the status it replaces.
#[test]
fn a_replacing_status_that_drops_the_only_hold_warns() {
    let mut st = plain_state();
    let a = st.roster().into_iter().find(|m| *m != st.member()).expect("a peer");
    let id = persisted(&mut st, 24, &a);
    st.cmd_net_mirror_status(&a, vec![whole(id)], 1, 0, 1).expect("status");
    let (_, log) = captured(|| st.cmd_net_mirror_status(&a, Vec::new(), 2, 0, 1).expect("empty status"));
    assert!(log.contains("persisted share lost its only holder"), "{log}");
    assert!(log.contains(&id.to_string()), "{log}");
}

/// Gap 24: an open restore card counts the persisted shares its seat
/// alone holds; a second holder, another seat or another card reads 0.
#[test]
fn a_restore_card_counts_the_shares_only_its_seat_holds() {
    let mut st = plain_state();
    let peers: Vec<MemberId> = st.roster().into_iter().filter(|m| *m != st.member()).collect();
    let (a, b) = (peers[0].clone(), peers[1].clone());
    let one = persisted(&mut st, 31, &a);
    let two = persisted(&mut st, 32, &a);
    st.cmd_net_mirror_status(&a, vec![whole(one), whole(two)], 1, 0, 1).expect("status");
    let card = |st: &mut State, id: u64, op: &str, member: &str| {
        let rec = ProposalRecord::new(Surface::Organization, json!({ "op": op, "member": member }), b.clone());
        st.proposals.insert(id, rec.clone());
        st.view(id, &rec).sole_files
    };
    assert_eq!(card(&mut st, 901, "restore_member", &a), 2, "both only on a");
    assert_eq!(card(&mut st, 902, "restore_member", &b), 0, "b holds nothing alone");
    assert_eq!(card(&mut st, 903, "add_member", &a), 0, "not a restore");
    assert_eq!(card(&mut st, 904, "set_name", &a), 0, "not a membership card");
    st.cmd_net_mirror_status(&b, vec![whole(one)], 1, 0, 1).expect("status");
    assert_eq!(card(&mut st, 905, "restore_member", &a), 1, "one has a second holder now");
    let (_, log) = captured(|| st.note_restore_card(905, &a));
    assert!(log.contains("restore_card") && log.contains("905") && log.contains(&a) && log.contains("sole_files"), "{log}");
    let (_, quiet) = captured(|| st.note_restore_card(902, &b));
    assert!(quiet.is_empty(), "nothing to say: {quiet}");
}

/// A decided restore card carries no count.
#[test]
fn a_decided_restore_card_counts_nothing() {
    let mut st = plain_state();
    let a = st.roster().into_iter().find(|m| *m != st.member()).expect("a peer");
    let id = persisted(&mut st, 33, &a);
    st.cmd_net_mirror_status(&a, vec![whole(id)], 1, 0, 1).expect("status");
    let mut rec = ProposalRecord::new(Surface::Organization, json!({ "op": "restore_member", "member": a }), a.clone());
    rec.settle_applied();
    assert_eq!(st.view(906, &rec).sole_files, 0);
}

/// A share a vote moved back to temporary is not counted, even with one
/// holder.
#[test]
fn an_unpersisted_share_on_one_seat_counts_nothing() {
    let mut st = plain_state();
    let a = st.roster().into_iter().find(|m| *m != st.member()).expect("a peer");
    let kept = persisted(&mut st, 34, &a);
    let id = persisted(&mut st, 35, &a);
    st.applied.entry(Surface::Files).or_default().push((None, json!({
        "op": "unpersist", "id": id.to_string(), "at": now_secs(), "name": "a.bin", "kind": "BIN",
        "size": 5, "checksum": "ab".repeat(32), "by": a, "shared_ts": now_secs()
    })));
    st.cmd_net_mirror_status(&a, vec![whole(kept), whole(id)], 1, 0, 1).expect("status");
    assert_eq!(st.sole_files_of(&a), 1, "only the persistent one");
}

/// The restore card's WARN fires where cards register: once on the
/// proposer, once on a receiver, not again for a repeated gossip.
#[test]
fn a_registered_restore_card_logs_once() {
    use crate::chain::test_support::{chain_signer, Builder};
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let seat = |name: &str| {
        let mut st = chain_signer(name, &b, b.blocks.clone());
        let id = persisted(&mut st, 36, "walter");
        st.cmd_net_mirror_status(&"walter".to_string(), vec![whole(id)], 1, 0, 1).expect("status");
        st
    };
    let count = |log: &str| log.matches("restore_card").count();
    let mut petra = seat("petra");
    let (_, log) = captured(|| {
        petra.propose_membership(molt_core::MembershipOp::Restored, "walter", &b.pk("walter"), None, Vec::new(), None)
    });
    assert_eq!(count(&log), 1, "the proposer: {log}");
    assert!(log.contains("sole_files"), "{log}");
    let mut dora = seat("dora");
    let receive = |st: &mut State| {
        captured(|| {
            st.receive_membership_proposal(41, molt_core::MembershipOp::Restored, "walter", &b.pk("walter"), None, Vec::new(), None);
        })
        .1
    };
    assert_eq!(count(&receive(&mut dora)), 1, "a receiver");
    assert_eq!(count(&receive(&mut dora)), 0, "a repeat says nothing");
    let (_, joined) = captured(|| {
        dora.receive_membership_proposal(42, molt_core::MembershipOp::Joined, "walter", &b.pk("walter"), None, Vec::new(), None);
    });
    assert_eq!(count(&joined), 0, "not a restore");
}

/// Gap 24 review: a temporary share with one holder names nobody.
#[test]
fn a_temporary_share_with_one_holder_names_nobody() {
    let mut st = plain_state();
    let a = st.roster().into_iter().find(|m| *m != st.member()).expect("a peer");
    let id = molt_core::MessageId([25u8; 16]);
    let mut msg = molt_core::ChatMessage::text(id, &a, "a share", now_secs());
    msg.file = Some(molt_core::FileMeta {
        name: "t.bin".to_string(),
        size: 5,
        kind: "BIN".to_string(),
        modified: 100,
        available: true,
        checksum: "ab".repeat(32),
        key_b64: base64_key(),
        pieces: 1,
        root: "cd".repeat(32),
    });
    let env = st.make_env(a.clone(), molt_core::WorkspaceEvent::Chat(msg));
    st.apply(&env);
    st.cmd_net_mirror_status(&a, vec![whole(id)], 1, 0, 1).expect("status");
    let row = st.uploads_view().into_iter().find(|u| u.id == id).expect("the row");
    assert_eq!((row.persistent, row.mirrors, row.only_on.as_str()), (false, 1, ""));
}

/// Gap 24 review: a hold reported by a seat that left the roster counts
/// for nothing (the stored statuses are never pruned).
#[test]
fn a_holder_outside_the_roster_is_no_holder() {
    let mut st = plain_state();
    let a = st.roster().into_iter().find(|m| *m != st.member()).expect("a peer");
    let id = persisted(&mut st, 26, &a);
    st.files.mirror.status.insert("gone".to_string(), vec![whole(id)]);
    assert!(!st.mirror_holders().contains_key(&id), "{:?}", st.mirror_holders());
    let row = st.uploads_view().into_iter().find(|u| u.id == id).expect("the row");
    assert_eq!((row.mirrors, row.only_on.as_str()), (0, ""));
}

/// Gap 24 review: the first gossip tick of a runtime sends the status
/// although this seat holds nothing; an unchanged empty one stays quiet.
#[test]
fn the_first_tick_sends_an_empty_status() {
    use crate::net::mirror::{GOSSIP_UP, STATUS_SENDS};
    let mut st = plain_state();
    assert!(st.own_mirror_holds().is_empty());
    GOSSIP_UP.with(|c| c.set(true));
    STATUS_SENDS.with(|c| c.set(0));
    st.mirror_gossip_tick(now_secs());
    let first = STATUS_SENDS.with(std::cell::Cell::get);
    st.files.mirror_status_sent = now_secs();
    st.mirror_gossip_tick(now_secs() + 3_600);
    let later = STATUS_SENDS.with(std::cell::Cell::get);
    GOSSIP_UP.with(|c| c.set(false));
    assert_eq!((first, later), (1, 1));
}

/// Gap 24 review: a seat holding nothing still answers `MirrorWho`, so a
/// starting peer replaces a stale claim even if the first empty status
/// was lost.
#[test]
fn a_seat_holding_nothing_answers_a_mirror_who() {
    let mut st = plain_state();
    let a = st.roster().into_iter().find(|m| *m != st.member()).expect("a peer");
    assert!(st.own_mirror_holds().is_empty());
    st.cmd_net_mirror_who(&a).expect("who");
    assert_ne!(st.files.mirror_who_answered, 0, "answered");
}

/// A mirror job still fetching is not a holder - not even in this seat's
/// own view (the field showed a seat listing itself at 0 of 3).
#[test]
fn a_running_mirror_job_does_not_count_this_seat_as_a_holder() {
    let mut st = plain_state();
    let id = molt_core::MessageId([8u8; 16]);
    st.files.mirror.jobs.insert(
        id.to_string(),
        molt_core::MirrorJob {
            count: 3,
            size: 100_000,
            root: String::new(),
            key: vec![0; 32],
            started_at: 1,
            held: Vec::new(),
            complete: false,
            bytes: 0,
        },
    );
    st.files.mirror_progress.insert(id, 1);
    assert!(!st.mirror_holders().contains_key(&id), "1 of 3 is no holder");
    if let Some(job) = st.files.mirror.jobs.get_mut(&id.to_string()) {
        job.complete = true;
    }
    assert_eq!(st.mirror_holders().get(&id).cloned(), Some(vec![st.member()]));
}

/// A 1-of-1 state whose own approve applies at once: the delete's
/// engine-internal effects (the share path, the download gate) are
/// reachable here, unlike behind the actor handle.
fn solo_state() -> State {
    let (ev_tx, _keep) = tokio::sync::broadcast::channel::<Event>(8);
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::channel::<Envelope>(8);
    State::new(
        GroupConfig {
            threshold: 1,
            self_cosign: false,
            ..GroupConfig::demo()
        },
        SessionView::default(),
        ev_tx,
        cmd_tx,
        None,
        false,
        None,
    )
}

/// An own live share with its source path on disk.
fn own_share(st: &mut State, dir: &std::path::Path, name: &str) -> molt_core::MessageId {
    let path = dir.join(name);
    std::fs::write(&path, b"minutes").expect("write the shared file");
    let id = molt_core::MessageId([4u8; 16]);
    let mut msg = molt_core::ChatMessage::text(id, "me", "a share", now_secs());
    msg.file = Some(molt_core::FileMeta {
        name: name.to_string(),
        size: 7,
        kind: "PDF".to_string(),
        modified: 100,
        available: true,
        checksum: "ab".repeat(32),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    let env = st.make_env("me".to_string(), molt_core::WorkspaceEvent::Chat(msg));
    st.apply(&env);
    st.files.share_paths.insert(id, path);
    id
}

/// The delete vote (`delete_upload.md` D1): the engine fills the identity,
/// the applied block empties both tables, the chat row reads unavailable
/// and a later persist is refused.
#[test]
fn a_delete_vote_removes_a_temporary_share_for_good() {
    rt().block_on(async {
        let tmp = tempfile::tempdir().expect("tmp");
        let w = spawn(one_of_three(), SessionView::default());
        let id = share_temp_file(&w, tmp.path(), "protokoll.pdf", b"minutes").await;

        let pid = propose(&w, json!({"op": "delete", "id": id.to_string()}))
            .await
            .expect("a live temporary share may be deleted");
        let pending = read_surface(&w, Surface::Files).await.pending;
        let payload = &pending[0].payload;
        assert_eq!(payload["name"], json!("protokoll.pdf"), "the engine filled the identity");
        assert_eq!(payload["size"], json!(7));
        assert_eq!(payload["by"], json!("me"));
        assert!(payload.get("at").is_none(), "a delete carries no stamp");
        assert!(
            matches!(
                propose(&w, json!({"op": "delete", "id": id.to_string()})).await,
                Err(MoltError::BadPayload(_))
            ),
            "a second delete while one is open is refused"
        );
        assert!(
            matches!(
                propose(&w, json!({"op": "persist", "id": id.to_string()})).await,
                Err(MoltError::BadPayload(_))
            ),
            "a persist while a delete is open is refused"
        );

        w.execute(Command::Approve { proposal: pid, note: None }).await.expect("approve");
        assert!(uploads(&w).await.is_empty(), "gone from both tables");
        assert!(
            matches!(
                w.execute(Command::DownloadFile { id, dest: None }).await,
                Err(MoltError::FileDeleted(_))
            ),
            "the download gate says deleted, not aged out"
        );
        let chat = read_surface(&w, Surface::Chat).await.applied;
        let row = chat
            .iter()
            .find(|v| msg_id(v) == id)
            .expect("the carrying message is still in the log");
        assert_eq!(row["file"]["available"], json!(false), "the chat row reads unavailable");
        assert!(
            matches!(
                propose(&w, json!({"op": "persist", "id": id.to_string()})).await,
                Err(MoltError::BadPayload(_))
            ),
            "a deleted share cannot be persisted afterwards"
        );
    });
}

/// The propose door: a persistent share must be unpersisted first, and an
/// unknown id names nothing to delete.
#[test]
fn a_delete_is_refused_for_a_persistent_share_and_an_unknown_id() {
    rt().block_on(async {
        let tmp = tempfile::tempdir().expect("tmp");
        let w = spawn(one_of_three(), SessionView::default());
        let id = share_temp_file(&w, tmp.path(), "pinned.pdf", b"minutes").await;
        let pid = propose(&w, json!({"op": "persist", "id": id.to_string()}))
            .await
            .expect("persist");
        w.execute(Command::Approve { proposal: pid, note: None }).await.expect("approve");
        match propose(&w, json!({"op": "delete", "id": id.to_string()})).await {
            Err(MoltError::BadPayload(m)) => assert!(m.contains("unpersist first"), "{m}"),
            other => panic!("a persistent share must not be deletable: {other:?}"),
        }
        assert!(matches!(
            propose(&w, json!({"op": "delete", "id": "cd".repeat(16)})).await,
            Err(MoltError::BadPayload(_))
        ));
    });
}

/// Cleanup is the point: a share the sharer already withdrew still lists
/// as temporary, and the vote takes it off the table.
#[test]
fn an_unavailable_share_can_still_be_deleted() {
    rt().block_on(async {
        let tmp = tempfile::tempdir().expect("tmp");
        let w = spawn(one_of_three(), SessionView::default());
        let id = share_temp_file(&w, tmp.path(), "withdrawn.pdf", b"minutes").await;
        w.execute(Command::RemoveFile { id }).await.expect("the sharer withdraws it");
        let rows = uploads(&w).await;
        assert_eq!(rows.len(), 1, "the row stays, unavailable");
        assert!(!rows[0].available);
        let pid = propose(&w, json!({"op": "delete", "id": id.to_string()}))
            .await
            .expect("an unavailable share is deletable");
        w.execute(Command::Approve { proposal: pid, note: None }).await.expect("approve");
        assert!(uploads(&w).await.is_empty());
    });
}

/// The applied delete makes the sharer forget its source path at once,
/// and every gate reads the share as gone.
#[test]
fn a_delete_block_makes_the_sharer_forget_its_share_path() {
    let tmp = tempfile::tempdir().expect("tmp");
    let mut st = solo_state();
    let id = own_share(&mut st, tmp.path(), "minutes.pdf");
    let pid = match st.cmd_propose(Surface::Files, json!({"op": "delete", "id": id.to_string()})) {
        Ok(Reply::Proposed { id, .. }) => id,
        other => panic!("the delete proposal is accepted: {other:?}"),
    };
    st.cmd_approve(pid, None).expect("approve");
    assert!(!st.files.share_paths.contains_key(&id), "the sharer stopped serving it");
    assert!(st.uploads_view().is_empty());
    assert!(st.share_expired(&id), "the serve path and the sweep read it as gone");
    assert!(matches!(st.cmd_download_file(id, None), Err(MoltError::FileDeleted(_))));
}

/// The approve door: the matching identity passes, a persistent share is
/// refused, and availability is not required.
#[test]
fn the_approve_door_takes_a_matching_delete_and_refuses_a_persistent_share() {
    let mut st = plain_state();
    let id = molt_core::MessageId([7u8; 16]);
    let mut msg = molt_core::ChatMessage::text(id, "peer-1", "a share", now_secs());
    msg.file = Some(molt_core::FileMeta {
        name: "real.pdf".to_string(),
        size: 9,
        kind: "PDF".to_string(),
        modified: 100,
        available: false,
        checksum: "ab".repeat(32),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    let env = st.make_env("peer-1".to_string(), molt_core::WorkspaceEvent::Chat(msg));
    st.apply(&env);
    let vote = |checksum: String| {
        json!({
            "op": "delete", "id": id.to_string(), "by": "peer-1", "name": "real.pdf",
            "kind": "PDF", "size": 9, "checksum": checksum, "shared_ts": env.ts
        })
    };
    assert!(st.check_files_vote(&vote("ab".repeat(32))).is_ok(), "unavailable is deletable");
    assert!(
        matches!(st.check_files_vote(&vote("ff".repeat(32))), Err(MoltError::BadPayload(_))),
        "a foreign identity gets no signature"
    );
    st.applied.entry(Surface::Files).or_default().push((None, json!({
        "op": "persist", "id": id.to_string(), "name": "real.pdf", "kind": "PDF",
        "size": 9, "checksum": "ab".repeat(32), "by": "peer-1", "shared_ts": env.ts
    })));
    match st.check_files_vote(&vote("ab".repeat(32))) {
        Err(MoltError::BadPayload(m)) => assert!(m.contains("unpersist first"), "{m}"),
        other => panic!("a persistent share must not be deletable: {other:?}"),
    }
}

/// The mirror sweep drops a deleted share's job: `gone` reads the fold,
/// so no seat keeps mirroring what the vote removed.
#[test]
fn the_mirror_sweep_drops_a_deleted_job() {
    let mut st = plain_state();
    let id = molt_core::MessageId([2u8; 16]);
    let block = |op: &str| json!({
        "op": op, "id": id.to_string(), "by": "peer-1", "name": "big.bin", "kind": "BIN",
        "size": 5, "checksum": "ab".repeat(32), "shared_ts": now_secs()
    });
    st.applied.entry(Surface::Files).or_default().push((None, block("persist")));
    assert!(
        !st.mirror_job_gone(&st.files_state(), &st.files_state_final(), &id.to_string()),
        "a persistent share is worth holding"
    );
    st.applied.entry(Surface::Files).or_default().push((None, block("delete")));
    assert!(st.mirror_job_gone(&st.files_state(), &st.files_state_final(), &id.to_string()), "the delete drops it");
}

/// The status table counts per seat the PERSISTENT files it holds whole.
#[test]
fn the_status_counts_the_persistent_files_each_seat_holds_whole() {
    let mut st = plain_state();
    let me = st.member();
    let peer = st.roster().into_iter().find(|m| *m != me).expect("a peer");
    let (a, b, temp) = (molt_core::MessageId([1; 16]), molt_core::MessageId([2; 16]), molt_core::MessageId([3; 16]));
    persisted_share(&mut st, a);
    persisted_share(&mut st, b);
    let hold = |id, held| molt_core::MirrorHold { id, held, of: 4 };
    st.files.mirror.status.insert(peer.clone(), vec![hold(a, 4), hold(b, 3), hold(temp, 4)]);
    let status = st.status();
    assert_eq!(status.persistent_files, 2);
    let seat = |m: &str| status.seats.iter().find(|s| s.member == m).expect("a row per seat").clone();
    assert_eq!(seat(&peer).files, 1, "whole and persistent only");
    assert_eq!(seat(&me).files, 0);
    assert_eq!(status.seats.len(), status.members.len());
}

fn persisted_share(st: &mut State, id: molt_core::MessageId) {
    st.applied.entry(Surface::Files).or_default().push((None, json!({
        "op": "persist", "id": id.to_string(), "name": "contract.pdf", "kind": "PDF",
        "size": 9, "checksum": "ab".repeat(32), "by": "peer-2", "shared_ts": 100
    })));
}

fn file_msg(id: molt_core::MessageId, from: &str, checksum: &str, size: u64) -> molt_core::ChatMessage {
    let mut msg = molt_core::ChatMessage::text(id, from, "contract", now_secs());
    msg.file = Some(molt_core::FileMeta {
        name: "contract.pdf".to_string(),
        size,
        kind: "PDF".to_string(),
        modified: 100,
        available: true,
        checksum: checksum.to_string(),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    msg
}

/// A chat message reusing a persisted share's id after its original
/// aged out never replaces the ratified identity: the block decides.
#[test]
fn a_colliding_chat_message_never_overrides_a_persisted_share() {
    let mut st = plain_state();
    let id = molt_core::MessageId([0x77u8; 16]);
    persisted_share(&mut st, id);
    let env = st.make_env(
        "mallory".to_string(),
        molt_core::WorkspaceEvent::Chat(file_msg(id, "mallory", &"ee".repeat(32), 4096)),
    );
    st.apply(&env);
    let (ident, available) = st.share_identity(&id).expect("identity");
    assert_eq!(ident.by, "peer-2");
    assert_eq!(ident.checksum, "ab".repeat(32));
    assert_eq!(ident.size, 9);
    assert!(available, "the block's word for a foreign share");
}

/// The wire drops a chat message whose id names a persisted share it
/// does not match; the original arriving late still lands.
#[test]
fn the_wire_drops_a_chat_squatting_a_persisted_share_id() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = plain_state();
    let id = molt_core::MessageId([0x78u8; 16]);
    persisted_share(&mut st, id);
    let deliver = |st: &mut State, from: &str, msg: molt_core::ChatMessage, seq: u64| {
        st.cmd_net_delivered(
            from.to_string(),
            molt_core::EventEnvelope {
                prev_seq: 0,
                seq,
                ts: now_secs(),
                by: from.to_string(),
                body: molt_core::WorkspaceEvent::Chat(msg),
            },
            None,
        )
        .expect("a wire delivery never errors");
    };
    deliver(&mut st, "peer-1", file_msg(id, "peer-1", &"ee".repeat(32), 4096), 1);
    assert!(st.chat_by_id(&id).is_err(), "the squat is dropped");
    let mut text = molt_core::ChatMessage::text(id, "peer-1", "no file", now_secs());
    text.file = None;
    deliver(&mut st, "peer-1", text, 2);
    assert!(st.chat_by_id(&id).is_err(), "a file-less squat too");
    deliver(&mut st, "peer-2", file_msg(id, "peer-2", &"ab".repeat(32), 9), 1);
    assert!(st.chat_by_id(&id).is_ok(), "the original lands");
}
