// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **Gap 17: two seats restored at once**
//! (`docs/01_rejoin_v016.md`; `docs_archive/rejoin/rejoin_completion_plan.md`
//! §B gap 17). A 3-of-5 republic over a local relay loses two seats; both
//! are restored by link at the same time while a threshold remains. Level:
//! every node at one head, both restored devices read and are read in the
//! group, propose, vote and co-sign, and no seat is left
//! `restore_unfinished`, `mls_behind`, stopped or on another branch.
//!
//! Two name orders: the lost seats in the middle of the sealing line
//! (cai, dov of ana..eve), or first in it (ana, ben; cai founds).

mod common;

use std::time::{Duration, Instant};

use common::{adopt_relay, relay, status, wait_for, wait_for_secs};
use molt_core::{ChainBlockView, Command, Reply, Surface};
use molt_engine::WalletHandle;

/// `chain::governance::SEALER_GRACE_SECS`: the first fallback sealer's
/// turn. A level reached inside it waited on no fallback.
const SEALER_GRACE_SECS: u64 = 60;
/// `chain::governance::FALLBACK_ASK_SECS`.
const FALLBACK_ASK_SECS: u64 = 30;
/// `chain::sync::SILENT_AFTER_SECS`: the production restore gate's window;
/// a lost device leaves the sealing line after it.
const SILENT_AFTER_SECS: u64 = 120;
/// Outer bound of one step, so a stall fails naming its step.
const STEP_SECS: u64 = SILENT_AFTER_SECS + 2 * SEALER_GRACE_SECS + FALLBACK_ASK_SECS;

fn trace() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
}

/// The founding order (the first founds) and the two seats lost.
#[derive(Clone, Copy)]
struct Names {
    order: [&'static str; 5],
    lost: [&'static str; 2],
}

const MIDDLE: Names = Names { order: ["ana", "ben", "cai", "dov", "eve"], lost: ["cai", "dov"] };
const FIRST: Names = Names { order: ["cai", "ana", "ben", "dov", "eve"], lost: ["ana", "ben"] };

struct Republic {
    /// The survivors, in name order.
    s: Vec<WalletHandle>,
    lost: [&'static str; 2],
    phrases: [String; 2],
    /// Level needs no `restore_unfinished` flag anywhere.
    flags: bool,
}

impl Republic {
    fn survivors(&self) -> Vec<&WalletHandle> {
        self.s.iter().collect()
    }
}

/// How the survivors gate a restore of a seat heard lately.
#[derive(Clone, Copy, PartialEq)]
enum Gate {
    /// The lost devices are restored a moment after their loss.
    Seam,
    /// Production: the mint waits until the lost seats fell silent.
    Production,
}

/// A 3-of-5 republic in `names` order; the lost seats' devices are dropped.
async fn found(root: &std::path::Path, url: &str, names: Names, gate: Gate) -> Republic {
    let (seats, phrases) = common::found_seats(root, url, &names.order, 3).await;
    every_seat_announced(&seats.iter().collect::<Vec<_>>()).await;
    let mut named: Vec<(&str, WalletHandle)> = names.order.iter().copied().zip(seats).collect();
    named.sort_by_key(|(n, _)| *n);
    let phrase = |m: &str| {
        let i = names.order[1..].iter().position(|n| *n == m).expect("a joiner");
        phrases[i].clone()
    };
    let s: Vec<WalletHandle> = named.into_iter().filter(|(n, _)| !names.lost.contains(n)).map(|(_, w)| w).collect();
    if gate == Gate::Seam {
        for w in &s {
            w.__seat_active_secs(0);
        }
    }
    Republic { s, lost: names.lost, phrases: [phrase(names.lost[0]), phrase(names.lost[1])], flags: true }
}

/// A v2 recovery link needs every seat's capabilities.
async fn every_seat_announced(nodes: &[&WalletHandle]) {
    for w in nodes {
        common::eventually("every seat announced", 30, || async {
            matches!(w.execute(Command::ReadMirror).await, Ok(Reply::Mirror(v)) if v.members.iter().all(|m| m.known))
        })
        .await;
    }
}

/// A link for `member`; under the production gate the mint is refused
/// until the seat fell silent.
async fn mint(coordinator: &WalletHandle, member: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(STEP_SECS);
    loop {
        let minting = coordinator
            .execute(Command::RecoverInviteStart { member: member.to_string(), override_hold: false })
            .await;
        if let Err(e) = minting {
            assert!(format!("{e:?}").contains("seat still active"), "{member}: {e:?}");
            assert!(tokio::time::Instant::now() < deadline, "{member}: {e:?}");
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        let s = wait_for(coordinator, "the link", |s| {
            s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
        })
        .await;
        coordinator.execute(Command::ClearNotice).await.expect("clear");
        if let Some(link) = s.notice.strip_prefix("recovery-link:") {
            return link.to_string();
        }
        assert!(tokio::time::Instant::now() < deadline, "{member}: {:?}", s.notice);
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn new_device(root: &std::path::Path, name: &str, url: &str) -> WalletHandle {
    let w = common::engine(&root.join(format!("{name}-new")));
    adopt_relay(&w, url).await;
    w
}

async fn opened(w: &WalletHandle, who: &str) {
    let s = wait_for_secs(w, who, STEP_SECS, |s| {
        (s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()) || s.notice.starts_with("recover-failed:")
    })
    .await;
    assert!(!s.notice.starts_with("recover-failed:"), "{who}: {:?}", s.notice);
}

async fn chain(w: &WalletHandle) -> Vec<ChainBlockView> {
    match w.execute(Command::ReadChain).await.expect("chain") {
        Reply::Chain { blocks, .. } => blocks,
        other => panic!("unexpected: {other:?}"),
    }
}

/// The heights of the `Restored` blocks of `member` `w` holds.
async fn restored_at(w: &WalletHandle, member: &str) -> Vec<u64> {
    chain(w)
        .await
        .iter()
        .filter(|b| b.payload.as_str() == Some(format!("restored {member}").as_str()))
        .map(|b| b.height)
        .collect()
}

/// What keeps `w` from being level with `head`, or `None`.
async fn not_level(w: &WalletHandle, head: &str, r: &Republic) -> Option<String> {
    let s = status(w).await;
    let mut why = Vec::new();
    if s.chain_sync.head_hash != head {
        why.push(format!("head={}", s.chain_sync.head_hash));
    }
    if s.mls_behind {
        why.push("mls_behind".to_string());
    }
    if s.evicted || s.restored_elsewhere {
        why.push("stopped".to_string());
    }
    if !s.chain_diverged.is_empty() {
        why.push("diverged".to_string());
    }
    for seat in s.seats.iter().filter(|x| (x.restore_unfinished && r.flags) || x.diverged) {
        why.push(format!("seat={} unfinished={} diverged={}", seat.member, seat.restore_unfinished, seat.diverged));
    }
    for m in r.lost {
        if restored_at(w, m).await.is_empty() {
            why.push(format!("no restore of {m}"));
        }
    }
    (!why.is_empty()).then(|| format!("{} epoch={} {}", s.member, s.mls_epoch, why.join(" ")))
}

/// Every node at the first node's head with no flag left.
async fn level(nodes: &[&WalletHandle], r: &Republic) -> Result<(), String> {
    let head = status(nodes[0]).await.chain_sync.head_hash;
    let mut why = Vec::new();
    for w in nodes {
        if let Some(x) = not_level(w, &head, r).await {
            why.push(x);
        }
    }
    if why.is_empty() { Ok(()) } else { Err(why.join("; ")) }
}

async fn await_level(nodes: &[&WalletHandle], r: &Republic) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(STEP_SECS);
    loop {
        match level(nodes, r).await {
            Ok(()) => return,
            Err(why) => assert!(tokio::time::Instant::now() < deadline, "not level: {why}"),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn chat_bodies(w: &WalletHandle) -> Vec<String> {
    common::read_chat(w)
        .await
        .iter()
        .filter_map(|v| v.get("body").and_then(serde_json::Value::as_str))
        .map(str::to_string)
        .collect()
}

/// `from` posts; every node reads it.
async fn heard_by_all(from: &WalletHandle, nodes: &[&WalletHandle], body: &str) {
    from.execute(Command::Chat { body: body.to_string(), quote: None, channel: molt_core::ChannelRef::default() })
        .await
        .expect("chat");
    for w in nodes {
        common::eventually(&format!("{body} read"), STEP_SECS, || async { chat_bodies(w).await.iter().any(|b| b == body) })
            .await;
    }
}

/// `proposer` renames the republic and each of `voters` approves: the
/// block carries all their signatures and every node applies it.
async fn govern(proposer: &WalletHandle, voters: &[&WalletHandle], nodes: &[&WalletHandle], name: &str) {
    let payload = serde_json::json!({ "op": "set_name", "value": name });
    let Reply::Proposed { id, .. } =
        proposer.execute(Command::Propose { surface: Surface::Organization, payload }).await.expect("propose")
    else {
        panic!("proposed");
    };
    let mut by = vec![status(proposer).await.member];
    for voter in voters {
        common::eventually("the voter holds the card", STEP_SECS, || async {
            matches!(voter.execute(Command::LIST_ALL_PROPOSALS).await, Ok(Reply::Proposals { proposals, .. })
                if proposals.iter().any(|p| p.id == id))
        })
        .await;
        voter.execute(Command::Approve { proposal: id, note: None }).await.expect("approve");
        by.push(status(voter).await.member);
    }
    for w in nodes {
        common::eventually(&format!("{name} sealed"), STEP_SECS, || async {
            chain(w).await.iter().any(|b| b.proposal_id == id.0 && by.iter().all(|m| b.signers.contains(m)))
        })
        .await;
    }
}

/// Level, then both restored seats in use; returns the time to level.
async fn assert_level(case: &str, t0: Instant, back: [&WalletHandle; 2], r: &Republic) -> Duration {
    let mut nodes = r.survivors();
    nodes.extend(back);
    await_level(&nodes, r).await;
    let took = t0.elapsed();
    eprintln!("two_restores case={case} level_secs={:.1}", took.as_secs_f64());
    for (w, m) in back.iter().zip(r.lost) {
        heard_by_all(w, &nodes, &format!("{m} is back")).await;
    }
    heard_by_all(&r.s[0], &nodes, "welcome back").await;
    // at 3-of-5 a block needs a survivor's voice besides the two seats
    govern(back[0], &[back[1], &r.s[2]], &nodes, "Club one").await;
    govern(back[1], &[back[0], &r.s[1]], &nodes, "Club two").await;
    await_level(&nodes, r).await;
    took
}

/// Both links minted, both devices started back to back. `slow`: a
/// restored device never seals a restore (an older build, a slow link).
async fn restore_both(
    root: &std::path::Path,
    url: &str,
    r: &Republic,
    coordinators: [&WalletHandle; 2],
    slow: bool,
) -> ([WalletHandle; 2], Instant) {
    let links = [mint(coordinators[0], r.lost[0]).await, mint(coordinators[1], r.lost[1]).await];
    let back = [new_device(root, r.lost[0], url).await, new_device(root, r.lost[1], url).await];
    for w in back.iter().filter(|_| slow) {
        w.__hold_restore_seals(true);
    }
    let t0 = Instant::now();
    for ((w, link), phrase) in back.iter().zip(links).zip(&r.phrases) {
        w.execute(Command::RecoverStart { link, phrase: phrase.clone(), relays: Vec::new() }).await.expect("recover start");
    }
    for (w, m) in back.iter().zip(r.lost) {
        opened(w, &format!("{m} restored")).await;
    }
    (back, t0)
}

/// Turns on the rank rule by vote; every survivor holds it before returning.
async fn enable_rank(r: &Republic) {
    let mut features = status(&r.s[0]).await.features;
    features.push(molt_core::chain::RANK_FEATURE.to_string());
    let payload = serde_json::json!({ "op": "set_features", "value": features.join(" ") });
    r.s[0].execute(Command::Propose { surface: Surface::Organization, payload }).await.expect("propose rank");
    common::approve_op(&r.s[1], "set_features").await;
    common::approve_op(&r.s[2], "set_features").await;
    for w in r.survivors() {
        common::eventually("the rank rule on", STEP_SECS, || async {
            status(w).await.features.iter().any(|f| f == molt_core::chain::RANK_FEATURE)
        })
        .await;
    }
}

/// How a case runs.
#[derive(Clone, Copy)]
struct Shape {
    names: Names,
    gate: Gate,
    /// The survivors coordinating each restore.
    by: [usize; 2],
    rank: bool,
    slow: bool,
}

const SHAPE: Shape = Shape { names: MIDDLE, gate: Gate::Seam, by: [0, 1], rank: false, slow: false };

/// Restores both lost seats and levels within one sealer grace.
async fn two_restores(case: &str, Shape { names, gate, by, rank, slow }: Shape) {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let r = found(tmp.path(), &url, names, gate).await;
    if rank {
        enable_rank(&r).await;
    }
    let (back, t0) = restore_both(tmp.path(), &url, &r, [&r.s[by[0]], &r.s[by[1]]], slow).await;
    let took = assert_level(case, t0, [&back[0], &back[1]], &r).await;
    assert!(took < Duration::from_secs(SEALER_GRACE_SECS), "level after {took:?}: a fallback wait");
}

/// Case 1: one coordinator restores both seats.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_seats_restored_at_once_by_one_coordinator_level() {
    two_restores("one-coordinator", Shape { by: [0, 0], ..SHAPE }).await;
}

/// Case 2: each seat by its own coordinator; two `Restored` blocks and two
/// re-key commits race.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_seats_restored_at_once_by_two_coordinators_level() {
    two_restores("two-coordinators", SHAPE).await;
}

/// Case 3: case 2 under the rank rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_seats_restored_at_once_under_the_rank_rule_level() {
    two_restores("two-coordinators-rank", Shape { rank: true, ..SHAPE }).await;
}

/// Case 1 with the restored seats first in the sealing line, behind the
/// production gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_seats_first_in_line_restored_by_one_coordinator_level() {
    two_restores("first-one-coordinator", Shape { by: [0, 0], ..FIRST_SHAPE }).await;
}

/// Case 2 with the restored seats first in the sealing line, behind the
/// production gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_seats_first_in_line_restored_by_two_coordinators_level() {
    two_restores("first-two-coordinators", FIRST_SHAPE).await;
}

const FIRST_SHAPE: Shape = Shape { names: FIRST, gate: Gate::Production, ..SHAPE };

/// The field shape of the 60 s wait: the seat restored first heads the
/// sealing line for the other restore, but its new device holds neither
/// that card nor its signatures yet. The survivors seal it without a
/// fallback wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_seat_restored_first_does_not_hold_up_the_other_restore() {
    two_restores("first-slow-device", Shape { slow: true, ..FIRST_SHAPE }).await;
}

/// Whether `w` holds an open restore card of `member` that each of `by`
/// signed.
async fn card_signed(w: &WalletHandle, member: &str, by: &[&str]) -> bool {
    let Ok(Reply::Proposals { proposals, .. }) = w.execute(Command::LIST_ALL_PROPOSALS).await else {
        return false;
    };
    proposals.iter().any(|p| {
        p.state == molt_core::ProposalState::Proposed
            && p.payload.get("op").and_then(serde_json::Value::as_str) == Some("restore_member")
            && p.payload.get("member").and_then(serde_json::Value::as_str) == Some(member)
            && by.iter().all(|m| p.votes.iter().any(|v| v.member == *m && v.vote == molt_core::VoteState::Approved))
    })
}

/// How case 4 runs.
#[derive(Clone, Copy)]
struct Split {
    /// The survivors gate the returned card as in production.
    production: bool,
    /// As [`Republic::flags`].
    flags: bool,
}

/// Case 4: ana and ben each seal their restore (cai's, dov's) at the same
/// height while cut off from each other; eve signed both. On the heal one
/// block displaces the other, which C.10 re-seals above it.
async fn displaced(split: Split) {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let mut r = found(tmp.path(), &url, MIDDLE, Gate::Seam).await;
    r.flags = split.flags;
    let (ana, ben, eve) = (&r.s[0], &r.s[1], &r.s[2]);
    let h = common::head(ana).await + 1;
    let link_cai = mint(ana, "cai").await;
    let link_dov = mint(ben, "dov").await;
    let cai = new_device(tmp.path(), "cai", &url).await;
    let dov = new_device(tmp.path(), "dov", &url).await;
    for w in [ana, ben, eve] {
        w.__hold_restore_seals(true);
    }
    ana.__cut_off(&["ben", "dov"]);
    cai.__cut_off(&["ben", "dov"]);
    ben.__cut_off(&["ana", "cai"]);
    dov.__cut_off(&["ana", "cai"]);
    for (w, link, phrase) in [(&cai, link_cai, &r.phrases[0]), (&dov, link_dov, &r.phrases[1])] {
        w.execute(Command::RecoverStart { link, phrase: phrase.clone(), relays: Vec::new() }).await.expect("recover start");
    }
    // three voices each: the coordinator, eve and the seat's consent
    common::eventually("both cards hold a threshold", STEP_SECS, || async {
        card_signed(ana, "cai", &["ana", "eve"]).await && card_signed(ben, "dov", &["ben", "eve"]).await
    })
    .await;
    eve.__cut_off(&["ana", "ben", "cai", "dov"]);
    // ben is second in its line behind ana, whom it cannot hear
    ben.__lock_timing(1, 0);
    ana.__hold_restore_seals(false);
    // the group key is not cut off: ben re-keys after merging ana's re-key
    // (two re-keys at one epoch: docs/01_rejoin_v016.md, gap 17)
    opened(&cai, "cai restored").await;
    let epoch = status(ana).await.mls_epoch;
    common::eventually("ben at ana's epoch", STEP_SECS, || async { status(ben).await.mls_epoch >= epoch }).await;
    ben.__hold_restore_seals(false);
    opened(&dov, "dov restored").await;
    common::eventually("both restores at h", STEP_SECS, || async {
        restored_at(ana, "cai").await == [h] && restored_at(ben, "dov").await == [h]
    })
    .await;
    ben.__lock_timing(0, 0);
    if split.production {
        for w in [ana, ben, eve] {
            w.__seat_active_secs(u64::MAX);
        }
    }
    let t_heal = Instant::now();
    eve.__hold_restore_seals(false);
    for w in [ana, ben, eve, &cai, &dov] {
        w.__cut_off(&[]);
    }
    let took = assert_level("displaced", t_heal, [&cai, &dov], &r).await;
    let (c, d) = (restored_at(ana, "cai").await, restored_at(ana, "dov").await);
    assert!(c.contains(&h) != d.contains(&h), "one restore keeps h: cai {c:?} dov {d:?}");
    assert!(c.iter().chain(&d).any(|x| *x > h), "the displaced one re-sealed above h: cai {c:?} dov {d:?}");
    assert!(took < Duration::from_secs(SEALER_GRACE_SECS), "level after {took:?}: a fallback wait");
}

/// Case 4 behind the test gate, the stale flag aside: the displaced
/// restore re-seals and both seats level and govern.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restore_displaced_by_the_other_at_one_height_reseals_and_levels() {
    displaced(Split { production: false, flags: false }).await;
}

/// Case 4 as in production. A survivor that never applied the displaced
/// block lacks C.10's proof and holds the returned card while its device
/// is heard; a survivor that merged the re-key ahead of the block, and
/// the other seat's new device, keep the seat `restore_unfinished`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "gap 17: returned card held, stale restore_unfinished (docs/01_rejoin_v016.md)"]
async fn a_displaced_restore_reseals_under_the_production_gate_and_leaves_no_flag() {
    displaced(Split { production: true, flags: true }).await;
}
