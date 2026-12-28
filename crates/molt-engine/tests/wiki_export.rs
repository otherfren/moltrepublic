// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **The wiki export** (`docs_archive/memory/wiki_export_plan.md`): the Shared-Memory
//! tree written to a user-picked directory as plain files, optionally with the
//! proof bundle that lets an OUTSIDER verify it — no moltd, no workspace key,
//! no trust in the exporter.
//!
//! What these pin: the real write (tree + `proof/bundle.json` +
//! `proof/README.md`), the honest refusals (empty wiki, no target, no chain
//! behind a `proof: true`, a second export while one runs), and the round trip
//! — `verify_wiki_export` over exactly what was written is green, and goes red
//! on a single flipped byte in an exported file.

mod common;

use common::{adopt_relay, engine, read_session, spawn_solo, wait_for, wiki_docs};
use std::time::Duration;

use molt_core::{Command, Reply, Surface};
use molt_engine::WalletHandle;
use nostr_relay_builder::MockRelay;

const ADD_A: &str = "diff --git a/a.md b/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/a.md\n@@ -0,0 +1,2 @@\n+hello\n+world\n";

// ---- helpers ---------------------------------------------------------------

/// Poll until the in-flight wiki export settles.
async fn await_wiki_export(w: &WalletHandle) -> molt_core::ExportState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let s = read_session(w).await;
        if !s.wiki_export.running && !s.wiki_export.result.is_empty() {
            return s.wiki_export.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the wiki export never settled: {:?}",
            s.wiki_export
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Propose one wiki patch and return its id.
async fn propose_wiki(w: &WalletHandle, patch: &str) -> molt_core::ProposalId {
    match w
        .execute(Command::Propose {
            surface: Surface::Memory,
            payload: serde_json::json!({
                "op": "wiki_patch",
                "value": patch,
                "summary": "a.md",
            }),
        })
        .await
        .expect("propose the patch")
    {
        Reply::Proposed { id, .. } => id,
        other => panic!("unexpected: {other:?}"),
    }
}

/// One wiki document's text, as the engine serves it.
async fn wiki_text(w: &WalletHandle, path: &str) -> String {
    match w.execute(Command::WikiGet { path: path.to_string() }).await {
        Ok(Reply::WikiDocument { content, .. }) => content,
        _ => String::new(),
    }
}

/// Apply one wiki patch on the single-operator path (propose + the one
/// approval the threshold needs).
async fn apply_wiki_patch(w: &WalletHandle, patch: &str) {
    let id = propose_wiki(w, patch).await;
    w.execute(Command::Approve { proposal: id, note: None })
        .await
        .expect("approve");
    assert!(wiki_docs(w).await > 0, "the patch applied");
}

/// Found a real 2-of-2 republic over the relay; both engines end up entered
/// (the `org_effective.rs` pattern — a chain-governed pair is the only place
/// a real m-of-n wiki patch can be committed).
async fn found_pair(root: &std::path::Path, url: &str) -> (WalletHandle, WalletHandle) {
    let a = engine(&root.join("founder"));
    adopt_relay(&a, url).await;
    a.execute(Command::CreateStart {
        name: "Wiki Republic".to_string(),
        member: "petra".to_string(),
        threshold: 2,
        members: 2,
        relays: Vec::new(),
    })
    .await
    .expect("create start");
    let s = wait_for(&a, "the seat link to become joinable", |s| {
        !s.create.seats.is_empty()
            && molt_engine::FoundingInvite::parse(&s.create.seats[0].link).is_ok()
    })
    .await;
    let link = s.create.seats[0].link.clone();

    let b = engine(&root.join("member"));
    adopt_relay(&b, url).await;
    b.execute(Command::JoinStart {
        invite: link,
        member: "walter".to_string(),
        relays: Vec::new(),
    })
    .await
    .expect("join starts");
    wait_for(&a, "the founder to accept the join", |s| s.create.can_propose).await;
    a.execute(Command::CreatePropose {
        name: "Wiki Republic".to_string(),
        agenda: "write things down".to_string(),
        features: vec!["memory".to_string()],
    })
    .await
    .expect("charter proposed");
    {
        let seed = read_session(&a).await.create.seed.clone();
        a.execute(Command::ConfirmSeedBackup { phrase: seed })
            .await
            .expect("founder backup confirm");
    }
    wait_for(&b, "walter to see the charter", |s| s.join.awaiting_ratify).await;
    b.execute(Command::JoinConfirmCharter).await.expect("ratify");
    {
        let seed = read_session(&b).await.join.seed.clone();
        b.execute(Command::ConfirmSeedBackup { phrase: seed })
            .await
            .expect("joiner backup confirm");
    }
    wait_for(&a, "the founding to seal", |s| s.create.run.outcome == 1).await;
    a.execute(Command::CreateFinish).await.expect("create finish");
    wait_for(&b, "the join to seal", |s| {
        s.join.run.outcome == 1 && !s.join.sealed_id.is_empty()
    })
    .await;
    b.execute(Command::JoinFinish).await.expect("join finish");
    wait_for(&b, "the joiner to enter", |s| {
        s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()
    })
    .await;
    (a, b)
}

/// The second voice: wait until `w` sees the open proposal with this `op`,
/// then approve it through the public command surface.
async fn approve_op(w: &WalletHandle, op: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Reply::Proposals { proposals, .. } =
            w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list proposals")
        {
            if let Some(p) = proposals.iter().find(|p| {
                p.state == molt_core::ProposalState::Proposed
                    && p.payload.get("op").and_then(|v| v.as_str()) == Some(op)
            }) {
                w.execute(Command::Approve { proposal: p.id, note: None })
                    .await
                    .expect("approve");
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the {op} proposal never reached the second voice"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---- the refusals ----------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_wiki_and_an_empty_target_are_refused() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dest = tmp.path().join("out");
    let w = spawn_solo();
    let err = w
        .execute(Command::WikiExport {
            dest: dest.display().to_string(),
            proof: false,
        })
        .await
        .expect_err("an empty wiki has nothing to export");
    assert_eq!(err.to_string(), "wiki export: the wiki is empty");
    assert!(!dest.exists(), "a refused export writes nothing");

    apply_wiki_patch(&w, ADD_A).await;
    let err = w
        .execute(Command::WikiExport {
            dest: "   ".to_string(),
            proof: false,
        })
        .await
        .expect_err("no target directory");
    assert_eq!(err.to_string(), "wiki export: a target directory is required");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proof_without_chain_governance_is_refused_and_files_still_export() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dest = tmp.path().join("out");
    let w = spawn_solo();
    apply_wiki_patch(&w, ADD_A).await;

    let err = w
        .execute(Command::WikiExport {
            dest: dest.display().to_string(),
            proof: true,
        })
        .await
        .expect_err("there are no threshold signatures to prove anything with");
    assert_eq!(err.to_string(), "wiki export: proof needs chain governance");
    assert!(!dest.exists(), "a refused export writes nothing");

    // files-only stays available — no fake proof, but the tree is real
    w.execute(Command::WikiExport {
        dest: dest.display().to_string(),
        proof: false,
    })
    .await
    .expect("the files-only export starts");
    let outcome = await_wiki_export(&w).await;
    assert_eq!(outcome.result, "ok", "{outcome:?}");
    assert_eq!(outcome.files, 1);
    assert_eq!(
        std::fs::read_to_string(dest.join("wiki").join("a.md")).expect("the exported file"),
        "hello\nworld\n"
    );
    assert!(!dest.join("proof").exists(), "no proof directory without proof");
}

/// A FIFO at the first file's path blocks the writer, so the second export
/// provably arrives while the first is still in flight.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bad_target_fails_the_export_instead_of_wedging_the_slot() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dest = tmp.path().join("out");
    std::fs::create_dir_all(dest.join("wiki")).expect("dest");
    // a FIFO parks std::fs::write in open(O_WRONLY) until a reader shows up.
    // Without a type check the export task would block forever and leave
    // `running` set, so EVERY later export is refused for the lifetime of
    // the process - the feature would be dead until a restart.
    let fifo = dest.join("wiki").join("a.md");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo runs")
            .success(),
        "mkfifo created the blocking target"
    );

    let w = spawn_solo();
    apply_wiki_patch(&w, ADD_A).await;
    w.execute(Command::WikiExport {
        dest: dest.display().to_string(),
        proof: false,
    })
    .await
    .expect("the export starts");
    let outcome = await_wiki_export(&w).await;
    assert!(
        outcome.result.starts_with("error: ") && outcome.result.contains("a.md"),
        "the unwritable target must fail the export honestly: {outcome:?}"
    );
    assert!(!outcome.running, "the slot is free again: {outcome:?}");
    assert_eq!((outcome.schema.as_str(), outcome.schema_error.as_str()), ("", ""), "a failure is only a failure");

    // and the feature still works: a clean target exports right after
    let good = tmp.path().join("good");
    w.execute(Command::WikiExport {
        dest: good.display().to_string(),
        proof: false,
    })
    .await
    .expect("a later export is not blocked by the failed one");
    let outcome = await_wiki_export(&w).await;
    assert_eq!(outcome.result, "ok", "{outcome:?}");
    assert_eq!(
        std::fs::read_to_string(good.join("wiki").join("a.md")).expect("the document"),
        "hello\nworld\n",
        "the later export carries the real document"
    );
}

// ---- the real export, and the round trip -----------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chain_governed_export_verifies_against_what_it_wrote() {
    let relay = MockRelay::run().await.expect("in-process relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(&tmp.path().join("workspaces"), &url).await;

    // a REAL m-of-n wiki patch: petra proposes, walter is the second voice
    propose_wiki(&a, ADD_A).await;
    approve_op(&b, "wiki_patch").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while wiki_docs(&a).await == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the patch never committed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let dest = tmp.path().join("export");
    a.execute(Command::WikiExport {
        dest: dest.display().to_string(),
        proof: true,
    })
    .await
    .expect("the export starts");
    let outcome = await_wiki_export(&a).await;
    assert_eq!(outcome.result, "ok", "{outcome:?}");
    assert_eq!(outcome.files, 1);
    assert!(outcome.bytes > 0);

    assert_eq!(
        std::fs::read_to_string(dest.join("wiki").join("a.md")).expect("the exported doc"),
        "hello\nworld\n"
    );
    let readme = std::fs::read_to_string(dest.join("proof").join("README.md")).expect("readme");
    assert!(
        readme.contains("molt-chain-change-v2")
            && readme.to_lowercase().contains("completeness"),
        "the reviewer's README carries the layout and the honest limitation"
    );

    // the round trip: the shipped verifier over exactly what was written
    let (bundle, tree) = molt_engine::read_wiki_export(&dest).expect("the export reads back");
    let report = molt_engine::verify_wiki_export(&bundle, &tree).expect("the export verifies");
    assert_eq!(report.patches, 1);
    assert_eq!(report.files, 1);
    assert_eq!(report.rule_m, 2);
    assert_eq!(
        report.members,
        vec!["petra".to_string(), "walter".to_string()]
    );

    // one flipped byte in an exported file and the proof no longer holds
    std::fs::write(dest.join("wiki").join("a.md"), "hello\nWorld\n").expect("tamper");
    let (bundle, tree) = molt_engine::read_wiki_export(&dest).expect("the export reads back");
    let err = molt_engine::verify_wiki_export(&bundle, &tree).expect_err("tampered");
    assert!(err.contains("a.md"), "the fault names the file: {err}");
}

/// A raw patch may not add a page under a name the export leaves out, nor
/// move one there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_patch_naming_a_hidden_page_is_not_proposed() {
    let w = spawn_solo();
    apply_wiki_patch(&w, ADD_A).await;
    let moved = "diff --git a/a.md b/.a.md\nsimilarity index 100%\nrename from a.md\nrename to .a.md\n";
    for patch in [common::wiki_add(".git/config", "x\n"), common::wiki_add("d/a\u{7}.md", "x\n"), moved.to_string()] {
        let err = w
            .execute(Command::Propose {
                surface: Surface::Memory,
                payload: serde_json::json!({ "op": "wiki_patch", "value": patch, "summary": "x" }),
            })
            .await
            .expect_err("refused");
        assert!(err.to_string().contains("invalid path: "), "{err}");
    }
    assert!(!wiki_text(&w, "a.md").await.is_empty());
}

/// Criterion 1 of issue 21: `ontology.yaml` lands in the export beside the
/// pages, and the proof covers it. Issue 23: a schema without flags is
/// named and shipped unchanged; a complete one exports without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_schema_file_is_exported_and_verified() {
    let relay = MockRelay::run().await.expect("in-process relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(&tmp.path().join("workspaces"), &url).await;
    let bare = "version: 1\npredicates:\n  knows: {}\n";
    let both = format!("{ADD_A}{}", common::wiki_add("ontology.yaml", bare));
    propose_wiki(&a, &both).await;
    approve_op(&b, "wiki_patch").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    // b too, or it would vote on the first card again below
    while wiki_docs(&a).await < 2 || wiki_docs(&b).await < 2 {
        assert!(tokio::time::Instant::now() < deadline, "the patch never committed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let dest = tmp.path().join("export");
    a.execute(Command::WikiExport { dest: dest.display().to_string(), proof: true })
        .await
        .expect("the export starts");
    let outcome = await_wiki_export(&a).await;
    assert_eq!(
        (outcome.result.as_str(), outcome.files, outcome.schema.as_str()),
        ("ok", 2, "no_flags"),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read_to_string(dest.join("wiki").join("ontology.yaml")).expect("exported"), bare);
    let (bundle, tree) = molt_engine::read_wiki_export(&dest).expect("the export reads back");
    let report = molt_engine::verify_wiki_export(&bundle, &tree).expect("the export verifies");
    assert_eq!(report.files, 2);

    let flagged = "version: 1\npredicates:\n  knows: {symmetric: true}\n";
    let fix = "diff --git a/ontology.yaml b/ontology.yaml\n--- a/ontology.yaml\n+++ b/ontology.yaml\n@@ -1,3 +1,3 @@\n version: 1\n predicates:\n-  knows: {}\n+  knows: {symmetric: true}\n";
    propose_wiki(&a, fix).await;
    approve_op(&b, "wiki_patch").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while wiki_text(&a, "ontology.yaml").await != flagged {
        assert!(tokio::time::Instant::now() < deadline, "the fix never committed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let dest = tmp.path().join("export2");
    a.execute(Command::WikiExport { dest: dest.display().to_string(), proof: true })
        .await
        .expect("the export starts");
    let outcome = await_wiki_export(&a).await;
    assert_eq!(
        (outcome.result.as_str(), outcome.schema.as_str(), outcome.schema_error.as_str()),
        ("ok", "", ""),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read_to_string(dest.join("wiki").join("ontology.yaml")).expect("exported"), flagged);
    let (bundle, tree) = molt_engine::read_wiki_export(&dest).expect("the export reads back");
    let report = molt_engine::verify_wiki_export(&bundle, &tree).expect("the export verifies");
    assert_eq!(report.patches, 2);
}

/// Issue 23: each schema fault is named in the result, the files are
/// still written, and `ontology.yaml` leaves exactly as voted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_export_names_the_schema_fault_and_still_writes() {
    let tmp = tempfile::tempdir().expect("tmp");
    let w = spawn_solo();
    apply_wiki_patch(&w, ADD_A).await;
    let dest = tmp.path().join("none");
    w.execute(Command::WikiExport { dest: dest.display().to_string(), proof: false })
        .await
        .expect("the export starts");
    let outcome = await_wiki_export(&w).await;
    assert_eq!((outcome.result.as_str(), outcome.schema.as_str()), ("ok", "missing"), "{outcome:?}");
    assert!(dest.join("wiki").join("a.md").exists());

    let cases = [
        ("version: 1\ntypes: [\n", "unparsable"),
        ("version: 2\n", "unknown_version"),
        ("version: 1\npredicates:\n  knows: {}\n  wrote: {}\n", "no_flags"),
        ("version: 1\npredicates:\n  knows: {symmetric: false}\n  wrote: {}\n", ""),
        ("version: 1\n", ""),
    ];
    for (i, (schema, state)) in cases.into_iter().enumerate() {
        let w = spawn_solo();
        apply_wiki_patch(&w, &format!("{ADD_A}{}", common::wiki_add("ontology.yaml", schema))).await;
        let dest = tmp.path().join(format!("case{i}"));
        w.execute(Command::WikiExport { dest: dest.display().to_string(), proof: false })
            .await
            .expect("the export starts");
        let outcome = await_wiki_export(&w).await;
        assert_eq!((outcome.result.as_str(), outcome.files, outcome.schema.as_str()), ("ok", 2, state), "{schema}");
        let error = match state {
            "unparsable" => outcome.schema_error.starts_with("yaml: "),
            "unknown_version" => outcome.schema_error == "version 2: this build reads 1",
            _ => outcome.schema_error.is_empty(),
        };
        assert!(error, "{outcome:?}");
        assert_eq!(std::fs::read_to_string(dest.join("wiki").join("ontology.yaml")).expect("exported"), schema);
    }
}

/// A symlink planted in the target path is an ESCAPE from `<dest>`: writing
/// through it puts wiki content into a file the user never picked. Refuse it,
/// and leave the linked file untouched.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_symlink_in_the_target_path_is_refused() {
    let tmp = tempfile::tempdir().expect("tmp");
    let outside = tmp.path().join("outside.txt");
    std::fs::write(&outside, "not the export's business").expect("outside file");
    let dest = tmp.path().join("out");
    std::fs::create_dir_all(dest.join("wiki")).expect("dest");
    std::os::unix::fs::symlink(&outside, dest.join("wiki").join("a.md")).expect("symlink");

    let w = spawn_solo();
    apply_wiki_patch(&w, ADD_A).await;
    w.execute(Command::WikiExport {
        dest: dest.display().to_string(),
        proof: false,
    })
    .await
    .expect("the export starts");
    let outcome = await_wiki_export(&w).await;
    assert!(
        outcome.result.starts_with("error: ") && outcome.result.contains("a.md"),
        "the symlink must fail the export honestly: {outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&outside).expect("the linked file"),
        "not the export's business",
        "nothing is written through the link"
    );
}

/// **A reviewer must not be told "ok" about a tree it could not read.**
/// `read_tree` walked directories and regular files; anything else - a
/// symlink, a FIFO, a device node - fell through both arms and vanished.
/// A planted `wiki/extra.md` link was therefore invisible to the fold
/// comparison, so the verifier certified a tree that carries a document
/// nobody ever approved.
#[test]
fn an_entry_the_reader_cannot_read_fails_the_export_instead_of_vanishing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = tmp.path().join("export");
    std::fs::create_dir_all(dir.join("wiki")).expect("wiki dir");
    std::fs::create_dir_all(dir.join("proof")).expect("proof dir");
    std::fs::write(dir.join("proof").join("bundle.json"), "{}").expect("bundle");
    std::fs::write(dir.join("wiki").join("a.md"), "hello\n").expect("a.md");

    let (_, tree) = molt_engine::read_wiki_export(&dir).expect("a plain tree reads");
    assert_eq!(tree.len(), 1, "the honest export reads as one document");

    let outside = tmp.path().join("outside.md");
    std::fs::write(&outside, "never approved\n").expect("outside");
    std::os::unix::fs::symlink(&outside, dir.join("wiki").join("extra.md")).expect("symlink");

    let err = molt_engine::read_wiki_export(&dir)
        .expect_err("an unreadable entry must fail the read, never be skipped");
    assert!(err.contains("extra.md"), "the fault names the entry: {err}");
}

/// **An export must not report "ok" for a tree its own verifier rejects.**
/// Nothing is deleted inside a folder the user picked, so a document left
/// over from an earlier export survives - and the verifier then calls the
/// honest export forged ("not in the folded patches"). The target is refused
/// before a single byte is written instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_target_holding_an_earlier_export_is_refused_before_writing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dest = tmp.path().join("out");
    let w = spawn_solo();
    apply_wiki_patch(&w, ADD_A).await;

    w.execute(Command::WikiExport {
        dest: dest.display().to_string(),
        proof: false,
    })
    .await
    .expect("the first export starts");
    assert_eq!(await_wiki_export(&w).await.result, "ok");

    // a document from an earlier state of the wiki, still lying there
    std::fs::write(dest.join("wiki").join("gone.md"), "withdrawn long ago\n").expect("stale");
    w.execute(Command::WikiExport {
        dest: dest.display().to_string(),
        proof: false,
    })
    .await
    .expect("the second export starts");
    let outcome = await_wiki_export(&w).await;
    assert!(
        outcome.result.starts_with("error: ") && outcome.result.contains("earlier export"),
        "the stale target must be named, not silently shipped: {outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("wiki").join("gone.md")).expect("still there"),
        "withdrawn long ago\n",
        "the export deletes nothing in a folder the user picked"
    );
    // re-exporting the SAME tree into its own earlier output stays fine
    let same = tmp.path().join("same");
    for _ in 0..2 {
        w.execute(Command::WikiExport {
            dest: same.display().to_string(),
            proof: false,
        })
        .await
        .expect("export");
        assert_eq!(await_wiki_export(&w).await.result, "ok");
    }
}
