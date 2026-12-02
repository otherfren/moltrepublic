// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **C.10: a displaced restore is proposed again and re-seals**
//! (`docs_archive/rejoin/rejoin_completion_plan.md` §C.10, Q11). A 2-of-3 republic over a
//! local relay: cai's seat is restored on a fresh device, the coordinator
//! ana seals the `Restored` block at height h while cut off from ben; ben
//! seals a card ana signed at h, and the card's identity is the lower. On
//! the heal the card takes h on ana, the restore returns as an open card
//! with its consent, and it must seal again above h with no human acting.
//! The chain carries no `height-rank` key: at one height the lower
//! identity wins, so a card can displace a `Restored` block.

mod common;

use std::time::Duration;

use common::{adopt_relay, read_session, relay, wait_for};
use molt_core::{ChainBlockView, Command, Reply, Surface};
use molt_engine::WalletHandle;

fn trace() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
}

/// ana (founder), ben and cai; 2-of-3. Returns cai's phrase.
async fn found_three(root: &std::path::Path, url: &str) -> (WalletHandle, WalletHandle, WalletHandle, String) {
    let a = common::engine(&root.join("ana"));
    adopt_relay(&a, url).await;
    a.execute(Command::CreateStart { name: "Club".to_string(), member: "ana".to_string(), threshold: 2, members: 3, relays: Vec::new() })
        .await
        .expect("create start");
    let s = wait_for(&a, "two seat links", |s| {
        s.create.seats.len() == 2 && s.create.seats.iter().all(|seat| molt_engine::FoundingInvite::parse(&seat.link).is_ok())
    })
    .await;
    let links: Vec<String> = s.create.seats.iter().map(|seat| seat.link.clone()).collect();
    let mut joiners = Vec::new();
    for (name, link) in ["ben", "cai"].iter().zip(links) {
        let w = common::engine(&root.join(name));
        adopt_relay(&w, url).await;
        w.execute(Command::JoinStart { invite: link, member: (*name).to_string(), relays: Vec::new() }).await.expect("join");
        joiners.push(w);
    }
    let phrase = wait_for(&joiners[1], "cai's phrase", |s| !s.join.seed.is_empty()).await.join.seed.clone();
    wait_for(&a, "both joins", |s| s.create.can_propose).await;
    a.execute(Command::CreatePropose { name: "Club".to_string(), agenda: String::new(), features: Vec::new() })
        .await
        .expect("charter");
    let seed = read_session(&a).await.create.seed.clone();
    a.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("backup");
    for w in &joiners {
        wait_for(w, "the charter", |s| s.join.awaiting_ratify).await;
        w.execute(Command::JoinConfirmCharter).await.expect("ratify");
        let seed = read_session(w).await.join.seed.clone();
        w.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("backup");
    }
    wait_for(&a, "the seal", |s| s.create.run.outcome == 1).await;
    a.execute(Command::CreateFinish).await.expect("finish");
    for w in &joiners {
        wait_for(w, "the join seal", |s| s.join.run.outcome == 1 && !s.join.sealed_id.is_empty()).await;
        w.execute(Command::JoinFinish).await.expect("join finish");
        wait_for(w, "entered", |s| s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()).await;
    }
    every_seat_announced(&[&a, &joiners[0], &joiners[1]]).await;
    // the old device is restored a moment after its loss
    for w in [&a, &joiners[0], &joiners[1]] {
        w.__seat_active_secs(0);
    }
    let mut it = joiners.into_iter();
    (a, it.next().expect("ben"), it.next().expect("cai"), phrase)
}

/// A v2 recovery link needs every seat's capabilities.
async fn every_seat_announced(nodes: &[&WalletHandle]) {
    for w in nodes {
        within("every seat announced", 30, || async {
            matches!(w.execute(Command::ReadMirror).await, Ok(Reply::Mirror(v)) if v.members.iter().all(|m| m.known))
        })
        .await;
    }
}

async fn within<F, Fut>(what: &str, secs: u64, mut pred: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    assert!(holds_within(secs, &mut pred).await, "timed out: {what}");
}

async fn holds_within<F, Fut>(secs: u64, pred: &mut F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if pred().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn chain(w: &WalletHandle) -> Vec<ChainBlockView> {
    match w.execute(Command::ReadChain).await.expect("chain") {
        Reply::Chain { blocks, .. } => blocks,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn at(w: &WalletHandle, height: u64) -> Option<ChainBlockView> {
    chain(w).await.into_iter().find(|b| b.height == height && !b.hash.is_empty())
}

async fn top(w: &WalletHandle) -> u64 {
    chain(w).await.iter().map(|b| b.height).max().unwrap_or(0)
}

async fn open_ids(w: &WalletHandle) -> Vec<u64> {
    match w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") {
        Reply::Proposals { proposals, .. } => {
            proposals.into_iter().filter(|p| p.state == molt_core::ProposalState::Proposed).map(|p| p.id.0).collect()
        }
        other => panic!("unexpected: {other:?}"),
    }
}

fn rename(i: usize) -> serde_json::Value {
    serde_json::json!({ "op": "set_name", "value": format!("Club {i}") })
}

/// The v2 identity a card `(id, payload)` takes at `height` on `prev`.
fn card_identity(rid: &str, height: u64, prev: &str, id: u64, payload: &serde_json::Value) -> String {
    let block = molt_core::ChainBlock {
        height,
        prev: prev.to_string(),
        change: molt_core::ChainChange::Applied { proposal_id: id, surface: Surface::Organization, payload: payload.clone() },
        sigs: Vec::new(),
    };
    molt_storage::content_hash(&molt_core::chain::block_id_bytes(rid, &block))
}

/// A restore of cai above `h`, as `w` holds it.
async fn restore_above(w: &WalletHandle, h: u64) -> bool {
    chain(w).await.iter().any(|b| b.height > h && b.kind == "membership" && b.payload.to_string().contains("cai"))
}

#[derive(Clone, Copy)]
struct Shape {
    /// The restored device stays up through the displacement.
    device_online: bool,
    /// The coordinator closes and reopens between the seal and the heal.
    restart_coordinator: bool,
}

/// Whether a survivor's seat-sync row flags cai unfinished.
async fn cai_unfinished(w: &WalletHandle) -> bool {
    match w.execute(Command::Status).await.expect("status") {
        Reply::Status(s) => s.seats.iter().any(|x| x.member == "cai" && x.restore_unfinished),
        other => panic!("unexpected: {other:?}"),
    }
}

/// A cut above `h` on `w`.
async fn cut_above(w: &WalletHandle, h: u64) -> bool {
    chain(w).await.iter().any(|b| b.kind == "checkpoint" && b.height > h)
}

/// [`displaced_restore`] until ana signed a card below the restore.
async fn field_shape(shape: Shape, secs: u64) -> bool {
    loop {
        if let Some(resealed) = displaced_restore(shape, secs).await {
            return resealed;
        }
    }
}

/// The field shape; whether the restore re-sealed above h on both
/// survivors within `secs`. `None`: no card sorted below the restore.
async fn displaced_restore(shape: Shape, secs: u64) -> Option<bool> {
    trace();
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b, c, phrase) = found_three(tmp.path(), &url).await;

    // ana signs eight cards at h; ben holds them and signs none yet
    let h = top(&a).await + 1;
    let mut cards = Vec::new();
    for i in 0..8 {
        let payload = rename(i);
        let Reply::Proposed { id, .. } = a
            .execute(Command::Propose { surface: Surface::Organization, payload: payload.clone() })
            .await
            .expect("propose")
        else {
            panic!("proposed");
        };
        cards.push((id.0, payload));
    }
    within("ben holds every card", 60, || async {
        let open = open_ids(&b).await;
        cards.iter().all(|(id, _)| open.contains(id))
    })
    .await;

    // the partition: ana and the new device on one side, ben on the other
    a.__cut_off(&["ben"]);
    b.__cut_off(&["ana", "cai"]);
    drop(c);

    a.execute(Command::RecoverInviteStart { member: "cai".to_string(), override_hold: false }).await.expect("mint");
    let s = wait_for(&a, "the link", |s| s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")).await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("{:?}", s.notice)).to_string();
    let rid = molt_engine::RecoveryInvite::parse(&link).expect("link").republic_id;
    let c2 = common::engine(&tmp.path().join("cai-new"));
    adopt_relay(&c2, &url).await;
    c2.execute(Command::RecoverStart { link, phrase, relays: Vec::new() }).await.expect("recover start");
    let s = common::wait_for_secs(&c2, "the restored republic", 120, |s| {
        (s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()) || s.notice.starts_with("recover-failed:")
    })
    .await;
    assert!(!s.notice.starts_with("recover-failed:"), "{:?}", s.notice);
    within("the restore sealed at h on ana", 60, || async { at(&a, h).await.is_some_and(|v| v.kind == "membership") }).await;
    let restored = at(&a, h).await.expect("restore at h");
    let prev = restored.prev.clone();

    // ben seals the card whose identity at h is lower than the restore's
    let (card, payload) = cards.iter().find(|(id, p)| card_identity(&rid, h, &prev, *id, p) < restored.hash).cloned()?;
    let want = card_identity(&rid, h, &prev, card, &payload);
    // ana still holds ben's sealing line until silent: shorten the fallback,
    // on the pre-D1 clock (ana's answer never reaches him)
    b.__lock_timing(1, 0);
    b.__clock_fallback(true);
    b.execute(Command::Approve { proposal: molt_core::ProposalId(card), note: None }).await.expect("approve");
    within("ben sealed the card at h", 60, || async { at(&b, h).await.is_some_and(|v| v.proposal_id == card) }).await;
    b.__lock_timing(0, 0);
    b.__clock_fallback(false);
    assert_eq!(at(&b, h).await.expect("card").hash, want, "the computed identity is the sealed one");

    if shape.restart_coordinator {
        let ws = read_session(&a).await.active_workspace.clone();
        a.execute(Command::CloseWorkspace).await.expect("close");
        a.execute(Command::OpenWorkspace { id: ws }).await.expect("reopen");
        within("ana reopened at h", 60, || async { top(&a).await == h }).await;
    }
    let c2 = if shape.device_online { Some(c2) } else { None };

    // production restore gate on the survivors from here on
    a.__seat_active_secs(u64::MAX);
    b.__seat_active_secs(u64::MAX);
    a.__cut_off(&[]);
    b.__cut_off(&[]);

    within("the card took h on ana", 120, || async { at(&a, h).await.is_some_and(|v| v.proposal_id == card) }).await;
    // an online device is in use: it posts every few seconds
    let mut n = 0u64;
    let resealed = holds_within(secs, &mut || {
        n += 1;
        let post = c2.as_ref().filter(|_| n % 12 == 0).cloned();
        let (a, b) = (a.clone(), b.clone());
        async move {
            if let Some(c2) = post {
                let body = format!("still here {n}");
                let _ = c2.execute(Command::Chat { body, quote: None, channel: molt_core::ChannelRef::default() }).await;
            }
            restore_above(&a, h).await && restore_above(&b, h).await
        }
    })
    .await;
    if let Some(c2) = c2.as_ref().filter(|_| resealed) {
        within("the device holds its restore", 120, || async { restore_above(c2, h).await }).await;
        within("no survivor flags cai unfinished", 60, || async { !cai_unfinished(&a).await && !cai_unfinished(&b).await }).await;
        let head = top(&a).await;
        within("every seat at the head", 120, || async { top_is(&b, head).await && top_is(c2, head).await }).await;
        a.execute(Command::ProposeCheckpoint).await.expect("cut");
        within("a cut seals after the re-seal", 180, || async {
            cut_above(&a, h).await && cut_above(&b, h).await && cut_above(c2, h).await
        })
        .await;
    }
    Some(resealed)
}

async fn top_is(w: &WalletHandle, height: u64) -> bool {
    top(w).await == height
}

/// The field shape (§A3): the restored device is in the group and online.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_restore_reseals_while_its_device_is_online() {
    let resealed = field_shape(Shape { device_online: true, restart_coordinator: false }, 240).await;
    assert!(resealed, "the displaced restore never sealed again");
}

/// The device went quiet after its restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_restore_reseals_while_its_device_is_offline() {
    let resealed = field_shape(Shape { device_online: false, restart_coordinator: false }, 240).await;
    assert!(resealed, "the displaced restore never sealed again");
}

/// The coordinator restarted between the seal and the displacement.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_restore_reseals_after_the_coordinator_restarted() {
    let resealed = field_shape(Shape { device_online: true, restart_coordinator: true }, 240).await;
    assert!(resealed, "the displaced restore never sealed again");
}
