// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! Applied Organization changes are REAL: an applied `set_name` renames
//! what every reader sees — the session's workspace entry (the GUI header
//! and the Open-screen list read exactly this) and the plaintext
//! `manifest.toml` on disk (what the undecrypted Open-screen scan lists) —
//! while the genesis event itself stays byte-identical, immutable history.
//!
//! Since the m ≥ 2 gate (2026-08-08) a republic cannot be founded 1-of-2,
//! so these run on a REAL 2-of-2 pair over an in-process relay: the founder
//! proposes, the member approves through the public command surface, and
//! only then is the change applied — the applied EFFECT under the real
//! threshold machinery.

mod common;

use common::{approve_op, found_pair, read_session, wait_for};
use std::time::Duration;

use molt_core::{Command, Reply, SessionView, Surface};
use molt_engine::WalletHandle;
use nostr_relay_builder::MockRelay;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_applied_set_name_renames_the_session_entry_and_the_manifest() {
    let relay = MockRelay::run().await.expect("in-process relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");
    let founder_root = root.join("founder");

    let (a, b) = found_pair(&root, &[&url], "Alte Gilde").await;
    let id = read_session(&a).await.active_workspace.clone();

    // the ratified founding name is what every view shows before the change
    let s = read_session(&a).await;
    let entry = s
        .workspaces
        .iter()
        .find(|ws| ws.id == id)
        .expect("active entry");
    assert_eq!(entry.name, "Alte Gilde");

    // propose the rename; the member's approval reaches 2-of-2 and applies it
    a.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({
            "op": "set_name",
            "title": "Namen ändern",
            "value": "Neue Gilde",
        }),
    })
    .await
    .expect("propose set_name");
    approve_op(&b, "set_name").await;

    // the session entry (header + Open list) follows the effective name
    wait_for(&a, "the session entry to take the applied name", |s| {
        s.workspaces
            .iter()
            .any(|ws| ws.id == id && ws.name == "Neue Gilde")
    })
    .await;

    // the plaintext manifest follows too (async writer → poll), so the
    // undecrypted Open-screen scan lists the new name after a restart
    let dir = molt_storage::find_workspace_dir(&founder_root, &id).expect("workspace dir");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let manifest = molt_storage::read_manifest(&dir).expect("manifest");
        if manifest.workspace.name == "Neue Gilde" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "manifest.toml never took the applied name (still {:?})",
            manifest.workspace.name
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // the genesis stays immutable: the effective name is projection state
    match a.execute(Command::Status).await.expect("status") {
        Reply::Status(st) => {
            assert_eq!(st.name, "Neue Gilde", "the effective name is real state");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// An applied `set_image` is REAL on every member's device: the bytes ride
/// the proposal payload (sign-what-you-see), and applying materializes them
/// as `logo.<ext>` inside the workspace directory — the reference every
/// view shows is that local file. `remove_image` deletes it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_applied_set_image_materializes_the_logo_file() {
    use base64::Engine as _;
    let relay = MockRelay::run().await.expect("in-process relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");
    let founder_root = root.join("founder");

    let (a, b) = found_pair(&root, &[&url], "Logo Club").await;
    let id = read_session(&a).await.active_workspace.clone();
    let dir = molt_storage::find_workspace_dir(&founder_root, &id).expect("workspace dir");

    // a real 2x2 PNG — since WP3 the bytes must decode as a picture
    let b64 = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR4nGM8ISfHwMDAxMDAwMDAAAANBAEIfXHKZgAAAABJRU5ErkJggg==".to_string();
    let image_bytes: Vec<u8> = base64::engine::general_purpose::STANDARD
        .decode(&b64)
        .expect("fixture decodes");
    a.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({
            "op": "set_image",
            "title": "Logo setzen",
            "value": "vereinslogo.png",
            "bytes_b64": b64,
        }),
    })
    .await
    .expect("propose set_image");
    approve_op(&b, "set_image").await;

    // the applied change materializes the logo file (async writer → poll)
    let logo = dir.join("logo.png");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if std::fs::read(&logo).is_ok_and(|b| b == image_bytes) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "logo.png never materialized with the proposed bytes"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // and the effective image reference IS that local file
    match a.execute(Command::Status).await.expect("status") {
        Reply::Status(st) => assert_eq!(st.image, logo.display().to_string()),
        other => panic!("unexpected: {other:?}"),
    }

    // an applied remove_image deletes the file and clears the reference
    a.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({
            "op": "remove_image",
            "title": "Logo entfernen",
            "value": "",
        }),
    })
    .await
    .expect("propose remove_image");
    approve_op(&b, "remove_image").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if !logo.exists() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "logo.png was not deleted by the applied remove_image"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    match a.execute(Command::Status).await.expect("status") {
        Reply::Status(st) => assert_eq!(st.image, ""),
        other => panic!("unexpected: {other:?}"),
    }
}

/// The group pool the Status view serves, trailing-slash-normalized (relay
/// URLs canonicalize with one).
async fn status_pool(w: &WalletHandle) -> Vec<String> {
    match w.execute(Command::Status).await.expect("status") {
        Reply::Status(st) => {
            st.relays.iter().map(|u| u.trim_end_matches('/').to_string()).collect()
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// R6 across a restart: a sealed pool edit must survive the reopen — the
/// chain-ratified pool outranks the persisted transport copy. Live incident
/// 2026-08-09: a 2→1 pool vote sealed and applied live, but the reopen
/// dialed (and showed) the original two relays again, so the vote read as
/// having had no effect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sealed_pool_edit_survives_the_reopen() {
    let relay1 = MockRelay::run().await.expect("relay 1");
    let relay2 = MockRelay::run().await.expect("relay 2");
    let url1 = relay1.url().await.to_string();
    let url2 = relay2.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");

    let (a, b) = found_pair(&root, &[&url1, &url2], "Pool Gilde").await;
    let id = read_session(&a).await.active_workspace.clone();
    assert_eq!(status_pool(&a).await.len(), 2, "the genesis pool is both relays");

    // the vote: reduce the pool to relay 1 (the overlap keeps the fold legal)
    a.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({
            "op": "set_relays",
            "title": "Pool verkleinern",
            "value": url1.clone(),
        }),
    })
    .await
    .expect("propose set_relays");
    approve_op(&b, "set_relays").await;

    // the LIVE effect (R6): the founder's group pool follows the seal
    let want = vec![url1.trim_end_matches('/').to_string()];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if status_pool(&a).await == want {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the live pool never followed the sealed edit"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // close + reopen: the chain still says one relay, and the reopened
    // transport must follow the CHAIN, not the stale persisted copy
    a.execute(Command::CloseWorkspace).await.expect("close");
    a.execute(Command::OpenWorkspace { id: id.clone() }).await.expect("reopen");
    assert_eq!(
        status_pool(&a).await,
        want,
        "the reopened pool is the chain-ratified one"
    );
}

/// A relay a ratified pool change adds lands in every member's own pool:
/// an onion one confirmed, a local one unconfirmed and reported missing
/// until its warning is acknowledged. Only the live append adopts, so a
/// relay the member removes stays removed across a reopen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ratified_relay_lands_in_every_members_pool() {
    let relay1 = MockRelay::run().await.expect("relay 1");
    let relay2 = MockRelay::run().await.expect("relay 2");
    let url1 = relay1.url().await.to_string();
    let url2 = relay2.url().await.to_string();
    let onion = "ws://abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwx.onion".to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");
    let (a, b) = found_pair(&root, &[&url1], "Pool Gilde").await;
    let trim = |u: &str| u.trim_end_matches('/').to_string();

    a.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({
            "op": "set_relays",
            "title": "Pool erweitern",
            "value": format!("{url1} {url2} {onion}"),
        }),
    })
    .await
    .expect("propose set_relays");
    approve_op(&b, "set_relays").await;

    let entry = |s: &SessionView, url: &str| {
        s.settings.relays.iter().find(|r| trim(&r.url) == trim(url)).map(|r| r.confirmed)
    };
    for w in [&a, &b] {
        wait_for(w, "the ratified relays in the local pool", |s| {
            entry(s, &onion) == Some(true) && entry(s, &url2) == Some(false)
        })
        .await;
    }
    match b.execute(Command::Status).await.expect("status") {
        Reply::Status(st) => assert_eq!(
            st.missing_relays.iter().map(|v| (trim(&v.url), v.blocked)).collect::<Vec<_>>(),
            vec![(trim(&url2), Some(molt_core::relay::InviteRelayBlock::Unconfirmed))]
        ),
        other => panic!("unexpected: {other:?}"),
    }

    b.execute(Command::RelayRemove { url: onion.clone() }).await.expect("remove");
    let id = read_session(&b).await.active_workspace.clone();
    b.execute(Command::CloseWorkspace).await.expect("close");
    b.execute(Command::OpenWorkspace { id }).await.expect("reopen");
    assert_eq!(entry(&*read_session(&b).await, &onion), None, "a removed relay stays removed");
}

/// The state a node's card for `op` currently shows, if it has one.
async fn card_state(w: &WalletHandle, op: &str) -> Option<molt_core::ProposalState> {
    match w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list proposals") {
        Reply::Proposals { proposals, .. } => proposals
            .iter()
            .find(|p| p.payload.get("op").and_then(|v| v.as_str()) == Some(op))
            .map(|p| p.state),
        other => panic!("unexpected: {other:?}"),
    }
}

/// Wait until the node's card for `op` reads `want`.
async fn wait_for_card(w: &WalletHandle, op: &str, want: molt_core::ProposalState) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if card_state(w, op).await == Some(want) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the {op} card never reached {want:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Decline the pending `op` proposal once it is visible on this node.
async fn decline_op(w: &WalletHandle, op: &str) {
    wait_for_card(w, op, molt_core::ProposalState::Proposed).await;
    match w.execute(Command::LIST_ALL_PROPOSALS).await.expect("list proposals") {
        Reply::Proposals { proposals, .. } => {
            let p = proposals
                .iter()
                .find(|p| p.payload.get("op").and_then(|v| v.as_str()) == Some(op))
                .expect("just waited for it");
            w.execute(Command::Decline { proposal: p.id, note: None }).await.expect("decline");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// Live incident 2026-08-09 (defect 6), the user-visible keystone: a
/// declined vote DIES on every node. In a 2-of-2 the member's single
/// decline is terminal — and the proposer's node must learn that over the
/// wire; before the fix the decline was acked and dropped, so the card
/// stayed pending on the proposer forever, un-endable by any click.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_declined_vote_dies_on_every_node() {
    let relay = MockRelay::run().await.expect("in-process relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");

    let (a, b) = found_pair(&root, &[&url], "Veto Gilde").await;
    a.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "set_name", "value": "Neuer Name" }),
    })
    .await
    .expect("propose set_name");

    decline_op(&b, "set_name").await;
    wait_for_card(&b, "set_name", molt_core::ProposalState::Rejected).await;
    // the proposer's node converges on the SAME terminal verdict
    wait_for_card(&a, "set_name", molt_core::ProposalState::Rejected).await;
}

/// The rejected verdict reaches even a node that was CLOSED while the vote
/// died: the reopen probe pulls the survivor's open-governance set, which
/// re-serves the own decline for a rejected card too — nobody is left
/// holding a majority-declined vote open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejected_verdict_reaches_a_reopened_node() {
    let relay = MockRelay::run().await.expect("in-process relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().join("workspaces");

    let (a, b) = found_pair(&root, &[&url], "Späte Gilde").await;
    let id = read_session(&a).await.active_workspace.clone();
    a.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "set_name", "value": "Zu spät" }),
    })
    .await
    .expect("propose set_name");
    // b holds the card before a goes away
    wait_for_card(&b, "set_name", molt_core::ProposalState::Proposed).await;

    a.execute(Command::CloseWorkspace).await.expect("close");
    decline_op(&b, "set_name").await;
    wait_for_card(&b, "set_name", molt_core::ProposalState::Rejected).await;

    a.execute(Command::OpenWorkspace { id }).await.expect("reopen");
    wait_for_card(&a, "set_name", molt_core::ProposalState::Rejected).await;
}

/// A group relay's refusals reach `status.relay_refusals`, keyed by the
/// url the group lists; a relay that refused nothing is not listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_refusal_reaches_the_status() {
    let relay = MockRelay::run().await.expect("relay");
    let url = relay.url().await.to_string();
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, _b) = found_pair(&tmp.path().join("workspaces"), &[&url], "Refusal Gilde").await;
    let status = || async {
        match a.execute(Command::Status).await.expect("status") {
            Reply::Status(st) => st,
            other => panic!("unexpected: {other:?}"),
        }
    };
    let st = status().await;
    assert!(st.relay_refusals.is_empty(), "{:?}", st.relay_refusals);
    let listed = st.relays.first().cloned().expect("a group relay");
    molt_net::relay_refusal::record(&listed, molt_net::relay_refusal::classify("error: database is locked"));
    let st = status().await;
    assert_eq!(st.relay_refusals.len(), 1, "{:?}", st.relay_refusals);
    let r = &st.relay_refusals[0];
    assert_eq!((r.url.as_str(), r.busy, r.last_refusal.as_str()), (listed.as_str(), 1, "busy"));
    assert!(r.last_refusal_at > 0);
}

/// A relay that refuses every event whose JSON is over its cap, the way
/// strfry's `events.maxEventSize` does (its NIP-11 claims more).
#[derive(Debug, Clone)]
struct SizeCap(usize);

impl nostr_relay_builder::builder::WritePolicy for SizeCap {
    fn admit_event<'a>(
        &'a self,
        event: &'a nostr_relay_builder::prelude::Event,
        _addr: &'a std::net::SocketAddr,
    ) -> nostr_relay_builder::prelude::BoxedFuture<'a, nostr_relay_builder::builder::PolicyResult> {
        use nostr_relay_builder::prelude::JsonUtil;
        Box::pin(async move {
            if event.as_json().len() > self.0 {
                nostr_relay_builder::builder::PolicyResult::Reject("event too large".into())
            } else {
                nostr_relay_builder::builder::PolicyResult::Accept
            }
        })
    }
}

async fn capped_relay(cap: usize) -> (nostr_relay_builder::LocalRelay, String) {
    use nostr_relay_builder::prelude::{MemoryDatabase, MemoryDatabaseOptions};
    let db = std::sync::Arc::new(MemoryDatabase::with_opts(MemoryDatabaseOptions { events: true, max_events: None }));
    let relay = nostr_relay_builder::LocalRelay::new(
        nostr_relay_builder::builder::RelayBuilder::default().database(db).write_policy(SizeCap(cap)),
    );
    relay.run().await.expect("relay runs");
    let url = relay.url().await.to_string();
    (relay, url)
}

async fn status_of(w: &WalletHandle) -> molt_core::StatusView {
    match w.execute(Command::Status).await.expect("status") {
        Reply::Status(st) => st,
        other => panic!("unexpected: {other:?}"),
    }
}

async fn propose_agenda(w: &WalletHandle, value: String) -> Reply {
    w.execute(Command::Propose {
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "set_agenda", "value": value }),
    })
    .await
    .expect("a size warning never refuses")
}

/// A proposal one relay refuses for its size still reaches the peer over
/// the other; the proposer's status names the relay, its learned cap and
/// the partial frame, and the next large proposal warns before it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_size_refused_proposal_is_flagged_and_the_next_one_warns() {
    let open = MockRelay::run().await.expect("relay");
    let open_url = open.url().await.to_string();
    let (_capped, capped_url) = capped_relay(24 * 1024).await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = found_pair(&tmp.path().join("workspaces"), &[&open_url, &capped_url], "Size Gilde").await;
    let capped_listed = status_of(&a)
        .await
        .relays
        .into_iter()
        .find(|u| u.trim_end_matches('/') == capped_url.trim_end_matches('/'))
        .expect("the capped relay is a group relay");

    propose_agenda(&a, "a".repeat(40_000)).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let st = loop {
        let st = status_of(&a).await;
        if st.relay_size.partial_frames.total > 0 {
            break st;
        }
        assert!(tokio::time::Instant::now() < deadline, "no partial frame flagged");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let frame = st.relay_size.partial_frames.recent.first().expect("listed");
    assert_eq!(frame.missed, vec![capped_listed.clone()]);
    assert!(frame.landed >= 1 && frame.bytes > 24 * 1024, "{frame:?}");
    let cap = st.relay_size.relay_caps.iter().find(|c| c.url == capped_listed).expect("cap learned");
    assert_eq!(cap.source, "refused");
    assert!(cap.cap < frame.bytes && cap.missed >= 1, "{cap:?}");
    // one accepting relay delivers
    wait_for_card(&b, "set_agenda", molt_core::ProposalState::Proposed).await;

    match propose_agenda(&a, "b".repeat(40_000)).await {
        Reply::Proposed { id, warnings, .. } => {
            assert!(warnings.iter().any(|w| w.starts_with("relay_cap:") && w.contains(&capped_listed)), "{warnings:?}");
            let st = status_of(&a).await;
            let over = st.relay_size.oversize_proposals.iter().find(|o| o.id == id.0).expect("listed");
            assert_eq!(over.relay, capped_listed);
        }
        other => panic!("unexpected: {other:?}"),
    }
    match propose_agenda(&a, "short".into()).await {
        Reply::Proposed { warnings, .. } => assert!(warnings.is_empty(), "{warnings:?}"),
        other => panic!("unexpected: {other:?}"),
    }
    // a wiki dry run hears the same warning
    let preview = a
        .execute(Command::WikiEdit {
            edits: vec![molt_core::WikiEdit::Content { path: "a.md".into(), content: "c".repeat(40_000) }],
            dry_run: true,
            allow_warnings: molt_core::AllowWarnings::NONE,
            repair_links: true,
            supersedes: None,
        })
        .await
        .expect("a dry run");
    match preview {
        Reply::WikiPreview { warnings, .. } => {
            assert!(warnings.iter().any(|w| w.starts_with("relay_cap:")), "{warnings:?}");
        }
        other => panic!("unexpected: {other:?}"),
    }
}
