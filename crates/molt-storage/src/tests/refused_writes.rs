// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use molt_core::vault::{SecretBytes, VaultAnswerOp as Op, VaultApplyMark, VaultReceipt, VaultStatusStore};

#[test]
fn the_close_merges_engine_fields_over_fresh_cursors_and_crypto() {
    let (h, seam, dir, _tmp) = fresh_writer();
    seam.state_fails.store(1000, Ordering::SeqCst);
    assert!(h.save_final_reached(8, "before".into()));
    assert!(h.save_final_reached(6, "after".into()));
    assert!(h.save_link_coordinator("link".into()));
    h.save_seat_stop("anchor".into(), 5);
    let status = BTreeMap::from([("b".into(), molt_core::wallet::ShareStatus::WatchOnly)]);
    h.save_wallet_seat(status.clone(), Some(SecretBytes(vec![3; 32])));
    h.save_wallet_announced("address".into());
    let mut vault = VaultStatusStore::default();
    vault.receipts.entry("ab".repeat(32)).or_default().insert("b".into(), VaultReceipt { verified: true, rev: 7 });
    h.save_vault_status(vault.clone());
    h.save_vault_answers(vec![Op::Answered(vec!["g".into()]), Op::Mark("h".into(), VaultApplyMark::default())]);
    h.save_vault_answers(vec![Op::Unmark("h".into()), Op::Answered(vec!["i".into()])]);
    let mut stale = TransportState::default();
    stale.file_jobs.sent_bytes = 41;
    h.save_transport_state(stale);
    assert!(h.flush_blocking() && h.failed());
    seam.state_fails.store(0, Ordering::SeqCst);
    h.merge_mls_async(vec![7], None);
    h.clone().close(None);
    let ts = open_workspace(&dir).expect("open").0.read_transport_state();
    assert_eq!((ts.final_reached, ts.final_reached_id), (6, "after".into()));
    assert_eq!(ts.link_coordinator, "link");
    assert_eq!((ts.anchor_final, ts.stop_held_at), ("anchor".into(), 5));
    assert_eq!(ts.wallet_status, status);
    assert_eq!(ts.wallet_view, Some(SecretBytes(vec![3; 32])));
    assert_eq!(ts.wallet_announced, "address");
    assert_eq!(ts.vault_status, vault);
    assert_eq!(ts.vault_answered, Some(vec!["g".into(), "i".into()]));
    assert!(ts.vault_applied.is_empty());
    assert_eq!((ts.file_jobs.sent_bytes, ts.mls), (41, Some(vec![7])));
    assert!(!h.failed());
}

#[test]
fn failed_job_edits_fold_by_series_in_order() {
    let (h, seam, dir, _tmp) = fresh_writer();
    let save = |id: &str, size| {
        h.save_fetch_job(molt_core::FetchJob {
            series: id.into(), key: vec![], count: 1, size, root: String::new(), checksum: String::new(),
            name: id.into(), dest: None, default_dir: String::new(), started_at: 1, held: vec![],
        });
        h.save_mirror_job(id, molt_core::MirrorJob {
            count: 1, size, root: String::new(), key: vec![], started_at: 1, held: vec![], complete: false, bytes: 0,
        });
    };
    save("a", 1);
    assert!(h.flush_blocking());
    seam.state_fails.store(1000, Ordering::SeqCst);
    save("b", 2);
    h.remove_fetch_job("a");
    h.remove_mirror_job("a");
    save("b", 3);
    h.save_transport_state(TransportState::default());
    assert!(h.flush_blocking());
    seam.state_fails.store(0, Ordering::SeqCst);
    h.close(None);
    let ts = open_workspace(&dir).expect("open").0.read_transport_state();
    assert_eq!(ts.file_jobs.fetch.len(), 1);
    assert_eq!(ts.file_jobs.fetch[0].size, 3);
    assert_eq!(ts.mirror.jobs.len(), 1);
    assert_eq!(ts.mirror.jobs["b"].size, 3);
}

#[test]
fn the_idle_beat_repairs_state_and_drafts_without_a_flush() {
    let (h, seam, dir, _tmp) = fresh_writer();
    seam.state_fails.store(1000, Ordering::SeqCst);
    let block = dir.join(BOARD_DRAFT_FILE);
    fs::create_dir(&block).expect("block");
    h.save_board_draft("one".into());
    h.save_board_draft("two".into());
    h.save_wallet_announced("one".into());
    assert!(h.flush_blocking() && h.failed());
    fs::remove_dir(&block).expect("recover");
    seam.state_fails.store(0, Ordering::SeqCst);
    std::thread::sleep(log_tail::RETRY + Duration::from_millis(500));
    assert!(!h.failed());
    assert!(block.is_file());
    seam.killed.store(true, Ordering::SeqCst);
    h.close(None);
    let ws = open_workspace(&dir).expect("open").0;
    assert_eq!(ws.read_board_draft().expect("draft"), "two");
    assert_eq!(ws.read_transport_state().wallet_announced, "one");
}

#[test]
fn the_close_retries_each_file_with_its_last_value() {
    let (h, _, dir, _tmp) = fresh_writer();
    let tmp = dir.join("tmp");
    fs::rename(&tmp, dir.join("aside")).expect("aside");
    fs::write(&tmp, []).expect("block");
    h.set_prefs(WorkspacePrefs { lock_unknown: true, ..Default::default() });
    h.set_display_name("new".into());
    h.set_logo(Some(("png".into(), vec![1])));
    h.set_avatar("a".into(), Some(("png".into(), vec![2])));
    h.set_avatar("b".into(), Some(("png".into(), vec![3])));
    for n in [4, 5] {
        assert!(h.save_board_wakes(vec![n.to_string()]));
        h.save_board_draft(n.to_string());
        h.save_wiki_draft(n.to_string());
        assert!(h.save_wallet_scan(Zeroizing::new(vec![n])));
    }
    assert!(h.flush_blocking() && h.board_wakes_unwritten());
    fs::remove_file(tmp).expect("recover");
    h.clone().close(None);
    let ws = open_workspace(&dir).expect("open").0;
    assert_eq!(ws.manifest.workspace.name, "new");
    assert!(ws.prefs.lock_unknown);
    assert_eq!(fs::read(dir.join("logo.png")).expect("logo"), [1]);
    assert_eq!(fs::read(dir.join("avatar-a.png")).expect("a"), [2]);
    assert_eq!(fs::read(dir.join("avatar-b.png")).expect("b"), [3]);
    assert_eq!(ws.read_board_wakes().expect("wakes"), ["5"]);
    assert_eq!(ws.read_board_draft().expect("board"), "5");
    assert_eq!(ws.read_wiki_draft().expect("wiki"), "5");
    assert_eq!(ws.read_wallet_scan().expect("scan").expect("present").as_slice(), [5]);
    assert!(!h.failed() && !h.board_wakes_unwritten());
}

#[test]
fn an_export_and_a_close_report_a_refused_draft_clear() {
    let (h, _, dir, _tmp) = fresh_writer();
    fs::create_dir(dir.join(WIKI_DRAFT_FILE)).expect("block");
    h.save_wiki_draft(String::new());
    assert!(!h.pin_for_export().expect("queued").recv().expect("pin").flushed);
    h.clone().close(None);
    assert!(h.failed());
}

#[test]
fn refused_removals_wait_only_until_replaced() {
    let (h, _, dir, _tmp) = fresh_writer();
    let ids = ["ab".repeat(32), "cd".repeat(32)];
    let paths = [
        dir.join("wiki_base.bin"), dir.join("vault_base.bin"),
        dir.join(vault_payload_rel(&ids[0]).expect("rel")), dir.join(vault_payload_rel(&ids[1]).expect("rel")),
        dir.join("logo.png"), dir.join("avatar-a.png"),
    ];
    for path in &paths {
        fs::create_dir_all(path).expect("block");
    }
    h.set_logo(None);
    h.set_avatar("a".into(), None);
    assert!(!h.persist_wiki_base_blocking(None));
    assert!(!h.persist_vault_base_blocking(None));
    for id in &ids {
        assert!(!h.persist_vault_payload_blocking(id, None));
    }
    for path in &paths {
        fs::remove_dir(path).expect("recover");
        fs::write(path, []).expect("old");
    }
    assert!(h.persist_vault_payload_blocking(&ids[1], Some(vec![7])));
    h.clone().close(None);
    for (i, path) in paths.iter().enumerate() {
        assert_eq!(path.exists(), i == 3, "{i}");
    }
    let ws = open_workspace(&dir).expect("open").0;
    assert_eq!(ws.read_vault_payload(&ids[1]).expect("read"), Some(vec![7]));
    assert!(!h.failed());
}

#[test]
fn a_chain_repaired_after_the_close_merge_can_still_save_its_final_height() {
    let (h, seam, dir, _tmp) = fresh_writer();
    assert!(h.persist_close_crypto_blocking(vec![9], None, None, BTreeMap::new()));
    seam.state_fails.store(1000, Ordering::SeqCst);
    assert!(h.save_final_reached(4, "tip".into()));
    assert!(h.save_link_coordinator("link".into()));
    assert!(h.flush_blocking());
    seam.state_fails.store(0, Ordering::SeqCst);
    h.close(None);
    let ts = open_workspace(&dir).expect("open").0.read_transport_state();
    assert_eq!((ts.final_reached, ts.link_coordinator), (4, "link".into()));
    assert_eq!(ts.mls, Some(vec![9]));
}

#[test]
fn review_wallet_duplicate_still_owes_the_folder_sync() {
    let tmp = tempfile::tempdir().expect("tmp");
    let ws = open_workspace(&make_ws(tmp.path(), 0)).expect("open").0;
    for _ in 0..2 {
        FAIL_SYNC.with(|f| f.set(true));
        assert!(matches!(ws.append_wallet_keys(b"one"), Err(StorageError::InPlace(_))));
    }
    ws.append_wallet_keys(b"one").expect("folder recovered");
    assert_eq!(ws.read_wallet_keys().expect("read").len(), 1);
    FAIL_SYNC.with(|f| f.set(true));
    ws.append_wallet_keys(b"one").expect("durable duplicate");
    assert!(FAIL_SYNC.with(|f| f.replace(false)), "no extra sync");
}

#[test]
fn review_rename_back_after_a_failed_folder_sync() {
    let tmp = tempfile::tempdir().expect("tmp");
    let mut ws = open_workspace(&make_ws(tmp.path(), 0)).expect("open").0;
    let original = ws.manifest.workspace.name.clone();
    FAIL_SYNC.with(|f| f.set(true));
    assert!(matches!(ws.set_display_name("two"), Err(StorageError::InPlace(_))));
    ws.set_display_name(&original).expect("back");
    assert_eq!(read_manifest(ws.dir()).expect("read").workspace.name, original);
}

#[test]
fn review_a_matching_name_does_not_cancel_a_failed_folder_sync() {
    let tmp = tempfile::tempdir().expect("tmp");
    let mut ws = open_workspace(&make_ws(tmp.path(), 0)).expect("open").0;
    FAIL_SYNC.with(|f| f.set(true));
    assert!(matches!(ws.set_display_name("two"), Err(StorageError::InPlace(_))));
    assert_eq!(ws.manifest.workspace.name, "two");
    FAIL_SYNC.with(|f| f.set(true));
    assert!(matches!(ws.set_display_name("two"), Err(StorageError::InPlace(_))));
    ws.set_display_name("two").expect("folder recovered");
}

#[test]
fn review_reservations_and_welcomes_recover_independently() {
    let (h, seam, _dir, _tmp) = fresh_writer();
    seam.state_fails.store(2, Ordering::SeqCst);
    let reserve = || h.reserve_own_generations_blocking(BTreeMap::from([(1, 7)]));
    assert!(!reserve());
    assert!(!h.set_rekey_welcomes_blocking(Vec::new()));
    assert!(reserve());
    assert!(h.failed(), "the welcome write still failed");
    assert!(h.set_rekey_welcomes_blocking(Vec::new()));
    assert!(!h.failed());
    h.close(None);
}

fn fill_writer(h: &StorageHandle, seam: &WriterSeam) {
    seam.stall.store(true, Ordering::SeqCst);
    for _ in 0..WRITER_QUEUE + 2 {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        let _ = h.tx.try_send(WriterMsg::LoadTransport(reply));
    }
}

#[test]
fn review_full_queue_hands_latest_fields_and_job_removals_to_close() {
    let (h, seam, dir, _tmp) = fresh_writer();
    let job = molt_core::MirrorJob {
        count: 1, size: 2, root: String::new(), key: vec![], started_at: 1, held: vec![], complete: false, bytes: 0,
    };
    seam.state_fails.store(1000, Ordering::SeqCst);
    h.save_mirror_job("gone", job.clone());
    assert!(h.flush_blocking() && h.failed());
    seam.stall.store(true, Ordering::SeqCst);
    h.save_wallet_announced("old".into());
    h.save_vault_answers(vec![Op::Answered(vec!["keep".into(), "drop".into()])]);
    fill_writer(&h, &seam);
    h.save_wallet_announced("new".into());
    h.save_mirror_job("keep", job);
    h.remove_mirror_job("gone");
    h.save_vault_answers(vec![Op::Mark("drop".into(), VaultApplyMark::default())]);
    h.save_vault_answers(vec![Op::Prune { answered: vec!["keep".into()], applied: vec![] }]);
    h.save_vault_answers(vec![Op::Answered(vec!["add".into()])]);
    h.save_vault_answers(vec![Op::Mark("keep".into(), VaultApplyMark::default())]);
    let reached = h.save_final_reached(6, "six".into());
    let link = h.save_link_coordinator("link".into());
    let scan = h.save_wallet_scan(Zeroizing::new(vec![9]));
    seam.state_fails.store(0, Ordering::SeqCst);
    seam.stall.store(false, Ordering::SeqCst);
    h.close(None);
    let ws = open_workspace(&dir).expect("open").0;
    let ts = ws.read_transport_state();
    assert_eq!(ts.wallet_announced, "new");
    assert!(reached && link && scan);
    assert_eq!((ts.final_reached, ts.link_coordinator.as_str()), (6, "link"));
    assert_eq!(ts.mirror.jobs.into_keys().collect::<Vec<_>>(), ["keep"]);
    assert_eq!(ts.vault_answered.expect("answers"), ["keep", "add"]);
    assert_eq!(ts.vault_applied.into_keys().collect::<Vec<_>>(), ["keep"]);
    assert_eq!(ws.read_wallet_scan().expect("read").expect("scan").as_slice(), [9]);
}

#[test]
fn review_full_queue_drafts_and_wakes_never_wait_for_disk() {
    let (h, seam, dir, _tmp) = fresh_writer();
    seam.stall.store(true, Ordering::SeqCst);
    h.save_board_draft("old".into());
    fill_writer(&h, &seam);
    let (tx, rx) = mpsc::channel();
    let sender = h.clone();
    let worker = std::thread::spawn(move || {
        sender.save_board_draft("new".into());
        sender.save_wiki_draft("clear".into());
        sender.save_wiki_draft(String::new());
        sender.set_display_name("new".into());
        sender.set_prefs(WorkspacePrefs { lock_unknown: true, ..Default::default() });
        sender.set_avatar("a".into(), Some(("png".into(), vec![4])));
        let _ = tx.send(sender.save_board_wakes(vec!["wake".into()]));
    });
    let sent = rx.recv_timeout(Duration::from_secs(2));
    seam.stall.store(false, Ordering::SeqCst);
    worker.join().expect("sender");
    h.close(None);
    assert_eq!(sent, Ok(true));
    let ws = open_workspace(&dir).expect("open").0;
    assert_eq!(ws.read_board_draft().expect("board"), "new");
    assert_eq!(ws.read_wiki_draft().expect("wiki"), "");
    assert_eq!(ws.read_board_wakes().expect("wakes"), ["wake"]);
    assert_eq!(ws.manifest.workspace.name, "new");
    assert!(ws.prefs.lock_unknown);
    assert_eq!(fs::read(dir.join("avatar-a.png")).expect("avatar"), [4]);
}

#[test]
fn second_refused_replacement_keeps_the_older_removal_until_rename() {
    let tmp = tempfile::tempdir().expect("tmp");
    let mut ws = open_workspace(&make_ws(tmp.path(), 0)).expect("workspace").0;
    let mut files = pending::Files::default();
    let state = log_tail::LogState::default();
    let id = "cd".repeat(32);
    let rel = vault_payload_rel(&id).expect("rel");
    for (name, target) in [
        ("wiki_base.bin", pending::Cache::Wiki),
        ("vault_base.bin", pending::Cache::Vault),
        (&rel, pending::Cache::Payload(id.clone())),
    ] {
        let path = ws.dir().join(name);
        fs::create_dir_all(&path).expect("block");
        assert!(!files.persist(&ws, &state, target, None));
    }
    assert!(!files.persist(&ws, &state, pending::Cache::Wiki, Some(vec![1])));
    assert!(!files.persist(&ws, &state, pending::Cache::Vault, Some(vec![2])));
    assert!(!files.persist(&ws, &state, pending::Cache::Payload(id.clone()), Some(vec![3])));
    for name in ["wiki_base.bin", "vault_base.bin", &rel] {
        let path = ws.dir().join(name);
        fs::remove_dir(&path).expect("recover");
        fs::write(path, []).expect("old");
    }
    assert!(state.files_failed.load(Ordering::SeqCst));
    FAIL_SYNC.with(|f| f.set(true));
    assert!(!files.persist(&ws, &state, pending::Cache::Payload(id.clone()), Some(vec![4])));
    files.retry(&mut ws, &state);
    assert!(!ws.dir().join("wiki_base.bin").exists());
    assert!(!ws.dir().join("vault_base.bin").exists());
    assert_eq!(ws.read_vault_payload(&id).expect("read"), Some(vec![4]));
    assert!(!state.files_failed.load(Ordering::SeqCst));
}

#[test]
fn second_matching_images_still_owe_their_own_directory_sync() {
    let tmp = tempfile::tempdir().expect("tmp");
    let mut ws = open_workspace(&make_ws(tmp.path(), 0)).expect("workspace").0;
    let image = Some(("png".to_owned(), vec![7]));
    FAIL_SYNC.with(|f| f.set(true));
    assert!(matches!(ws.set_logo(image.clone()), Err(StorageError::InPlace(_))));
    FAIL_SYNC.with(|f| f.set(true));
    assert!(matches!(ws.set_avatar("a", image.clone()), Err(StorageError::InPlace(_))));
    ws.set_avatar("b", image.clone()).expect("other avatar");
    FAIL_SYNC.with(|f| f.set(true));
    assert!(matches!(ws.set_logo(image.clone()), Err(StorageError::InPlace(_))));
    ws.set_logo(image.clone()).expect("logo recovered");
    FAIL_SYNC.with(|f| f.set(true));
    assert!(matches!(ws.set_avatar("a", image.clone()), Err(StorageError::InPlace(_))));
    ws.set_avatar("a", image.clone()).expect("avatar recovered");
    FAIL_SYNC.with(|f| f.set(true));
    ws.set_logo(image.clone()).expect("stable logo");
    ws.set_avatar("a", image).expect("stable avatar");
    assert!(FAIL_SYNC.with(|f| f.replace(false)), "no extra sync");
}

#[test]
fn late_writer_does_not_recreate_a_dropped_temp_directory() {
    let (h, seam, _, tmp) = fresh_writer();
    let root = tmp.path().to_owned();
    seam.stall.store(true, Ordering::SeqCst);
    h.set_prefs(WorkspacePrefs::default());
    h.save_wallet_announced("address".into());
    drop(tmp);
    seam.stall.store(false, Ordering::SeqCst);
    h.close(None);
    assert!(!root.exists(), "writer recreated {root:?}");
}

#[test]
fn late_extension_writes_do_not_recreate_a_dropped_temp_directory() {
    let (h, _, dir, tmp) = fresh_writer();
    h.close(None);
    let (ws, _) = open_workspace(&dir).expect("open");
    let root = tmp.path().to_owned();
    drop(tmp);
    let result = ws.write_ext_keys(molt_core::ext_store::Book::Diplomacy, b"keys");
    assert!(!root.exists(), "extension recreated {root:?}");
    assert!(result.is_err());
}
