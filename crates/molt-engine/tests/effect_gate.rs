// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **The effect gate end to end** (`docs_archive/chain/effect_gate_plan.md` §7,
//! G7): real engines over one relay, real forks, real restarts. A block
//! stays above F while a seat is not heard; a fork is staged one way only
//! (the seats that seal the gated block hear the others, never the other
//! way round), and the rival at its height is chosen among several cards
//! so that it wins - or loses - the tie-break.

mod common;
mod file_support;
mod vault_support;

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::{eventually, final_height, relay, status, throughout};
use molt_core::vault::VaultGrantState;
use molt_core::{ChainBlock, ChainBlockView, ChainChange, Command, ProposalFilter, ProposalState, Reply, Surface};
use molt_engine::WalletHandle;
use vault_support::{approve_card, proposed, read_session, wait_vault};

const TEXT: &str = "amber-falcon-31";

// ---- the vault's own log lines, the only place an answer is visible as sent

static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct Tap;

impl std::io::Write for Tap {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut log) = LOG.lock() {
            log.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn tap() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("molt_engine::vault=info"))
        .with_ansi(false)
        .with_writer(|| Tap)
        .try_init();
}

/// Lines logged with `what` for `grant_id` (ids are unique per test).
fn logged(what: &str, grant_id: &str) -> usize {
    let log = LOG.lock().map(|l| String::from_utf8_lossy(&l).into_owned()).unwrap_or_default();
    log.lines().filter(|l| l.contains(what) && l.contains(grant_id)).count()
}

// ---- the chain as the engines serve it

async fn blocks(w: &WalletHandle) -> Vec<ChainBlockView> {
    let Reply::Chain { blocks, .. } = w.execute(Command::ReadChain).await.expect("read chain") else {
        panic!("read_chain answers Reply::Chain");
    };
    blocks
}

async fn block_at(w: &WalletHandle, height: u64) -> Option<ChainBlockView> {
    blocks(w).await.into_iter().find(|b| b.height == height && !b.hash.is_empty())
}

async fn block_of(w: &WalletHandle, proposal: u64) -> Option<ChainBlockView> {
    blocks(w).await.into_iter().find(|b| b.proposal_id == proposal && !b.hash.is_empty())
}

/// The block that applied `proposal`, once every seat in `on` holds it.
async fn sealed_on(on: &[&WalletHandle], proposal: u64) -> ChainBlockView {
    let mut found = None;
    for w in on {
        eventually("the block on every seat", 90, || async { block_of(w, proposal).await.is_some() }).await;
        found = block_of(w, proposal).await;
    }
    found.expect("a block")
}

/// The republic id, from `name`'s genesis on disk (closed and reopened).
async fn republic_id(root: &Path, w: &WalletHandle, name: &str) -> String {
    let id = read_session(w).await.active_workspace.clone();
    w.execute(Command::CloseWorkspace).await.expect("close");
    let dir = molt_storage::find_workspace_dir(&root.join(name), &id).expect("dir");
    let rid = {
        let (ws, _) = molt_storage::open_workspace(&dir).expect("open");
        let (_, chain) = ws.read_chain().expect("chain");
        match &chain.first().expect("a genesis").change {
            ChainChange::Genesis { republic_id, .. } => republic_id.clone(),
            other => panic!("not a genesis: {other:?}"),
        }
    };
    w.execute(Command::OpenWorkspace { id: id.clone() }).await.expect("reopen");
    vault_support::wait_for(w, "back in", |s| s.active_workspace == id).await;
    rid
}

/// The identity a block applying `proposal` would have at `height` on
/// `prev` (block-v2: no signer set).
fn block_id(rid: &str, height: u64, prev: &str, proposal: u64, surface: Surface, payload: &serde_json::Value) -> String {
    let block = ChainBlock {
        height,
        prev: prev.to_string(),
        change: ChainChange::Applied { proposal_id: proposal, surface, payload: payload.clone() },
        sigs: Vec::new(),
    };
    molt_storage::content_hash(&molt_core::chain::block_id_bytes(rid, &block))
}

fn surface_of(b: &ChainBlockView) -> Surface {
    *Surface::ALL.iter().find(|s| s.as_str() == b.surface).expect("a known surface")
}

/// Card `id` on `w` - its state and stored payload - by id, whatever the
/// number of cards before it.
async fn card(w: &WalletHandle, id: u64) -> Option<(ProposalState, serde_json::Value)> {
    let cmd = Command::ListProposals {
        filter: ProposalFilter::All,
        limit: 1,
        cursor: id.checked_sub(1),
        with_texts: false,
        surface: None,
    };
    let Reply::Proposals { proposals, .. } = w.execute(cmd).await.expect("list") else {
        panic!("list_proposals answers Reply::Proposals");
    };
    proposals.into_iter().find(|p| p.id.0 == id).map(|p| (p.state, p.payload))
}

/// `proposer` proposes `set_name` cards until one would seal at `of`'s
/// height and `prev` with an identity below (`win`) or above `of`'s;
/// `approver` makes that one m, the others are withdrawn. The rival's
/// proposal id, once the approver holds it.
async fn seal_rival(proposer: &WalletHandle, approver: &WalletHandle, rid: &str, of: &ChainBlockView, win: bool) -> u64 {
    assert_eq!(
        block_id(rid, of.height, &of.prev, of.proposal_id, surface_of(of), &of.payload),
        of.hash,
        "the predicted identity is the served one"
    );
    // the prediction holds only on `of.prev` as the head of both seats
    for w in [proposer, approver] {
        eventually("both rival seats on the block's base", 90, || async {
            let bs = blocks(w).await;
            let top = bs.iter().filter(|b| !b.hash.is_empty()).map(|b| b.height).max();
            top == Some(of.height - 1) && bs.iter().any(|b| b.height == of.height - 1 && b.hash == of.prev)
        })
        .await;
    }
    let mut tried = Vec::new();
    // a winner must hash below `of`: n tries miss in about 1 of n+1 runs
    for i in 0..1024 {
        let payload = serde_json::json!({ "op": "set_name", "value": format!("r{i}") });
        let id = proposed(
            proposer
                .execute(Command::Propose { surface: Surface::Organization, payload })
                .await
                .expect("propose a rival"),
        );
        let stored = match card(proposer, id.0).await {
            Some((ProposalState::Proposed, stored)) => stored,
            // gone or closed before it was read: it cannot seal, try the next
            Some((ProposalState::Rejected, _)) | None => {
                tried.push((id.0, "gone".to_string()));
                continue;
            }
            Some((state, _)) => panic!("rival {} {state} before any approval: {tried:?}", id.0),
        };
        let rival = block_id(rid, of.height, &of.prev, id.0, Surface::Organization, &stored);
        tried.push((id.0, rival[..8].to_string()));
        if (rival < of.hash) == win {
            approve_card(approver, Surface::Organization, id).await;
            let b = sealed_on(&[approver], id.0).await;
            assert_eq!((b.height, &b.hash), (of.height, &rival), "the rival sealed where predicted");
            return id.0;
        }
        match proposer.execute(Command::Withdraw { proposal: id, note: None }).await {
            Ok(_) | Err(molt_core::MoltError::AlreadyTerminal(..)) => {}
            Err(e) => panic!("withdraw {}: {e}", id.0),
        }
    }
    panic!("no rival among 1024 cards against {}: {tried:?}", &of.hash[..8]);
}

/// Four seats a, b, c, d at 2-of-4, every seal grace 2 s, and the
/// republic id.
async fn four(root: &Path, url: &str, features: &[&str]) -> ([WalletHandle; 4], String) {
    let all = vault_support::found_n_pre_lock(root, url, 4, 2, features).await;
    for w in &all {
        w.__lock_timing(2, 1);
    }
    let rid = republic_id(root, &all[3], "d").await;
    let four: [WalletHandle; 4] = all.try_into().unwrap_or_else(|_| panic!("four seats"));
    (four, rid)
}

/// c and d stop hearing a and b; a and b still hear them. c and d seal
/// on the pre-D1 clock, or no rival would ever seal.
fn one_way(c: &WalletHandle, d: &WalletHandle) {
    c.__cut_off(&["a", "b"]);
    d.__cut_off(&["a", "b"]);
    c.__clock_fallback(true);
    d.__clock_fallback(true);
}

fn heal(all: &[&WalletHandle]) {
    for w in all {
        w.__cut_off(&[]);
        w.__clock_fallback(false);
    }
}

async fn displaced_on(w: &WalletHandle, block: &ChainBlockView, rival: u64) {
    eventually("the rival displaced the block", 90, || async {
        block_at(w, block.height).await.is_some_and(|b| b.proposal_id == rival)
    })
    .await;
}

// ---- vault

/// `proposer` proposes reader `reader` for `sid`, `approver` approves:
/// `(proposal, grant_id)`.
async fn grant(proposer: &WalletHandle, approver: &WalletHandle, sid: &str, reader: &str) -> (u64, String) {
    let id = proposed(
        proposer
            .execute(Command::VaultGrant { secret_id: sid.to_string(), reader: reader.to_string() })
            .await
            .expect("grant proposed"),
    );
    let v = wait_vault(approver, "the grant card", |v| v.grants.iter().any(|g| g.proposal == Some(id.0))).await;
    let gid = v.grants.iter().find(|g| g.proposal == Some(id.0)).expect("card").grant_id.clone();
    approver.execute(Command::Approve { proposal: id, note: None }).await.expect("grant approved");
    (id.0, gid)
}

async fn committed(w: &WalletHandle, gid: &str) {
    wait_vault(w, "the grant committed", |v| {
        v.grants.iter().any(|g| g.grant_id == gid && g.state == VaultGrantState::Committed)
    })
    .await;
}

/// The reader's valid shares (its own counts), asking the holders again.
async fn have(w: &WalletHandle, sid: &str) -> u8 {
    match w.execute(Command::VaultRead { secret_id: sid.to_string() }).await.expect("read") {
        Reply::VaultPending { have, .. } => have,
        Reply::VaultText { .. } => u8::MAX,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn reopen(w: &WalletHandle, id: &str) {
    w.execute(Command::OpenWorkspace { id: id.to_string() }).await.expect("reopen");
    vault_support::wait_for(w, "back in", |s| s.active_workspace == id).await;
}

async fn close(w: &WalletHandle) -> String {
    let id = read_session(w).await.active_workspace.clone();
    w.execute(Command::CloseWorkspace).await.expect("close");
    id
}

// ---- G1

/// G1: a reopened seat that hears nobody keeps the F it reached (§7.5);
/// F rises only to the LOWEST report: a seat left behind holds it at its
/// own height while the others move on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reopen_keeps_f_and_f_rises_to_the_lowest_report() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, _) = common::found_seats(tmp.path(), &url, &["petra", "walter", "dora"], 2).await;
    let [petra, walter, dora]: [WalletHandle; 3] = seats.try_into().unwrap_or_else(|_| panic!("three seats"));
    let page = |path: &str| serde_json::json!({ "op": "wiki_patch", "value": common::wiki_add(path, "one"), "summary": "+1" });
    let id = proposed(petra.execute(Command::Propose { surface: Surface::Memory, payload: page("a") }).await.expect("propose"));
    approve_card(&walter, Surface::Memory, id).await;
    let first = sealed_on(&[&petra, &walter, &dora], id.0).await.height;

    eventually("F reached on dora", 30, || async {
        petra.__beacon_now();
        walter.__beacon_now();
        final_height(&dora).await >= first
    })
    .await;
    dora.__cut_off(&["petra", "walter"]);
    let ws = close(&dora).await;
    reopen(&dora, &ws).await;
    throughout("no report: the reopen keeps the reached F", 3, || async {
        let s = status(&dora).await.chain_sync;
        s.final_height == first && s.final_wait.is_empty()
    })
    .await;
    dora.__cut_off(&[]);

    walter.__cut_off(&["petra", "dora"]);
    let id = proposed(petra.execute(Command::Propose { surface: Surface::Memory, payload: page("b") }).await.expect("propose"));
    approve_card(&dora, Surface::Memory, id).await;
    let second = sealed_on(&[&petra, &dora], id.0).await.height;
    throughout("walter's report holds F", 3, || async {
        walter.__beacon_now();
        let s = status(&petra).await.chain_sync;
        s.final_height == first && s.final_wait == ["walter"]
    })
    .await;
    walter.__cut_off(&[]);
    eventually("F follows walter", 60, || async {
        walter.__beacon_now();
        final_height(&petra).await >= second
    })
    .await;
    eprintln!("secs={}", started.elapsed().as_secs());
}

/// G1: c and d sealed a rival at the block's height that LOSES the
/// tie-break; their reports name a block a does not hold, so F on a stays
/// below the block until they come over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seat_on_another_branch_holds_f() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([a, b, c, d], rid) = four(tmp.path(), &url, &["memory"]).await;
    one_way(&c, &d);
    let payload = serde_json::json!({ "op": "set_name", "value": "one" });
    let id = proposed(a.execute(Command::Propose { surface: Surface::Organization, payload }).await.expect("propose"));
    approve_card(&b, Surface::Organization, id).await;
    let block = sealed_on(&[&a, &b], id.0).await;
    seal_rival(&c, &d, &rid, &block, false).await;
    throughout("the other branch holds F below the block", 4, || async {
        c.__beacon_now();
        d.__beacon_now();
        let s = status(&a).await.chain_sync;
        s.final_height < block.height && s.final_wait.iter().any(|m| m == "c") && s.final_wait.iter().any(|m| m == "d")
    })
    .await;
    assert_eq!(block_at(&a, block.height).await.map(|b| b.proposal_id), Some(id.0), "a kept its block");
    heal(&[&c, &d]);
    eventually("c and d come over, F passes the block", 90, || async {
        c.__beacon_now();
        d.__beacon_now();
        final_height(&a).await >= block.height
    })
    .await;
    eprintln!("secs={}", started.elapsed().as_secs());
}

/// A v2 recovery link needs every seat's capabilities.
async fn announced(nodes: &[&WalletHandle]) {
    for w in nodes {
        eventually("every seat announced", 30, || async {
            matches!(w.execute(Command::ReadMirror).await, Ok(Reply::Mirror(v)) if v.members.iter().all(|m| m.known))
        })
        .await;
    }
}

/// G1 keystone: cai's seat is restored on a new device while ben does not
/// hear it. F on ben keeps the height the old device showed (field run
/// v0.1.6: it fell to 0) and waits for cai above it, also while the new
/// device's report reaches ana; once ben hears the new device, its fresh
/// report carries F past the restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restored_seat_holds_f_until_its_new_device_reports() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, phrases) = common::found_seats(tmp.path(), &url, &["ana", "ben", "cai"], 2).await;
    let [ana, ben, cai]: [WalletHandle; 3] = seats.try_into().unwrap_or_else(|_| panic!("three seats"));
    announced(&[&ana, &ben, &cai]).await;
    for w in [&ana, &ben, &cai] {
        w.__seat_active_secs(0);
    }
    let payload = serde_json::json!({ "op": "wiki_patch", "value": common::wiki_add("a", "one"), "summary": "+1" });
    let id = proposed(ana.execute(Command::Propose { surface: Surface::Memory, payload }).await.expect("propose"));
    approve_card(&ben, Surface::Memory, id).await;
    let shown = sealed_on(&[&ana, &ben, &cai], id.0).await.height;
    eventually("the old device's report carries F on ben", 30, || async {
        cai.__beacon_now();
        final_height(&ben).await >= shown
    })
    .await;

    close(&cai).await;
    ben.__cut_off(&["cai"]);
    ana.execute(Command::RecoverInviteStart { member: "cai".to_string(), override_hold: false }).await.expect("mint");
    let s = common::wait_for(&ana, "the link", |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("{:?}", s.notice)).to_string();
    let fresh = common::engine(&tmp.path().join("cai-new"));
    common::adopt_relay(&fresh, &url).await;
    fresh.execute(Command::RecoverStart { link, phrase: phrases[1].clone(), relays: Vec::new() }).await.expect("recover");
    let s = common::wait_for_secs(&fresh, "the restored republic", 120, |s| {
        (s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()) || s.notice.starts_with("recover-failed:")
    })
    .await;
    assert!(!s.notice.starts_with("recover-failed:"), "{:?}", s.notice);
    let restore = |w: &WalletHandle| {
        let w = w.clone();
        async move {
            blocks(&w).await.into_iter().find(|b| b.height > shown && b.kind == "membership" && b.payload.to_string().contains("cai"))
        }
    };
    eventually("the restore on ben", 90, || async { restore(&ben).await.is_some() }).await;
    let restored = restore(&ben).await.expect("the restore").height;

    eventually("ben waits for the new device above what it reached", 60, || async {
        let s = status(&ben).await.chain_sync;
        s.final_height >= shown && s.final_height < restored && s.final_wait.iter().any(|m| m == "cai")
    })
    .await;
    eventually("ana, hearing the new device, passes the restore", 60, || async {
        fresh.__beacon_now();
        final_height(&ana).await >= restored
    })
    .await;
    // the new device reports within seconds (as ana just showed), beaconing on every look
    throughout("unheard, the restored seat holds F on ben, never below the reached", 6, || async {
        fresh.__beacon_now();
        let s = status(&ben).await.chain_sync;
        s.final_height >= shown && s.final_height < restored && s.final_wait.iter().any(|m| m == "cai")
    })
    .await;

    ben.__cut_off(&[]);
    eventually("the new device's report carries F on ben past the restore", 90, || async {
        fresh.__beacon_now();
        final_height(&ben).await >= restored
    })
    .await;
    eprintln!("secs={}", started.elapsed().as_secs());
}

// ---- G2

/// G2 keystone: a and b seal a grant to a while c and d do not hear
/// them; neither the commit nor a's asks get b's share out. A rival from
/// c and d displaces the grant on a and b; it re-seals one height up and
/// still waits for c and d. Healed, F passes and a reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_grant_never_sends_a_share() {
    tap();
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([a, b, c, d], rid) = four(tmp.path(), &url, &["vault"]).await;
    // d deposits: a, b and c hold the shares
    let sid = vault_support::deposited(&[d.clone(), c.clone(), a.clone(), b.clone()], TEXT).await;
    one_way(&c, &d);
    let (pid, gid) = grant(&b, &a, &sid, "a").await;
    committed(&a, &gid).await;
    committed(&b, &gid).await;
    let block = sealed_on(&[&a, &b], pid).await;
    throughout("not final: no answer on commit or on ask", 3, || async {
        have(&a, &sid).await == 1 && logged("vault: answered", &gid) == 0 && final_height(&b).await < block.height
    })
    .await;

    let rival = seal_rival(&c, &d, &rid, &block, true).await;
    displaced_on(&b, &block, rival).await;
    displaced_on(&a, &block, rival).await;
    eventually("the grant re-seals above the rival", 60, || async {
        block_of(&b, pid).await.is_some_and(|x| x.height > block.height)
    })
    .await;
    committed(&a, &gid).await;
    // one ask round (10 s) and more
    throughout("displaced, re-sealed, still not final: no answer", 12, || async {
        have(&a, &sid).await == 1 && logged("vault: answered", &gid) == 0
    })
    .await;

    heal(&[&c, &d]);
    let healed = Instant::now();
    assert_eq!(vault_support::read_text(&a, &sid).await, TEXT);
    eprintln!("secs={} answered_after_heal_ms={}", started.elapsed().as_secs(), healed.elapsed().as_millis());
}

/// G2: d is away when the grant commits, then b shuts down: the pending
/// grant is answered after b's restart once F passes - and an answered
/// grant is not answered again after the next restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_survives_restarts_answered_exactly_once() {
    tap();
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let all = vault_support::found_n_pre_lock(tmp.path(), &url, 4, 2, &["vault"]).await;
    let [a, b, c, d]: [WalletHandle; 4] = all.clone().try_into().unwrap_or_else(|_| panic!("four seats"));
    // d deposits and goes away: a, b and c hold the shares, b and c answer reader a
    let sid = vault_support::deposited(&[d.clone(), c.clone(), a.clone(), b.clone()], TEXT).await;
    let ws_d = close(&d).await;
    let (pid, gid) = grant(&b, &a, &sid, "a").await;
    committed(&a, &gid).await;
    committed(&b, &gid).await;
    let height = sealed_on(&[&a, &b, &c], pid).await.height;
    throughout("d away: nothing answered", 3, || async {
        have(&a, &sid).await == 1 && logged("vault: answered", &gid) == 0
    })
    .await;
    let ws_b = close(&b).await;
    reopen(&d, &ws_d).await;
    reopen(&b, &ws_b).await;
    let back = Instant::now();
    assert_eq!(vault_support::read_text(&a, &sid).await, TEXT);
    eprintln!("answered_after_restart_ms={}", back.elapsed().as_millis());

    // b and c answer once each (the sweep, at the latest one beat after F)
    eventually("both holders answered", 45, || async { logged("vault: answered", &gid) >= 2 }).await;
    let sent = logged("vault: answered", &gid);
    close(&b).await;
    reopen(&b, &ws_b).await;
    eventually("F passes the grant on b again", 30, || async { final_height(&b).await >= height }).await;
    // past one presence beat (30 s), the sweep's turn
    throughout("an answered grant is not answered again", 32, || async { logged("vault: answered", &gid) == sent }).await;
    eprintln!("secs={}", started.elapsed().as_secs());
}

// ---- G6 (the vault's part)

/// G6: with d silent, b's status names d in `final_wait`, and
/// `release_effects` fires b's one waiting answer, once (c, unreleased,
/// still waits).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_release_fires_the_waiting_answer_once() {
    tap();
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let all = vault_support::found_n_pre_lock(tmp.path(), &url, 4, 2, &["vault"]).await;
    let [a, b, c, d]: [WalletHandle; 4] = all.try_into().unwrap_or_else(|_| panic!("four seats"));
    let sid = vault_support::deposited(&[d.clone(), c.clone(), a.clone(), b.clone()], TEXT).await;
    close(&d).await;
    let (pid, gid) = grant(&b, &a, &sid, "a").await;
    committed(&b, &gid).await;
    let height = sealed_on(&[&a, &b, &c], pid).await.height;
    eventually("b waits for d alone", 30, || async {
        let s = status(&b).await.chain_sync;
        s.final_wait == ["d"] && s.final_height < height
    })
    .await;
    assert_eq!(have(&a, &sid).await, 1, "nothing answered before the release");
    for want in [1, 0] {
        match b.execute(Command::ReleaseEffects).await.expect("release") {
            Reply::Released { count } => assert_eq!(count, want),
            other => panic!("unexpected: {other:?}"),
        }
    }
    assert_eq!(vault_support::read_text(&a, &sid).await, TEXT);
    assert_eq!(logged("vault_answer=released", &gid), 1, "released once");
    assert_eq!(logged("vault: answered", &gid), 1, "sent once");
    eprintln!("secs={}", started.elapsed().as_secs());
}

// ---- G3

fn mirror_pieces(root: &Path, ws: &str, id: molt_core::MessageId) -> usize {
    std::fs::read_dir(root.join("mirror").join(ws).join(id.to_string())).map_or(0, Iterator::count)
}

fn shares_path(root: &Path, name: &str, ws: &str, id: molt_core::MessageId) -> bool {
    let dir = molt_storage::find_workspace_dir(&root.join(name), ws).expect("dir");
    molt_storage::read_prefs(&dir).shared_files.contains_key(&id.to_string())
}

async fn files_vote(proposer: &WalletHandle, approver: &WalletHandle, payload: serde_json::Value) -> u64 {
    let op = payload["op"].as_str().expect("op").to_string();
    let id = proposed(
        proposer.execute(Command::Propose { surface: Surface::Files, payload }).await.expect("files proposal"),
    );
    common::approve_op(approver, &op).await;
    id.0
}

/// a's share deleted by a and b while d is away: a's path forget waits for
/// d alone. `(seats, share, a's workspace, the delete's height)`.
async fn delete_with_d_away(root: &Path, url: &str) -> ([WalletHandle; 4], molt_core::MessageId, String, u64) {
    let ([a, b, c, d], _) = four(root, url, &["memory"]).await;
    let src = root.join("a.bin");
    std::fs::write(&src, file_support::pattern(100)).expect("write source");
    let (share, _) = file_support::share(&a, &b, &src).await;
    let ws_a = read_session(&a).await.active_workspace.clone();
    eventually("a keeps the path", 30, || async { shares_path(root, "a", &ws_a, share) }).await;
    close(&d).await;
    let pid = files_vote(&a, &b, serde_json::json!({ "op": "delete", "id": share.to_string() })).await;
    let height = sealed_on(&[&a, &b, &c], pid).await.height;
    eventually("a waits for d alone", 30, || async {
        let s = status(&a).await.chain_sync;
        s.final_wait == ["d"] && s.final_height < height
    })
    .await;
    ([a, b, c, d], share, ws_a, height)
}

/// G6 keystone, the line: with d silent, a's status lists the waiting
/// forget and `read_session` reads `1 effect waits for d`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_one_seat_silent_status_lists_the_effect_and_the_line_names_it() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([a, ..], share, _, height) = delete_with_d_away(tmp.path(), &url).await;
    let want = molt_core::EffectWaiting { effect: molt_core::GatedEffect::FileForget, id: share.to_string(), height };
    assert_eq!(*status(&a).await.effects_waiting, vec![want]);
    assert_eq!(read_session(&a).await.effects_wait.line, "1 effect waits for d");
    eprintln!("secs={}", started.elapsed().as_secs());
}

/// G6 keystone, a non-vault release end to end: the waiting forget fires
/// once - the path goes from a's prefs - and a second release fires nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_release_forgets_the_waiting_path_once() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([a, ..], share, ws_a, _) = delete_with_d_away(tmp.path(), &url).await;
    assert!(shares_path(tmp.path(), "a", &ws_a, share), "nothing forgotten before the release");
    for want in [1, 0] {
        match a.execute(Command::ReleaseEffects).await.expect("release") {
            Reply::Released { count } => assert_eq!(count, want),
            other => panic!("unexpected: {other:?}"),
        }
    }
    eventually("the path is forgotten", 10, || async { !shares_path(tmp.path(), "a", &ws_a, share) }).await;
    assert!(status(&a).await.effects_waiting.is_empty());
    assert!(read_session(&a).await.effects_wait.is_none(), "the line is gone");
    eprintln!("secs={}", started.elapsed().as_secs());
}

/// G3 keystone: a delete of a's share seals on a and b while c and d do
/// not hear them; b goes away, a rival displaces the delete on a: a keeps
/// the share's path. Healed, the delete re-seals, turns final, and a
/// forgets the path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_delete_never_forgets_the_path() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([a, b, c, d], rid) = four(tmp.path(), &url, &["memory"]).await;
    let src = tmp.path().join("a.bin");
    std::fs::write(&src, file_support::pattern(100)).expect("write source");
    let (share, _) = file_support::share(&a, &b, &src).await;
    let ws_a = read_session(&a).await.active_workspace.clone();
    eventually("a keeps the path", 30, || async { shares_path(tmp.path(), "a", &ws_a, share) }).await;
    one_way(&c, &d);
    let pid = files_vote(&a, &b, serde_json::json!({ "op": "delete", "id": share.to_string() })).await;
    let block = sealed_on(&[&a, &b], pid).await;
    // b's stance would re-seal the delete with a's
    let ws_b = close(&b).await;
    let rival = seal_rival(&c, &d, &rid, &block, true).await;
    displaced_on(&a, &block, rival).await;
    throughout("displaced: the path stays", 8, || async {
        shares_path(tmp.path(), "a", &ws_a, share) && block_of(&a, pid).await.is_none()
    })
    .await;

    heal(&[&c, &d]);
    reopen(&b, &ws_b).await;
    eventually("the delete re-seals and turns final: the path goes", 90, || async {
        !shares_path(tmp.path(), "a", &ws_a, share)
    })
    .await;
    let again = block_of(&a, pid).await.expect("re-sealed");
    assert!(again.height > block.height && final_height(&a).await >= again.height);
    eprintln!("secs={}", started.elapsed().as_secs());
}

/// G3 keystone: a persist seals on a and b while c and d do not hear
/// them, and b mirrors the pieces; a goes away and a rival displaces the
/// persist on b. b keeps every piece (the card is open again).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_persist_never_deletes_a_mirrored_piece() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([a, b, c, d], rid) = four(tmp.path(), &url, &["memory"]).await;
    let src = tmp.path().join("a.bin");
    std::fs::write(&src, file_support::pattern(molt_net::file_plane::PIECE_PAYLOAD_LEN + 5)).expect("write source");
    let (share, _) = file_support::share(&a, &b, &src).await;
    one_way(&c, &d);
    let pid = files_vote(&a, &b, serde_json::json!({ "op": "persist", "id": share.to_string() })).await;
    let block = sealed_on(&[&a, &b], pid).await;
    let ws_b = read_session(&b).await.active_workspace.clone();
    file_support::wait_mirror(&b, "b mirrors every piece", |v| {
        v.files.iter().any(|f| f.id == share && f.held == f.of && f.of > 0)
    })
    .await;
    // two data pieces, one manifest chunk, the top record
    let pieces = 4;
    eventually("every piece on b's disk", 30, || async { mirror_pieces(tmp.path(), &ws_b, share) == pieces }).await;
    // a's stance would re-seal the persist with b's
    close(&a).await;
    let rival = seal_rival(&c, &d, &rid, &block, true).await;
    displaced_on(&b, &block, rival).await;
    // two mirror planning beats (5 s) and more
    throughout("displaced: every piece stays", 12, || async {
        mirror_pieces(tmp.path(), &ws_b, share) == pieces && block_of(&b, pid).await.is_none()
    })
    .await;
    eprintln!("secs={}", started.elapsed().as_secs());
}

/// G3: a delete that is final drops the mirrored pieces within one
/// planning beat (5 s), and the sharer forgets the path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_final_delete_drops_the_pieces_within_a_beat() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");
    let (a, b) = file_support::found_pair(&root, &url).await;
    let src = tmp.path().join("a.bin");
    std::fs::write(&src, file_support::pattern(molt_net::file_plane::PIECE_PAYLOAD_LEN + 5)).expect("write source");
    let (share, _) = file_support::share(&a, &b, &src).await;
    file_support::persist(&a, &b, share).await;
    file_support::wait_mirror(&b, "walter mirrors every piece", |v| {
        v.files.iter().any(|f| f.id == share && f.held == f.of && f.of > 0)
    })
    .await;
    let ws_b = read_session(&b).await.active_workspace.clone();
    let ws_a = read_session(&a).await.active_workspace.clone();
    eventually("every piece on walter's disk", 30, || async { mirror_pieces(&root, &ws_b, share) == 4 }).await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_secs();
    files_vote(&a, &b, serde_json::json!({ "op": "unpersist", "id": share.to_string(), "at": now })).await;
    eventually("the unpersist applied on a", 60, || async {
        blocks(&a).await.iter().any(|x| x.payload["op"] == "unpersist")
    })
    .await;
    let pid = files_vote(&a, &b, serde_json::json!({ "op": "delete", "id": share.to_string() })).await;
    let block = sealed_on(&[&b], pid).await;
    eventually("the delete final on walter", 60, || async { final_height(&b).await >= block.height }).await;
    let fin = Instant::now();
    eventually("the pieces go", 10, || async { mirror_pieces(&root, &ws_b, share) == 0 }).await;
    let dropped = fin.elapsed();
    assert!(dropped <= Duration::from_secs(8), "one planning beat, took {dropped:?}");
    eventually("petra forgets the path", 30, || async { !shares_path(&root, "founder", &ws_a, share) }).await;
    eprintln!("secs={} dropped_after_final_ms={}", started.elapsed().as_secs(), dropped.as_millis());
}

// ---- G4

const DAY: u64 = 86_400;

async fn chat_holds(w: &WalletHandle, body: &str) -> bool {
    common::read_chat(w).await.iter().any(|m| m["body"] == body)
}

/// G4 keystone: retention 7 -> 1 day seals on petra and walter while dora
/// is away. Until the block is final, petra's compaction keeps chat the
/// short window would drop (the daily beat and the close), and a release
/// fires nothing of it; once final, the next compaction drops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shorter_retention_drops_chat_only_once_final() {
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, _) = common::found_seats(tmp.path(), &url, &["petra", "walter", "dora"], 2).await;
    let [petra, walter, dora]: [WalletHandle; 3] = seats.try_into().unwrap_or_else(|_| panic!("three seats"));
    // dora's sealing turn passes on once she reads as silent (D1)
    for w in [&petra, &walter] {
        w.__lock_timing(2, 1);
    }
    let body = "before the vote";
    petra.execute(Command::Chat { body: body.to_string(), quote: None, channel: molt_core::ChannelRef::default() }).await.expect("chat");
    eventually("petra holds the chat", 30, || async { chat_holds(&petra, body).await }).await;
    let ws_d = close(&dora).await;
    let payload = serde_json::json!({ "op": "set_chat_retention", "value": "1" });
    let pid = proposed(petra.execute(Command::Propose { surface: Surface::Organization, payload }).await.expect("propose"));
    common::approve_op(&walter, "set_chat_retention").await;
    eventually("dora's turn passes", molt_engine::SILENT_AFTER_SECS + 60, || async {
        block_of(&petra, pid.0).await.is_some()
    })
    .await;
    let height = sealed_on(&[&petra, &walter], pid.0).await.height;
    let want = molt_core::EffectWaiting { effect: molt_core::GatedEffect::Retention, id: pid.0.to_string(), height };
    eventually("petra waits for dora with the retention", 30, || async {
        let s = status(&petra).await;
        s.chain_sync.final_wait == ["dora"] && *s.effects_waiting == [want.clone()]
    })
    .await;

    // 3 days on: past the short window and its grace (2 days), inside the old one (14)
    petra.__compaction_clock_ahead(3 * DAY);
    match petra.execute(Command::ReleaseEffects).await.expect("release") {
        Reply::Released { count } => assert_eq!(count, 0, "a retention is never released"),
        other => panic!("unexpected: {other:?}"),
    }
    // the beat runs compaction once the clock jumped a day: one beat (30 s) and more
    throughout("not final: the daily beat keeps the chat", 40, || async {
        chat_holds(&petra, body).await && final_height(&petra).await < height
    })
    .await;
    let ws_p = close(&petra).await;
    reopen(&petra, &ws_p).await;
    assert!(chat_holds(&petra, body).await, "not final: the close's compaction kept the chat");
    assert_eq!(*status(&petra).await.effects_waiting, [want], "still waiting after the release");

    reopen(&dora, &ws_d).await;
    eventually("the retention final on petra", 60, || async { final_height(&petra).await >= height }).await;
    petra.__compaction_clock_ahead(DAY);
    eventually("final: the next beat drops the chat", 45, || async { !chat_holds(&petra, body).await }).await;
    eprintln!("secs={}", started.elapsed().as_secs());
}

// ---- G5

async fn wait_wallet(w: &WalletHandle, what: &str, pred: impl Fn(&molt_core::wallet::WalletView) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let v = vault_support::wallet(w).await;
        if pred(&v) {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for: {what}\n{v:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Whether `rx` delivered a `WalletCreated` since the last look.
fn created(rx: &mut tokio::sync::broadcast::Receiver<molt_core::Event>) -> bool {
    let mut seen = false;
    loop {
        match rx.try_recv() {
            Ok(molt_core::Event::WalletCreated { .. }) => seen = true,
            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => return seen,
        }
    }
}

/// Neither a nor b shows the purse address or announced it.
async fn purse_pends(a: &WalletHandle, b: &WalletHandle, rx: &mut [tokio::sync::broadcast::Receiver<molt_core::Event>; 2]) -> bool {
    let mut ok = true;
    for w in [a, b] {
        let v = vault_support::wallet(w).await;
        ok &= v.address_pending && v.address.is_empty();
    }
    let [ra, rb] = rx;
    ok && !created(ra) && !created(rb)
}

/// The partition's premise: c and d never collect b's attestation, so
/// neither can propose the purse itself.
async fn attest_incomplete(c: &WalletHandle, d: &WalletHandle) -> bool {
    let mut ok = true;
    for w in [c, d] {
        let v = vault_support::wallet(w).await;
        ok &= v.run.as_ref().is_some_and(|r| r.stage == molt_core::wallet::RunStage::Attest);
    }
    ok
}

fn purse_block(bs: &[ChainBlockView]) -> Option<ChainBlockView> {
    bs.iter().find(|x| x.payload["op"] == "wallet_created").cloned()
}

/// G5 keystone: the purse seals on a and b while c and d do not hear
/// them (nor b's attestation, so they cannot seal it); a rival from c and d displaces it on a and b. Neither
/// shows the address or emits `WalletCreated` while the purse is not
/// final - also after it re-seals one height up. Healed, both do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_purse_never_announces_its_address() {
    use molt_core::wallet::{RunStage, WalletPhase};
    use molt_net::monero_rpc::stub::{StubConfig, StubDaemon};
    let started = Instant::now();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let ([a, b, c, d], rid) = four(tmp.path(), &url, &["memory"]).await;
    let all = [&a, &b, &c, &d];
    let mut daemons = Vec::new();
    for w in all {
        w.__wallet_deadline(30);
        let daemon = StubDaemon::start(5000, StubConfig::default()).await;
        let patch = serde_json::json!({ "wallet_daemon_url": daemon.url, "wallet_daemon_confirmed": true, "wallet_network": "mainnet" });
        w.execute(Command::PatchSettings { patch }).await.expect("daemon set");
        daemons.push(daemon);
    }
    // the purse cannot seal before b attests, and c and d never hear it
    b.__wallet_withhold_attestation(true);
    let init = proposed(a.execute(Command::WalletInit).await.expect("init"));
    // a seat still asking its daemon holds the approval and signs later
    eventually("b approves the init", 120, || async {
        matches!(
            b.execute(Command::Approve { proposal: init, note: None }).await,
            Ok(_) | Err(molt_core::MoltError::Wallet(molt_core::wallet::WalletRefusal::Held(_)))
        )
    })
    .await;
    for w in [&c, &d] {
        wait_wallet(w, "the consent prompt", |v| v.run.as_ref().is_some_and(|r| r.needs_consent)).await;
        w.execute(Command::WalletConsent { accept: true }).await.expect("consent");
    }
    // b counts its own attestation, and is a stage further with the others'
    let persisted = |s| matches!(s, RunStage::Attest | RunStage::Sealing);
    for w in all {
        wait_wallet(w, "every seat persisted", |v| v.run.as_ref().is_some_and(|r| persisted(r.stage))).await;
    }
    one_way(&c, &d);
    let mut rx = [a.subscribe(), b.subscribe()];
    b.__wallet_withhold_attestation(false);
    eventually("the purse seals on a and b", 120, || async {
        purse_block(&blocks(&a).await).is_some() && purse_block(&blocks(&b).await).is_some()
    })
    .await;
    let block = purse_block(&blocks(&a).await).expect("the purse");
    let mut ok = true;
    for _ in 0..6 {
        ok &= purse_pends(&a, &b, &mut rx).await;
        assert!(attest_incomplete(&c, &d).await, "c and d never hold b's attestation");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(ok, "not final: the address pends");

    let rival = seal_rival(&c, &d, &rid, &block, true).await;
    displaced_on(&a, &block, rival).await;
    displaced_on(&b, &block, rival).await;
    // both, or the lagging one reads "no purse" rather than "pending"
    eventually("the purse re-seals above the rival on a and b", 60, || async {
        let (x, y) = (purse_block(&blocks(&a).await), purse_block(&blocks(&b).await));
        x.zip(y).is_some_and(|(x, y)| x.height > block.height && x.hash == y.hash)
    })
    .await;
    for _ in 0..12 {
        assert!(attest_incomplete(&c, &d).await, "c and d never hold b's attestation");
        assert!(purse_pends(&a, &b, &mut rx).await, "displaced and re-sealed, not final: the address pends");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    heal(&all);
    for w in [&a, &b] {
        wait_wallet(w, "the purse final", |v| v.phase == WalletPhase::Ready && !v.address_pending && !v.address.is_empty()).await;
    }
    let [ra, _] = &mut rx;
    eventually("WalletCreated once final", 30, || {
        let seen = created(ra);
        async move { seen }
    })
    .await;
    eprintln!("secs={}", started.elapsed().as_secs());
}
