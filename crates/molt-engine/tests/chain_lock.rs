// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **B7b - the sealing lock over a real relay**
//! (`docs_archive/chain/chain_lock_design.md`): three seats of a 2-of-3 republic,
//! every one running the lock, end on one head with no fork decision;
//! a stopped leader, a restarted seat, a cut, a consented restore, an
//! older-build seat and a capability that flips mid-run.

mod common;

use common::{adopt_relay, hard_kill, read_session, relay, wait_for, wait_for_secs};

/// A node that runs the lock whatever the build default.
fn engine(dir: &std::path::Path) -> WalletHandle {
    let w = common::engine(dir);
    w.__lock_cap_off(false);
    w
}
use std::time::Duration;

use molt_core::{Command, ProposalState, Reply, StatusView};
use molt_engine::WalletHandle;

fn add_page(path: &str, text: &str) -> serde_json::Value {
    let patch = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,1 @@\n+{text}\n"
    );
    serde_json::json!({ "op": "wiki_patch", "value": patch, "summary": "+1" })
}

fn trace() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
}

/// Approve every open foreign card this seat sees.
async fn approve_open(w: &WalletHandle) -> usize {
    let Reply::Proposals { proposals, .. } = w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") else {
        panic!("list_proposals answers Reply::Proposals");
    };
    let mut n = 0;
    for p in proposals {
        if p.state == ProposalState::Proposed
            && !p.approved_by_me
            && w.execute(Command::Approve { proposal: p.id, note: None }).await.is_ok()
        {
            n += 1;
        }
    }
    n
}

async fn chain(w: &WalletHandle) -> Vec<(u64, u64, Vec<String>)> {
    let Reply::Chain { blocks, .. } = w.execute(Command::ReadChain).await.expect("read chain") else {
        panic!("read_chain answers Reply::Chain");
    };
    blocks.iter().map(|b| (b.height, b.proposal_id, b.signers.clone())).collect()
}

async fn status(w: &WalletHandle) -> StatusView {
    match w.execute(Command::Status).await.expect("status") {
        Reply::Status(s) => s,
        other => panic!("unexpected: {other:?}"),
    }
}

/// A real 2-of-3 republic over `url`: mara founds, walter and dora join.
/// The sealing line by name: dora, mara, walter. Returns the seats and
/// dora's phrase.
async fn found_trio(root: &std::path::Path, url: &str) -> ([WalletHandle; 3], String) {
    found_trio_as(root, url, true).await
}

/// [`found_trio`]; `locked` founds with the lock in the charter (the test
/// seam), else as every real founding: without it.
async fn found_trio_as(root: &std::path::Path, url: &str, locked: bool) -> ([WalletHandle; 3], String) {
    found_trio_with(root, url, locked, true).await
}

/// `available = false`: the build default, the lock dark (G).
async fn found_trio_with(root: &std::path::Path, url: &str, locked: bool, available: bool) -> ([WalletHandle; 3], String) {
    let a = engine(&root.join("mara"));
    a.__lock_available(available);
    a.__found_locked(locked);
    adopt_relay(&a, url).await;
    a.execute(Command::CreateStart {
        name: "Drei".to_string(),
        member: "mara".to_string(),
        members: 3,
        threshold: 2,
        relays: Vec::new(),
    })
    .await
    .expect("create start");
    let s = wait_for(&a, "two seat links", |s| {
        s.create.seats.len() >= 2
            && s.create.seats.iter().all(|seat| molt_engine::FoundingInvite::parse(&seat.link).is_ok())
    })
    .await;
    let links: Vec<String> = s.create.seats.iter().map(|seat| seat.link.clone()).collect();
    let mut joiners = Vec::new();
    for (name, link) in ["walter", "dora"].iter().zip(links) {
        let w = engine(&root.join(name));
        w.__lock_available(available);
        adopt_relay(&w, url).await;
        w.execute(Command::JoinStart { invite: link, member: (*name).to_string(), relays: Vec::new() })
            .await
            .expect("join start");
        joiners.push(w);
    }
    let dora_phrase = wait_for(&joiners[1], "dora's phrase", |s| !s.join.seed.is_empty()).await.join.seed.clone();
    wait_for(&a, "both joins", |s| s.create.can_propose).await;
    a.execute(Command::CreatePropose { name: "Drei".to_string(), agenda: String::new(), features: vec!["memory".to_string()] })
        .await
        .expect("charter proposed");
    let seed = read_session(&a).await.create.seed.clone();
    a.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("founder backup");
    for w in &joiners {
        wait_for(w, "the charter", |s| s.join.awaiting_ratify).await;
        w.execute(Command::JoinConfirmCharter).await.expect("ratify");
        let seed = read_session(w).await.join.seed.clone();
        w.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("joiner backup");
    }
    wait_for(&a, "the seal", |s| s.create.run.outcome == 1).await;
    a.execute(Command::CreateFinish).await.expect("create finish");
    for w in &joiners {
        wait_for(w, "the join seal", |s| s.join.run.outcome == 1 && !s.join.sealed_id.is_empty()).await;
        w.execute(Command::JoinFinish).await.expect("join finish");
        wait_for(w, "the joiner to enter", |s| s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()).await;
    }
    let mut it = joiners.into_iter();
    ([a, it.next().expect("walter"), it.next().expect("dora")], dora_phrase)
}

/// Each node has every other seat's status (a recovery link minted now
/// carries the v2 consent).
async fn every_seat_announced(nodes: &[&WalletHandle]) {
    for w in nodes {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let Reply::Mirror(v) = w.execute(Command::ReadMirror).await.expect("read mirror") else {
                panic!("read mirror");
            };
            if v.members.iter().all(|m| m.known) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the seats never announced: {v:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Wait until every seat runs the lock at its head+1.
async fn lock_on(seats: &[&WalletHandle], on: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    for w in seats {
        loop {
            if status(w).await.chain_sync.lock_active == on {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the lock never turned {on}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Wait until each seat has heard every seat (its sealing line is whole).
async fn every_seat_heard(seats: &[&WalletHandle]) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    for w in seats {
        loop {
            let s = read_session(w).await;
            let ws = s.workspaces.iter().find(|x| x.id == s.active_workspace).expect("the active workspace");
            if ws.members.len() == seats.len() && ws.members.iter().all(|m| m.last_seen != molt_core::MemberInfo::NEVER) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "a seat was never heard: {:?}", ws.members);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Wait until every seat sees `leader`'s ballot at its head+1.
async fn leads_next(seats: &[&WalletHandle], leader: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let suffix = format!(":{leader}");
    for w in seats {
        loop {
            let ballot = status(w).await.chain_sync.lock_ballot;
            if ballot.ends_with(&suffix) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{leader} never led the next slot: {ballot:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Propose `pages` per seat, approve everything, until every seat holds
/// `want` applied blocks on one head. Returns the summed fork decisions.
async fn burst(seats: &[&WalletHandle], names: &[&str], tag: &str, pages: usize, want: usize, secs: u64) -> u64 {
    for i in 0..pages {
        for (w, name) in seats.iter().zip(names) {
            w.execute(Command::Propose {
                surface: molt_core::Surface::Memory,
                payload: add_page(&format!("{name}/{tag}{i}.md"), name),
            })
            .await
            .expect("proposes");
        }
    }
    converge(seats, want, secs).await
}

async fn converge(seats: &[&WalletHandle], want: usize, secs: u64) -> u64 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        for w in seats {
            approve_open(w).await;
        }
        let mut chains = Vec::new();
        let mut heads = Vec::new();
        for w in seats {
            chains.push(chain(w).await);
            heads.push(status(w).await.chain_sync.head_hash);
        }
        let applied = |c: &Vec<(u64, u64, Vec<String>)>| c.iter().filter(|(_, pid, _)| *pid != 0).count();
        if chains.iter().all(|c| applied(c) >= want) && heads.iter().all(|h| *h == heads[0]) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "no common head: {chains:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let mut forks = 0;
    for w in seats {
        forks += status(w).await.chain_sync.fork_decisions;
    }
    forks
}

/// The keystone: three capable seats, bursts, every tenth inbound frame
/// lost. One head hash, ZERO fork decisions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_seats_under_the_lock_with_bursts_and_lost_frames_never_fork() {
    trace();
    let started = std::time::Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, _) = found_trio(tmp.path(), &url).await;
    let all: Vec<&WalletHandle> = seats.iter().collect();
    lock_on(&all, true).await;
    for w in &seats {
        w.__drop_inbound_every(10);
        w.__lock_timing(0, 5);
    }
    let names = ["mara", "walter", "dora"];
    let mut forks = 0;
    for b in 0..2 {
        forks = burst(&all, &names, &format!("b{b}p"), 3, (b + 1) * 9, 420).await;
    }
    let dropped: u64 = seats.iter().map(WalletHandle::__dropped_inbound).sum();
    eprintln!("lock fork_decisions={forks} dropped={dropped} secs={}", started.elapsed().as_secs());
    assert!(dropped > 0, "the network was lossy");
    assert_eq!(forks, 0, "no fork under the lock");
}

/// The leader (dora) stops right after its `Accept` left; the others
/// accepted. The SAME proposal seals without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_leader_is_completed_with_the_same_change() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], _) = found_trio(tmp.path(), &url).await;
    lock_on(&[&mara, &walter, &dora], true).await;
    // dora must be the one that leads: a grace long enough that a slow
    // machine does not let mara or walter take the slot over first
    for w in [&mara, &walter, &dora] {
        w.__lock_timing(15, 3);
    }
    // a seat that ticked before any sighting led its own line at height 1
    // (§5); dora is the default leader only of a slot opened once every
    // seat is heard
    let all = [&mara, &walter, &dora];
    every_seat_heard(&all).await;
    mara.execute(Command::Propose { surface: molt_core::Surface::Memory, payload: add_page(&format!("{}.md", "zero"), "zero") })
        .await
        .expect("proposes");
    converge(&all, 1, 180).await;
    leads_next(&all, "dora").await;
    dora.__lock_stop_after_accept();
    let Reply::Proposed { id, .. } = mara
        .execute(Command::Propose { surface: molt_core::Surface::Memory, payload: add_page(&format!("{}.md", "one"), "one") })
        .await
        .expect("proposes")
    else {
        panic!("proposed");
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while !dora.__lock_stopped() {
        approve_open(&walter).await;
        assert!(tokio::time::Instant::now() < deadline, "dora never led the slot");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(dora);
    let mut sealed = None;
    while sealed.is_none() {
        let c = chain(&walter).await;
        sealed = c.iter().find(|(h, _, _)| *h == 2).map(|(h, pid, _)| (*h, *pid));
        assert!(tokio::time::Instant::now() < deadline, "the slot never sealed without its leader");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(sealed, Some((2, id.0)), "the same change at the same height");
    let forks = converge(&[&mara, &walter], 2, 60).await;
    assert_eq!(forks, 0);
}

/// A seat hard-killed mid-height keeps its promise across the restart
/// (the file holds it) and the republic goes on on one head.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_seat_keeps_its_promise() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], _) = found_trio(tmp.path(), &url).await;
    lock_on(&[&mara, &walter, &dora], true).await;
    let names = ["mara", "walter", "dora"];
    burst(&[&mara, &walter, &dora], &names, "x", 1, 3, 180).await;
    // dora opened the next slot at once; walter has promised there
    let next = status(&walter).await.chain_sync.lock_ballot;
    assert!(next.ends_with(":dora"), "dora leads head+1: {next:?}");
    let ws = read_session(&walter).await.active_workspace.clone();
    let dir = hard_kill(walter, &tmp.path().join("walter"), &ws).await;
    let (opened, _) = molt_storage::open_workspace(&dir).expect("open");
    let lock = opened.read_chain_lock().expect("read").expect("the lock file exists");
    let lock = String::from_utf8(lock).expect("json");
    assert!(lock.contains(r#""leader":"dora""#), "the promise is on disk: {lock}");
    drop(opened);
    let walter = engine(&tmp.path().join("walter"));
    adopt_relay(&walter, &url).await;
    walter.execute(Command::OpenWorkspace { id: ws }).await.expect("walter reopens");
    let forks = burst(&[&mara, &walter, &dora], &names, "y", 1, 6, 240).await;
    assert_eq!(forks, 0, "no fork across the restart");
}

/// A cut seals n-of-n under the lock and every seat prunes to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_seals_under_the_lock() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], _) = found_trio(tmp.path(), &url).await;
    lock_on(&[&mara, &walter, &dora], true).await;
    let names = ["mara", "walter", "dora"];
    burst(&[&mara, &walter, &dora], &names, "c", 1, 3, 180).await;
    dora.execute(Command::ProposeCheckpoint).await.expect("cut");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    for w in [&mara, &walter, &dora] {
        loop {
            let c = chain(w).await;
            if c.first().is_some_and(|(h, _, signers)| *h == 4 && signers.len() == 3) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "the cut never sealed: {c:?}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    let forks = burst(&[&mara, &walter, &dora], &names, "d", 1, 3, 180).await;
    assert_eq!(forks, 0);
}

/// After activation one seat runs a build without the lock (restored
/// onto an older one: it signs freely, drops lock frames). The others keep
/// the lock where it can decide and go free where it cannot (§14) - every
/// height decides, every seat ends on one head.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_older_seat_after_activation_still_ends_on_one_head() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], _) = found_trio(tmp.path(), &url).await;
    lock_on(&[&mara, &walter, &dora], true).await;
    walter.__lock_cap_off(true);
    lock_on(&[&walter], false).await;
    let names = ["mara", "walter", "dora"];
    let forks = burst(&[&mara, &walter, &dora], &names, "m", 2, 6, 300).await;
    eprintln!("mixed fork_decisions={forks}");
    assert!(forks <= 3, "B6 keeps forks rare: {forks}");
}

/// The capability goes away mid-run (a seat restored onto an older
/// build), then comes back: no height is left half-run, nothing stalls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capability_that_flips_mid_run_neither_stalls_nor_forks() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], _) = found_trio(tmp.path(), &url).await;
    let all = [&mara, &walter, &dora];
    lock_on(&all, true).await;
    let names = ["mara", "walter", "dora"];
    burst(&all, &names, "f", 1, 3, 180).await;
    // proposals in flight while the old build appears
    for (w, name) in all.iter().zip(names) {
        w.execute(Command::Propose { surface: molt_core::Surface::Memory, payload: add_page(&format!("{name}/g.md"), name) })
            .await
            .expect("proposes");
    }
    walter.__lock_cap_off(true);
    let mut forks = converge(&all, 6, 300).await;
    lock_on(&[&walter], false).await;
    walter.__lock_cap_off(false);
    lock_on(&all, true).await;
    forks += burst(&all, &names, "h", 1, 9, 300).await;
    eprintln!("flip fork_decisions={forks}");
    assert!(forks <= 3, "the flip forks no more than B6: {forks}");
}

/// §4.2 under the lock, 2-of-3: dora is lost and restored with a link.
/// With walter away, mara alone does not seal and says why; once walter
/// is back, one survivor signature plus the consent seals.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_consented_restore_under_the_lock_needs_both_survivors() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], dora_phrase) = found_trio(tmp.path(), &url).await;
    lock_on(&[&mara, &walter, &dora], true).await;
    // a link minted before every seat announced carries a v1 consent: a
    // human vote, not the restore this test is about
    every_seat_announced(&[&mara, &walter, &dora]).await;
    for w in [&mara, &walter] {
        w.__seat_active_secs(0);
        w.__lock_timing(5, 3);
    }
    drop(dora);
    let ws = read_session(&walter).await.active_workspace.clone();
    let walter_dir = hard_kill(walter, &tmp.path().join("walter"), &ws).await;
    mara.execute(Command::RecoverInviteStart { member: "dora".to_string(), override_hold: false }).await.expect("mint");
    let s = wait_for(&mara, "the recovery link", |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("mint: {:?}", s.notice)).to_string();
    let rejoiner = engine(&tmp.path().join("dora-new"));
    adopt_relay(&rejoiner, &url).await;
    rejoiner
        .execute(Command::RecoverStart { link, phrase: dora_phrase, relays: Vec::new() })
        .await
        .expect("recover start");
    // mara alone: the restore is registered and waits for a second promise
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let s = status(&mara).await;
        if s.chain_sync.lock_wait == "promises 1/2 missing walter" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "no visible wait: {:?}", s.chain_sync);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(chain(&mara).await.iter().all(|(h, _, _)| *h == 0), "nothing sealed with one survivor");
    let _ = walter_dir;
    let walter = engine(&tmp.path().join("walter"));
    adopt_relay(&walter, &url).await;
    walter.__seat_active_secs(0);
    walter.__lock_timing(5, 3);
    walter.execute(Command::OpenWorkspace { id: ws }).await.expect("walter reopens");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
    loop {
        let c = chain(&mara).await;
        // the restore (proposal id 0): one survivor beside the consent, or
        // both when both accepted before the seal
        if c.iter().any(|(h, pid, signers)| *h >= 1 && *pid == 0 && (1..=2).contains(&signers.len())) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the restore never sealed: {c:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let s = wait_for(&rejoiner, "dora is back", |s| {
        (s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()) || s.notice.starts_with("recover-failed:")
    })
    .await;
    assert!(!s.notice.starts_with("recover-failed:"), "{:?}", s.notice);
    assert_eq!(status(&mara).await.chain_sync.fork_decisions, 0);
    // W10: the restored seat reads the same activation from its chain
    lock_on(&[&rejoiner], true).await;
    assert_eq!(status(&rejoiner).await.chain_sync.lock_since, status(&mara).await.chain_sync.lock_since);
}

/// An older republic turns the lock on by a vote (§8): B6 before it; the
/// sealed vote's next height is locked on every seat, also on one that
/// was away during the vote and caught up after; the bursts after it end
/// on one head without a fork decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vote_enables_the_lock_in_an_older_republic() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], _) = found_trio_as(tmp.path(), &url, false).await;
    // dora, first in the sealing line, is away during the vote: a short
    // fallback grace instead of sitting out the real 60 s
    for w in [&mara, &walter, &dora] {
        w.__lock_timing(5, 3);
    }
    lock_on(&[&mara, &walter, &dora], false).await;
    let names = ["mara", "walter", "dora"];
    burst(&[&mara, &walter, &dora], &names, "pre", 1, 3, 180).await;
    // R3: a pre-lock republic leaves no lock trace - v0.1.0 still opens it
    for (w, name) in [&mara, &walter, &dora].into_iter().zip(names) {
        let ws = read_session(w).await.active_workspace.clone();
        let dir = molt_storage::find_workspace_dir(&tmp.path().join(name), &ws).expect("workspace dir");
        assert!(!dir.join(molt_storage::CHAIN_LOCK_FILE).exists(), "{name}: no lock file");
        let version = molt_storage::read_manifest(&dir).expect("manifest").version;
        // the charter's block-v2 wall, never the lock's
        assert_eq!(version, molt_core::STORAGE_VERSION_BLOCK_V2, "{name}: manifest {version}");
        assert!(!molt_storage::read_prefs(&dir).chain_lock, "{name}: no lock marker");
    }
    // every seat announced the capability before dora goes away
    let enable = serde_json::json!({ "op": "set_features", "value": "chain-lock memory" });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match mara.execute(Command::Propose { surface: molt_core::Surface::Organization, payload: enable.clone() }).await {
            Ok(_) => break,
            Err(e) => assert!(tokio::time::Instant::now() < deadline, "the vote was never put up: {e}"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let ws = read_session(&dora).await.active_workspace.clone();
    let _dir = hard_kill(dora, &tmp.path().join("dora"), &ws).await;
    // the fallback waits until dora reads as silent
    let deadline = tokio::time::Instant::now() + Duration::from_secs(molt_engine::SILENT_AFTER_SECS + 120);
    while !status(&mara).await.chain_sync.lock_active {
        approve_open(&walter).await;
        assert!(tokio::time::Instant::now() < deadline, "the enabling vote never sealed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let since = status(&mara).await.chain_sync.lock_since;
    assert!(since > 1, "locked from the height after the vote: {since}");
    lock_on(&[&walter], true).await;
    assert_eq!(status(&walter).await.chain_sync.lock_since, since);
    let dora = engine(&tmp.path().join("dora"));
    dora.__lock_timing(5, 3);
    adopt_relay(&dora, &url).await;
    dora.execute(Command::OpenWorkspace { id: ws }).await.expect("dora reopens");
    lock_on(&[&dora], true).await;
    assert_eq!(status(&dora).await.chain_sync.lock_since, since, "the seat that was away agrees");
    let forks = burst(&[&mara, &walter, &dora], &names, "post", 1, 7, 300).await;
    assert_eq!(forks, 0, "no fork under the lock");
}

/// Review R10: a seat restored after the others announced learns their
/// capabilities within seconds (it asks; they answer with their
/// declaration), so it approves the enabling vote - no 6 h repeat, no
/// restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restored_seat_learns_every_capability_and_approves_the_enabling_vote() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], dora_phrase) = found_trio_as(tmp.path(), &url, false).await;
    every_seat_announced(&[&mara, &walter, &dora]).await;
    for w in [&mara, &walter] {
        w.__seat_active_secs(0);
    }
    drop(dora);
    mara.execute(Command::RecoverInviteStart { member: "dora".to_string(), override_hold: false }).await.expect("mint");
    let s = wait_for(&mara, "the recovery link", |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("mint: {:?}", s.notice)).to_string();
    let dora = engine(&tmp.path().join("dora-new"));
    adopt_relay(&dora, &url).await;
    dora.execute(Command::RecoverStart { link, phrase: dora_phrase, relays: Vec::new() }).await.expect("recover start");
    let s = wait_for(&dora, "dora is back", |s| {
        (s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()) || s.notice.starts_with("recover-failed:")
    })
    .await;
    assert!(!s.notice.starts_with("recover-failed:"), "{:?}", s.notice);

    let enable = serde_json::json!({ "op": "set_features", "value": "chain-lock memory" });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match mara.execute(Command::Propose { surface: molt_core::Surface::Organization, payload: enable.clone() }).await {
            Ok(_) => break,
            Err(e) => assert!(tokio::time::Instant::now() < deadline, "the vote was never put up: {e}"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // the restored seat's approval is the one that counts here
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut last = String::new();
    loop {
        let Reply::Proposals { proposals, .. } = dora.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") else {
            panic!("proposals");
        };
        if let Some(p) = proposals.iter().find(|p| p.state == ProposalState::Proposed) {
            match dora.execute(Command::Approve { proposal: p.id, note: None }).await {
                Ok(_) => break,
                Err(e) => last = e.to_string(),
            }
        }
        assert!(tokio::time::Instant::now() < deadline, "the restored seat never approved: {last}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    lock_on(&[&mara, &walter, &dora], true).await;

    // a restarted coordinator mints a v2-consent link at once: the
    // capabilities it learned survive the restart
    let ws = read_session(&mara).await.active_workspace.clone();
    let _dir = hard_kill(mara, &tmp.path().join("mara"), &ws).await;
    let mara = engine(&tmp.path().join("mara"));
    adopt_relay(&mara, &url).await;
    mara.execute(Command::OpenWorkspace { id: ws }).await.expect("mara reopens");
    mara.__seat_active_secs(0);
    mara.execute(Command::RecoverInviteStart { member: "walter".to_string(), override_hold: false }).await.expect("mint");
    let s = wait_for(&mara, "the recovery link", |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("mint: {:?}", s.notice));
    let invite = molt_engine::RecoveryInvite::parse(link).expect("a link");
    assert!(invite.consent_anchor.is_some(), "a v2 consent right after the restart");
}

/// Review R1, end to end over relays: the lock chose a restore (its
/// leader accepted and stopped), then the run was cancelled and the
/// coordinator withdrew the card. The chosen value seals anyway; the
/// coordinator reports it and does not re-key; the next height decides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_chosen_restore_seals_after_its_withdrawal_and_is_reported() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], dora_phrase) = found_trio(tmp.path(), &url).await;
    lock_on(&[&mara, &walter, &dora], true).await;
    every_seat_announced(&[&mara, &walter, &dora]).await;
    // dora lost: mara (first in the line) leads, accepts and stops;
    // walter coordinates
    for w in [&mara, &walter] {
        w.__seat_active_secs(0);
        w.__lock_timing(15, 3);
    }
    drop(dora);
    mara.__lock_stop_after_own_accept();
    let epoch = status(&walter).await.mls_epoch;
    walter.execute(Command::RecoverInviteStart { member: "dora".to_string(), override_hold: false }).await.expect("mint");
    let s = wait_for(&walter, "the recovery link", |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("mint: {:?}", s.notice)).to_string();
    let rejoiner = engine(&tmp.path().join("dora-new"));
    adopt_relay(&rejoiner, &url).await;
    rejoiner.execute(Command::RecoverStart { link, phrase: dora_phrase, relays: Vec::new() }).await.expect("recover start");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while !mara.__lock_stopped() {
        assert!(tokio::time::Instant::now() < deadline, "mara never led the restore");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // walter accepts once his settle passed: chosen (both survivors, H2);
    // his seal waits a grace (15 s) as a learner, and the withdrawal
    // lands inside it
    tokio::time::sleep(Duration::from_secs(7)).await;
    rejoiner.execute(Command::RecoverCancel).await.expect("cancel");
    drop(rejoiner);
    let ws = read_session(&mara).await.active_workspace.clone();
    let _dir = hard_kill(mara, &tmp.path().join("mara"), &ws).await;
    let mara = engine(&tmp.path().join("mara"));
    adopt_relay(&mara, &url).await;
    mara.__seat_active_secs(0);
    mara.__lock_timing(15, 3);
    mara.execute(Command::OpenWorkspace { id: ws }).await.expect("mara reopens");

    let s = wait_for_secs(&walter, "the coordinator's report", 180, |s| s.notice == "restore-sealed-after-withdrawal:dora").await;
    assert_eq!(s.notice, "restore-sealed-after-withdrawal:dora");
    assert!(chain(&walter).await.iter().any(|(h, pid, _)| *h == 1 && *pid == 0), "the restore sealed at 1");
    assert_eq!(status(&walter).await.mls_epoch, epoch, "no re-key for the dead run");
    let forks = burst(&[&mara, &walter], &["mara", "walter"], "after", 1, 2, 180).await;
    assert_eq!(forks, 0);
}

/// G: the lock ships dark. A founding with this build ratifies the
/// features v0.1.0 does, the enabling vote is refused with the reason, and
/// a long run writes nothing lock-related - no file, no version 4, no
/// marker - so v0.1.0 still opens every workspace.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lock_is_dark_in_this_build() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], _) = found_trio_with(tmp.path(), &url, false, false).await;
    for w in [&mara, &walter, &dora] {
        assert_eq!(status(w).await.features, vec!["block-v2".to_string(), "memory".to_string()], "a charter without the lock");
        assert!(!status(w).await.chain_sync.lock_active);
    }
    let names = ["mara", "walter", "dora"];
    burst(&[&mara, &walter, &dora], &names, "dark", 2, 6, 240).await;
    let enable = serde_json::json!({ "op": "set_features", "value": "chain-lock memory" });
    let err = mara
        .execute(Command::Propose { surface: molt_core::Surface::Organization, payload: enable })
        .await
        .expect_err("refused");
    assert!(err.to_string().contains("Strict Order Mode is not available in this build"), "{err}");
    for (w, name) in [&mara, &walter, &dora].into_iter().zip(names) {
        let ws = read_session(w).await.active_workspace.clone();
        let dir = molt_storage::find_workspace_dir(&tmp.path().join(name), &ws).expect("workspace dir");
        assert!(!dir.join(molt_storage::CHAIN_LOCK_FILE).exists(), "{name}: no lock file");
        let version = molt_storage::read_manifest(&dir).expect("manifest").version;
        // the charter's block-v2 wall, never the lock's
        assert_eq!(version, molt_core::STORAGE_VERSION_BLOCK_V2, "{name}: manifest {version}");
        assert!(!molt_storage::read_prefs(&dir).chain_lock, "{name}: no lock marker");
    }
}

/// A-F2: no seat enters a republic in Strict Order Mode on a build
/// without it - the coordinator refuses the restore with the reason, the
/// rejoiner is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejoiner_on_a_build_without_the_mode_is_refused() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], dora_phrase) = found_trio(tmp.path(), &url).await;
    lock_on(&[&mara, &walter, &dora], true).await;
    every_seat_announced(&[&mara, &walter, &dora]).await;
    mara.__seat_active_secs(0);
    drop(dora);
    mara.execute(Command::RecoverInviteStart { member: "dora".to_string(), override_hold: false }).await.expect("mint");
    let s = wait_for(&mara, "the recovery link", |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("mint: {:?}", s.notice)).to_string();
    let rejoiner = engine(&tmp.path().join("dora-old"));
    rejoiner.__lock_cap_off(true);
    adopt_relay(&rejoiner, &url).await;
    rejoiner.execute(Command::RecoverStart { link, phrase: dora_phrase, relays: Vec::new() }).await.expect("recover start");
    let s = wait_for(&rejoiner, "the refusal", |s| s.notice.starts_with("recover-failed:") || s.notice.starts_with("recovered:")).await;
    assert!(s.notice.contains("needs a newer build"), "{:?}", s.notice);
    let _ = walter;
}

/// Mint a recovery link for `member` on `w`.
async fn mint_link(w: &WalletHandle, member: &str) -> String {
    w.execute(Command::RecoverInviteStart { member: member.to_string(), override_hold: false }).await.expect("mint");
    let s = wait_for(w, "the recovery link", |s| s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")).await;
    s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("mint: {:?}", s.notice)).to_string()
}

/// Approve every open `set_features` vote (not the restore card).
async fn approve_features(w: &WalletHandle) {
    let Reply::Proposals { proposals, .. } = w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") else {
        panic!("list_proposals answers Reply::Proposals");
    };
    let features = |p: &molt_core::ProposalView| p.payload.get("op").and_then(serde_json::Value::as_str) == Some("set_features");
    for p in proposals.into_iter().filter(|p| features(p) && p.state == ProposalState::Proposed && !p.approved_by_me) {
        let _ = w.execute(Command::Approve { proposal: p.id, note: None }).await;
    }
}

/// Item 7, the schedule: dora's restore card opens from a build without
/// the mode while the mode is off; the enabling vote seals while the card
/// waits (the race, staged: the guard that holds the vote while a restore
/// is open is skipped); the card then seals under the mode. The
/// coordinator does not welcome that device and both sides are told. The
/// updated device's retry of the SAME link is outdated (its anchor is in
/// the chain); a new link brings it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_without_the_mode_is_not_welcomed_and_comes_back_on_a_new_link() {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([mara, walter, dora], dora_phrase) = found_trio_as(tmp.path(), &url, false).await;
    every_seat_announced(&[&mara, &walter, &dora]).await;
    for w in [&mara, &walter] {
        w.__lock_timing(5, 3);
        w.__lock_ignore_open_restore();
        w.__seat_active_secs(0);
        w.__hold_restore_seals(true);
    }
    drop(dora);
    let link = mint_link(&mara, "dora").await;
    let old = engine(&tmp.path().join("dora-device"));
    old.__lock_cap_off(true);
    adopt_relay(&old, &url).await;
    old.execute(Command::RecoverStart { link: link.clone(), phrase: dora_phrase.clone(), relays: Vec::new() })
        .await
        .expect("recover start");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let Reply::Proposals { proposals, .. } = mara.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") else {
            panic!("proposals");
        };
        if proposals.iter().any(|p| p.state == ProposalState::Proposed && p.payload.get("op").and_then(serde_json::Value::as_str) == Some("restore_member")) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the restore card never opened");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // the enabling vote seals while the card waits
    let enable = serde_json::json!({ "op": "set_features", "value": "chain-lock memory" });
    mara.execute(Command::Propose { surface: molt_core::Surface::Organization, payload: enable }).await.expect("the vote");
    // the seal waits until the dropped dora, first in the sealing line, reads as silent
    let deadline = tokio::time::Instant::now() + Duration::from_secs(molt_engine::SILENT_AFTER_SECS + 120);
    while !status(&mara).await.chain_sync.lock_active {
        approve_features(&walter).await;
        assert!(tokio::time::Instant::now() < deadline, "the enabling vote never sealed");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(chain(&mara).await.iter().all(|(h, pid, _)| *h == 0 || *pid != 0), "the restore is still open");
    // walter must hold the enabling block before its seal lets go, or it
    // seals the restore at that same height and the tie-break picks one
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !status(&walter).await.chain_sync.lock_active {
        assert!(tokio::time::Instant::now() < deadline, "walter never got the enabling block");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // the held seal lets go: the card seals under the mode
    for w in [&mara, &walter] {
        w.__hold_restore_seals(false);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
    let s = loop {
        approve_open(&walter).await;
        let s = read_session(&mara).await;
        if s.notice == "restore-unwelcomed:dora" {
            break s;
        }
        assert!(tokio::time::Instant::now() < deadline, "no unwelcomed report: {:?}", s.notice);
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert_eq!(s.notice, "restore-unwelcomed:dora");
    let s = wait_for(&old, "the refusal", |s| s.notice.starts_with("recover-failed:") || s.notice.starts_with("recovered:")).await;
    assert!(s.notice.contains("needs a newer build"), "{:?}", s.notice);
    // the device updates and retries the same link: outdated
    drop(old);
    let updated = engine(&tmp.path().join("dora-device"));
    adopt_relay(&updated, &url).await;
    updated.execute(Command::RecoverStart { link, phrase: dora_phrase.clone(), relays: Vec::new() }).await.expect("retry");
    let s = wait_for(&updated, "the retry's answer", |s| s.notice.starts_with("recover-failed:") || s.notice.starts_with("recovered:")).await;
    assert!(s.notice.contains("link outdated"), "{:?}", s.notice);
    drop(updated);
    // a new link brings it back
    let link = mint_link(&mara, "dora").await;
    let updated = engine(&tmp.path().join("dora-device"));
    adopt_relay(&updated, &url).await;
    updated.execute(Command::RecoverStart { link, phrase: dora_phrase, relays: Vec::new() }).await.expect("new link");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        approve_open(&walter).await;
        let s = read_session(&updated).await;
        if s.screen == molt_core::Screen::Main && !s.workspaces.is_empty() {
            break;
        }
        assert!(!s.notice.starts_with("recover-failed:"), "{:?}", s.notice);
        assert!(tokio::time::Instant::now() < deadline, "the updated device never came back: {:?}", s.notice);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    lock_on(&[&updated], true).await;
    assert_eq!(status(&mara).await.chain_sync.fork_decisions, 0);
}
