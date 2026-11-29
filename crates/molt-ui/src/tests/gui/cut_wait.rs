// SPDX-License-Identifier: GPL-3.0-or-later
//! 5c through the real push: a two-seat republic over an in-process
//! relay, a checkpoint cut that waits, and the Status line it renders.

use super::*;
use std::time::Duration;

async fn session(w: &WalletHandle) -> Box<SessionView> {
    match w.execute(Command::ReadSession).await {
        Ok(Reply::Session(s)) => s,
        other => panic!("read_session: {other:?}"),
    }
}

async fn wait_for(w: &WalletHandle, what: &str, pred: impl Fn(&SessionView) -> bool) -> Box<SessionView> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let s = session(w).await;
        if pred(&s) {
            return s;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn adopt_relay(w: &WalletHandle, url: &str) {
    w.execute(Command::RelayAdd { url: url.to_string() }).await.expect("relay add");
    w.execute(Command::RelayConfirm { url: url.to_string(), accept_clearnet: true })
        .await
        .expect("relay confirm");
    wait_for(w, "the relay to confirm", |s| {
        s.settings.relays.iter().any(|r| r.url.trim_end_matches('/') == url.trim_end_matches('/') && r.confirmed)
    })
    .await;
    w.execute(Command::RelayClearnetSession { unlock: true }).await.expect("unlock");
}

/// petra founds, walter joins: a real chain republic, 2 of 2.
async fn found_pair(root: &std::path::Path, url: &str) -> (WalletHandle, WalletHandle) {
    let a = node_with_chat(&root.join("petra")).0;
    adopt_relay(&a, url).await;
    a.execute(Command::CreateStart {
        name: "Club".to_string(),
        member: "petra".to_string(),
        threshold: 2,
        members: 2,
        relays: Vec::new(),
    })
    .await
    .expect("create start");
    let s = wait_for(&a, "a seat link", |s| {
        !s.create.seats.is_empty() && molt_engine::FoundingInvite::parse(&s.create.seats[0].link).is_ok()
    })
    .await;
    let b = node_with_chat(&root.join("walter")).0;
    adopt_relay(&b, url).await;
    b.execute(Command::JoinStart { invite: s.create.seats[0].link.clone(), member: "walter".to_string(), relays: Vec::new() })
        .await
        .expect("join start");
    wait_for(&a, "the join", |s| s.create.can_propose).await;
    a.execute(Command::CreatePropose { name: "Club".to_string(), agenda: String::new(), features: vec!["memory".to_string()] })
        .await
        .expect("charter");
    let seed = session(&a).await.create.seed.clone();
    a.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("founder backup");
    wait_for(&b, "the charter", |s| s.join.awaiting_ratify).await;
    b.execute(Command::JoinConfirmCharter).await.expect("ratify");
    let seed = session(&b).await.join.seed.clone();
    b.execute(Command::ConfirmSeedBackup { phrase: seed }).await.expect("joiner backup");
    wait_for(&a, "the seal", |s| s.create.run.outcome == 1).await;
    a.execute(Command::CreateFinish).await.expect("create finish");
    wait_for(&b, "the join seal", |s| s.join.run.outcome == 1 && !s.join.sealed_id.is_empty()).await;
    b.execute(Command::JoinFinish).await.expect("join finish");
    wait_for(&b, "walter inside", |s| s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()).await;
    (a, b)
}

async fn cut_wait(w: &WalletHandle) -> Vec<molt_core::CutWait> {
    match w.execute(Command::Status).await {
        Ok(Reply::Status(s)) => s.chain_sync.cut_wait,
        other => panic!("status: {other:?}"),
    }
}

/// A cut petra proposes while walter is gone: while walter is only
/// unsigned (every cut is, for a round trip) the line stays empty; once
/// he is silent long enough to count as offline, the push names him.
#[test]
fn a_cut_waiting_for_an_offline_seat_reaches_the_status_line() {
    i_slint_backend_testing::init_no_event_loop();
    let tmp = tempfile::tempdir().expect("tmp");
    let rt = rt();
    let _guard = rt.enter();
    let ui = AppWindow::new().expect("headless window");
    let chat_ui: Arc<Mutex<ChatUiState>> = Arc::new(Mutex::new(ChatUiState::default()));
    let last: Arc<Mutex<Option<SessionSettings>>> = Arc::new(Mutex::new(None));
    rt.block_on(async {
        let relay = nostr_relay_builder::MockRelay::run().await.expect("relay");
        let url = relay.url().await.to_string();
        let (petra, walter) = found_pair(tmp.path(), &url).await;
        walter.execute(Command::CloseWorkspace).await.expect("walter leaves");
        drop(walter);
        petra.execute(Command::ProposeCheckpoint).await.expect("propose a cut");
        let wait = cut_wait(&petra).await;
        assert_eq!(wait.iter().map(|w| (w.seat.as_str(), w.reason.as_str())).collect::<Vec<_>>(), [("walter", "unknown")]);
        mirror(&petra, &ui, &last, &chat_ui).await;
        assert_eq!(ui.get_org_cut_line(), "", "an unsigned seat is no warning");
        // the engine counts a seat offline after 120 s of silence
        let deadline = tokio::time::Instant::now() + Duration::from_secs(200);
        while !cut_wait(&petra).await.iter().any(|w| w.reason == "offline") {
            assert!(tokio::time::Instant::now() < deadline, "walter never read offline");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        mirror(&petra, &ui, &last, &chat_ui).await;
    });
    assert_eq!(ui.get_org_cut_line(), "Checkpoint waits for walter (offline)");
}
