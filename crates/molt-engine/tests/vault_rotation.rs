// SPDX-License-Identifier: GPL-3.0-or-later
//! Upgrade and rotate through the public commands and a real local relay.

use molt_core::{vault::SecretText, Command, Reply, Surface};
use nostr_relay_builder::MockRelay;
mod vault_support;
use vault_support::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opt_in_preserves_legacy_and_grants_across_a_covered_rotation() {
    let relay = MockRelay::run().await.expect("relay");
    let tmp = tempfile::tempdir().expect("tmp");
    let url = relay.url().await.to_string();
    let mut all = found_n_at(tmp.path(), &url, 4, 2, &["vault"]).await;
    let legacy = deposited(&all, "legacy").await;
    every_seat_announced(&all).await;
    let payload = serde_json::json!({"op":"set_features","value":"vault-rotation"});
    let id = proposed(
        all[0]
            .execute(Command::Propose {
                surface: Surface::Organization,
                payload,
            })
            .await
            .expect("upgrade"),
    );
    approve_card(&all[1], Surface::Organization, id).await;
    for w in &all {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            let Reply::Status(s) = w.execute(Command::Status).await.expect("status") else {
                panic!("status")
            };
            if s.features.iter().any(|f| f == "vault-rotation") {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "no upgrade");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    let id = proposed(
        all[0]
            .execute(Command::VaultSeal {
                name: "after".into(),
                kind: "text".into(),
                text: SecretText("fresh".into()),
            })
            .await
            .expect("protected"),
    );
    let v = wait_vault(&all[0], "verified initial distribution", |v| {
        v.deposits
            .iter()
            .any(|d| d.proposal == Some(id.0) && d.verified == 3)
    })
    .await;
    let sid = v
        .deposits
        .iter()
        .find(|d| d.proposal == Some(id.0))
        .expect("deposit")
        .secret_id
        .clone();
    approve_card(&all[1], Surface::Vault, id).await;
    for w in &all {
        wait_vault(w, "both versions", |v| {
            v.deposits
                .iter()
                .any(|d| d.secret_id == sid && d.proposal.is_none())
        })
        .await;
    }
    granted(&all[1], &all[3], &all[2], &sid, "c").await;
    assert_eq!(read_text(&all[2], &sid).await, "fresh");
    all[0]
        .execute(Command::VaultReseal {
            secret_id: sid.clone(),
        })
        .await
        .expect("request");
    for w in &all {
        wait_vault(w, "covered and activated", |v| {
            v.rotation.as_ref().is_some_and(|r| {
                r.legacy_deposits == 1
                    && r.protected.iter().any(|p| {
                        p.secret_id == sid
                            && p.epoch == 1
                            && p.phase == molt_core::vault::rotation::RotationPhase::Scheduled
                    })
            })
        })
        .await;
    }
    assert_eq!(read_text(&all[2], &sid).await, "fresh");
    granted(&all[1], &all[3], &all[2], &legacy, "c").await;
    assert_eq!(read_text(&all[2], &legacy).await, "legacy");

    // Recover a holder onto a clean device after the first cut.
    let id = read_session(&all[3]).await.active_workspace.clone();
    let phrase = match all[3]
        .execute(Command::RevealSeed { id })
        .await
        .expect("reveal")
    {
        Reply::Seed { seed } => seed,
        other => panic!("unexpected: {other:?}"),
    };
    vault_support::every_seat_announced(&all).await;
    let d = all.pop().expect("d");
    d.execute(Command::CloseWorkspace)
        .await
        .expect("d goes away");
    drop(d);
    // B3: the lost seat was heard a moment ago (production: 120 s)
    all[0].__seat_active_secs(0);
    all[0]
        .execute(Command::RecoverInviteStart {
            member: "d".to_string(),
            override_hold: false,
        })
        .await
        .expect("mint");
    let s = wait_for(&all[0], "the recovery link", |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s
        .notice
        .strip_prefix("recovery-link:")
        .unwrap_or_else(|| panic!("the mint must succeed: {:?}", s.notice))
        .to_string();
    let d = engine(&tmp.path().join("d-new"));
    vault_support::adopt_relay(&d, &url).await;
    d.execute(Command::RecoverStart {
        link,
        phrase,
        relays: Vec::new(),
    })
    .await
    .expect("recover start");
    let s = wait_for(&d, "the recovery to open", |s| {
        (s.screen == molt_core::Screen::Main && s.notice.starts_with("recovered:"))
            || s.notice.starts_with("recover-failed:")
    })
    .await;
    assert!(
        !s.notice.starts_with("recover-failed:"),
        "recovery: {:?}",
        s.notice
    );
    wait_vault(&d, "the base and the payload", |v| {
        v.real
            && v.base_pending.is_none()
            && v.deposits.iter().any(|x| x.secret_id == sid && x.held)
    })
    .await;

    all.push(d);
    for w in &all {
        wait_vault(w, "forward recovery from two surviving positions", |v| {
            v.rotation.as_ref().is_some_and(|r| {
                r.protected.iter().any(|p| {
                    p.secret_id == sid
                        && p.epoch == 2
                        && p.phase == molt_core::vault::rotation::RotationPhase::Scheduled
                })
            })
        })
        .await;
    }
    assert_eq!(read_text(&all[2], &sid).await, "fresh");
}
