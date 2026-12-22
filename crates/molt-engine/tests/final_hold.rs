// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! **The final hold on real nodes** (`docs_archive/chain/persistent_chain.md`
//! §7.8): republics founded with `final-hold` over one relay. A seat keeps
//! what is final to it, forks above that heal as ever, and a seat on another
//! branch comes back by the others' claims or by a link.

mod common;

use std::path::Path;

use common::{adopt_relay, eventually, final_height, found_seats_with, head, read_session, relay, status, throughout};
use molt_core::{ChainBlock, ChainBlockView, ChainChange, Command, ProposalId, Reply, RosterAttestation, Surface};
use molt_engine::WalletHandle;

/// For whatever has to arrive on a loaded machine.
const LONG: u64 = 240;

/// `names` founded with the hold; their joiners' phrases.
async fn found(root: &Path, url: &str, names: &[&str], m: u8) -> (Vec<WalletHandle>, Vec<String>) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_test_writer()
        .try_init();
    let (seats, phrases) = found_seats_with(root, url, names, m, &["memory", "final-hold"]).await;
    for w in &seats {
        assert_eq!(status(w).await.chain_sync.hold_since, 1, "on from the founding");
        w.__lock_timing(2, 1);
        w.__seat_active_secs(0);
        eventually("every seat announced", LONG, || async {
            matches!(w.execute(Command::ReadMirror).await, Ok(Reply::Mirror(v)) if v.members.iter().all(|m| m.known))
        })
        .await;
    }
    (seats, phrases)
}

async fn chain(w: &WalletHandle) -> Vec<ChainBlockView> {
    let Reply::Chain { blocks, .. } = w.execute(Command::ReadChain).await.expect("read chain") else {
        panic!("read_chain answers Reply::Chain");
    };
    blocks
}

async fn at(w: &WalletHandle, height: u64) -> Option<ChainBlockView> {
    chain(w).await.into_iter().find(|b| b.height == height && !b.hash.is_empty())
}

async fn holds(w: &WalletHandle, block: &ChainBlockView) -> bool {
    at(w, block.height).await.is_some_and(|b| b.hash == block.hash)
}

fn rename(name: &str) -> serde_json::Value {
    serde_json::json!({ "op": "set_name", "value": name })
}

/// A card of `by`, approved by `with`; the block that applied it on `by`.
async fn seal(by: &WalletHandle, with: &[&WalletHandle], name: &str) -> ChainBlockView {
    let cmd = Command::Propose { surface: Surface::Organization, payload: rename(name) };
    let Reply::Proposed { id, .. } = by.execute(cmd).await.expect("propose") else {
        panic!("propose answers Reply::Proposed");
    };
    for w in with {
        eventually("the card arrives", LONG, || async { w.execute(Command::Approve { proposal: id, note: None }).await.is_ok() })
            .await;
    }
    applied(by, id).await
}

async fn applied(w: &WalletHandle, id: ProposalId) -> ChainBlockView {
    let of = |blocks: Vec<ChainBlockView>| blocks.into_iter().find(|b| b.proposal_id == id.0 && !b.hash.is_empty());
    eventually("the card is sealed", LONG, || async { of(chain(w).await).is_some() }).await;
    of(chain(w).await).expect("the block")
}

/// A rival of `block` at its height with the lower identity, signed by the
/// seats of `phrases`.
fn rival(rid: &str, block: &ChainBlockView, phrases: &[(&str, &String)]) -> ChainBlock {
    (0..)
        .find_map(|i| {
            let change = ChainChange::Applied {
                proposal_id: 900_000 + i,
                surface: Surface::Organization,
                payload: rename(&format!("r{i}")),
            };
            let bytes = molt_core::chain::approval_bytes_v3(rid, block.height, &block.prev, &change);
            let mut rival = ChainBlock { height: block.height, prev: block.prev.clone(), change, sigs: Vec::new() };
            if id_of(rid, &rival) > block.hash {
                return None;
            }
            for (member, phrase) in phrases {
                let (key, _) = molt_engine::member_identity(phrase).expect("the seat's key");
                rival.sigs.push(RosterAttestation { member: (*member).to_string(), sig: molt_storage::identity_sign(&key, &bytes) });
            }
            Some(rival)
        })
        .expect("a lower identity")
}

fn id_of(rid: &str, block: &ChainBlock) -> String {
    molt_storage::content_hash(&molt_core::chain::block_id_bytes(rid, block))
}

/// Read `w`'s state on disk between a close and a reopen.
async fn reopened<T>(root: &Path, w: &WalletHandle, read: impl Fn(&molt_storage::OpenedWorkspace) -> T) -> T {
    let id = read_session(w).await.active_workspace.clone();
    w.execute(Command::CloseWorkspace).await.expect("close");
    let dir = molt_storage::find_workspace_dir(root, &id).expect("dir");
    let got = {
        let (ws, _) = molt_storage::open_workspace(&dir).expect("open");
        read(&ws)
    };
    w.execute(Command::OpenWorkspace { id: id.clone() }).await.expect("reopen");
    common::wait_for_secs(w, "back in", LONG, |s| s.active_workspace == id).await;
    got
}

async fn republic_id(root: &Path, w: &WalletHandle) -> String {
    reopened(root, w, |ws| match &ws.read_chain().expect("chain").1.first().expect("a genesis").change {
        ChainChange::Genesis { republic_id, .. } => republic_id.clone(),
        other => panic!("not a genesis: {other:?}"),
    })
    .await
}

/// Every seat holds `block` and shows it as final.
async fn final_on(seats: &[&WalletHandle], block: &ChainBlockView) {
    for w in seats {
        eventually("the block is final", LONG, || async {
            seats.iter().for_each(|w| w.__beacon_now());
            holds(w, block).await && final_height(w).await >= block.height
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_final_height_waits_for_the_last_seat_and_then_rises() {
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, _) = found(tmp.path(), &url, &["ana", "ben", "cai"], 2).await;
    let [ana, ben, cai] = &seats[..] else { panic!("three seats") };
    ana.__cut_off(&["cai"]);
    let block = seal(ana, &[ben], "one").await;
    eventually("ben hears both", LONG, || async {
        seats.iter().for_each(|w| w.__beacon_now());
        final_height(ben).await >= block.height
    })
    .await;
    throughout("one claim is not enough without the last report", 6, || async {
        ben.__beacon_now();
        final_height(ana).await < block.height
    })
    .await;
    ana.__cut_off(&[]);
    final_on(&[ana, ben, cai], &block).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_above_the_final_height_heals() {
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, _) = found(tmp.path(), &url, &["ana", "ben", "cai", "dan"], 2).await;
    let [ana, ben, cai, dan] = &seats[..] else { panic!("four seats") };
    let base = seal(ana, &[ben], "base").await;
    final_on(&[ana, ben, cai, dan], &base).await;
    for (w, cut) in [(ana, ["cai", "dan"]), (ben, ["cai", "dan"]), (cai, ["ana", "ben"]), (dan, ["ana", "ben"])] {
        w.__cut_off(&cut);
    }
    let one = seal(ana, &[ben], "one").await;
    // the sealing line does not wait out the two seats cut off
    for w in [cai, dan] {
        w.__clock_fallback(true);
    }
    let two = seal(cai, &[dan], "two").await;
    assert_eq!((one.height, &one.prev), (two.height, &two.prev), "two blocks at one height");
    for w in &seats {
        assert!(final_height(w).await < one.height, "neither is final");
        w.__cut_off(&[]);
    }
    let lower = if one.hash < two.hash { &one } else { &two };
    final_on(&[ana, ben, cai, dan], lower).await;
}

/// ana holds `x` as final, ben and cai moved to `y`: a link from ana brings
/// ben back, the two go on, and cai follows once it hears both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_ends_a_split_at_a_final_height() {
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, phrases) = found(tmp.path(), &url, &["ana", "ben", "cai"], 2).await;
    let [ana, ben, cai]: [WalletHandle; 3] = seats.try_into().unwrap_or_else(|_| panic!("three seats"));
    let rid = republic_id(&tmp.path().join("ana"), &ana).await;

    // ben and cai do not hear each other: x is final to ana alone
    ben.__cut_off(&["cai"]);
    cai.__cut_off(&["ben"]);
    let x = seal(&ana, &[&ben], "x").await;
    eventually("x is final to ana", LONG, || async {
        [&ana, &ben, &cai].iter().for_each(|w| w.__beacon_now());
        final_height(&ana).await >= x.height
    })
    .await;
    for (w, cut) in [(&ana, ["ben", "cai"]), (&ben, ["ana", "cai"]), (&cai, ["ana", "ben"])] {
        w.__cut_off(&cut);
    }
    let y = rival(&rid, &x, &[("ben", &phrases[0]), ("cai", &phrases[1])]);
    let y_id = id_of(&rid, &y);
    let on_y = |w: &WalletHandle| {
        let (w, y_id) = (w.clone(), y_id.clone());
        async move { at(&w, x.height).await.is_some_and(|b| b.hash == y_id) }
    };
    for (w, from) in [(&ben, "cai"), (&cai, "ben")] {
        assert!(final_height(w).await < x.height, "x is not final to {from}'s peer");
        w.__receive_block(from, y.clone());
        eventually("the lower block takes the height", LONG, || on_y(w)).await;
    }
    for w in [&ana, &ben, &cai] {
        w.__cut_off(&[]);
    }
    eventually("ana names the block it kept", LONG, || async {
        [&ana, &ben, &cai].iter().for_each(|w| w.__beacon_now());
        status(&ana).await.chain_sync.final_kept.is_some_and(|k| k.height == x.height)
    })
    .await;
    throughout("the split stays", 6, || async {
        [&ana, &ben, &cai].iter().for_each(|w| w.__beacon_now());
        holds(&ana, &x).await && on_y(&ben).await && on_y(&cai).await
    })
    .await;

    // cai keeps serving y: it hears ana's claim, not the new device's
    ben.execute(Command::CloseWorkspace).await.expect("close");
    cai.__cut_off(&["ben"]);
    ana.execute(Command::RecoverInviteStart { member: "ben".to_string(), override_hold: false }).await.expect("mint");
    let s = common::wait_for_secs(&ana, "the link", LONG, |s| {
        s.notice.starts_with("recovery-link:") || s.notice.starts_with("recovery-link-failed:")
    })
    .await;
    let link = s.notice.strip_prefix("recovery-link:").unwrap_or_else(|| panic!("{:?}", s.notice)).to_string();
    let fresh_root = tmp.path().join("ben-new");
    let fresh = common::engine(&fresh_root);
    adopt_relay(&fresh, &url).await;
    fresh.execute(Command::RecoverStart { link, phrase: phrases[0].clone(), relays: Vec::new() }).await.expect("recover");
    let s = common::wait_for_secs(&fresh, "the restored republic", LONG, |s| {
        (s.screen == molt_core::Screen::Main && !s.workspaces.is_empty()) || s.notice.starts_with("recover-failed:")
    })
    .await;
    assert!(!s.notice.starts_with("recover-failed:"), "{:?}", s.notice);
    fresh.__lock_timing(2, 1);

    let word = |ws: &molt_storage::OpenedWorkspace| ws.read_transport_state().link_coordinator;
    assert_ne!(reopened(&fresh_root, &fresh, word).await, "", "whose link it took is kept");
    eventually("the new device follows ana's word after a restart", LONG, || async {
        ana.__beacon_now();
        holds(&fresh, &x).await && final_height(&fresh).await >= x.height
    })
    .await;
    fresh.__receive_block("cai", y.clone());
    let card = seal(&ana, &[&fresh], "after").await;
    eventually("ana and the new device are level", LONG, || async {
        fresh.__receive_block("cai", y.clone());
        cai.__beacon_now();
        holds(&fresh, &card).await && head(&fresh).await == head(&ana).await
    })
    .await;
    assert!(on_y(&cai).await, "one claim does not move cai");
    assert!(holds(&fresh, &x).await && holds(&ana, &x).await);
    assert_ne!(reopened(&fresh_root, &fresh, word).await, "", "not ended while cai is elsewhere");

    cai.__cut_off(&[]);
    final_on(&[&ana, &fresh, &cai], &card).await;
    assert_eq!(reopened(&fresh_root, &fresh, word).await, "", "the restore is final: the word ended");
    assert!(status(&ana).await.chain_sync.final_kept.is_none(), "nobody is elsewhere");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seat_returns_to_the_branch_the_others_claim() {
    let (_relay, url) = relay().await;
    let tmp = tempfile::tempdir().expect("tmp");
    let (seats, phrases) = found(tmp.path(), &url, &["ana", "ben", "cai", "dan", "eva"], 3).await;
    let [ana, ben, cai, dan, eva] = &seats[..] else { panic!("five seats") };
    let rid = republic_id(&tmp.path().join("ana"), ana).await;
    let beacons = || seats.iter().for_each(|w| w.__beacon_now());

    // eva hears two seats: x is final to the others, not to her
    eva.__cut_off(&["cai", "dan"]);
    let x = seal(ana, &[ben, cai], "x").await;
    eventually("eva holds x", LONG, || async {
        beacons();
        holds(eva, &x).await
    })
    .await;
    final_on(&[ana, ben, cai, dan], &x).await;
    assert!(final_height(eva).await < x.height, "two claims are not enough");

    eva.__cut_off(&["ana", "ben", "cai", "dan"]);
    let y = rival(&rid, &x, &[("cai", &phrases[1]), ("dan", &phrases[2]), ("eva", &phrases[3])]);
    let y_id = id_of(&rid, &y);
    eva.__receive_block("dan", y);
    eventually("the lower block takes the height", LONG, || async { at(eva, x.height).await.is_some_and(|b| b.hash == y_id) })
        .await;
    seal(ana, &[ben, cai], "two").await;
    let top = seal(ana, &[ben, cai], "three").await;
    still_final(&[ana, ben, cai, dan], &x).await;

    eva.__cut_off(&[]);
    final_on(&[ana, ben, cai, dan, eva], &top).await;
    assert!(holds(eva, &x).await, "the others' block, not the lower one");
}

/// Every seat still holds `block` at or below its final height.
async fn still_final(seats: &[&WalletHandle], block: &ChainBlockView) {
    for w in seats {
        assert!(holds(w, block).await && final_height(w).await >= block.height);
    }
}
