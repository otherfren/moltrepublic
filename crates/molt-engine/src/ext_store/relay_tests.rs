// SPDX-License-Identifier: GPL-3.0-or-later

//! What the store costs on a relay, beside a chain catch-up. Real engines
//! over a local relay; run by hand:
//! `cargo test -p molt-engine --lib ext_store::relay_tests -- --ignored --nocapture`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use molt_core::chain::{CONSULATE_CAP, CONSULATE_FEATURE};
use molt_core::ext_store::{content_digest, request_id, ExtRecord, ExtText, Intake, Request};
use molt_core::{Command, ProposalState, Surface};
use molt_storage::consulate_key::ConsulateKey;
use molt_storage::identity_sign;
use nostr_relay_builder::builder::{RateLimit, RelayBuilder};
use nostr_relay_builder::prelude::{Filter, JsonUtil, MemoryDatabase, MemoryDatabaseOptions, NostrDatabase};
use serde_json::json;

use crate::{State, WalletHandle};

#[path = "../../tests/common/mod.rs"]
mod common;

type Job = Box<dyn FnOnce(&mut State) + Send>;

static JOBS: Mutex<BTreeMap<String, Vec<Job>>> = Mutex::new(BTreeMap::new());

/// Runs what a test left for this seat, on its actor.
pub(super) fn run_jobs(st: &mut State) {
    let mut all = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
    let mine = if all.is_empty() { None } else { all.remove(&st.member()) };
    drop(all);
    for job in mine.into_iter().flatten() {
        job(st);
    }
}

async fn on<T: Send + 'static>(seat: &str, f: impl FnOnce(&mut State) -> T + Send + 'static) -> T {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let job: Job = Box::new(move |st| {
        let _ = tx.send(f(st));
    });
    JOBS.lock().unwrap_or_else(PoisonError::into_inner).entry(seat.to_string()).or_default().push(job);
    tokio::time::timeout(Duration::from_secs(60), rx).await.expect("the seat beats").expect("ran")
}

/// Events on the relay and their bytes as they travel.
async fn on_relay(db: &MemoryDatabase) -> (usize, usize) {
    let events = db.query(Filter::new()).await.expect("query");
    let sizes: Vec<usize> = events.iter().map(|e| e.as_json().len()).collect();
    (sizes.len(), sizes.iter().sum())
}

/// No build announces the capability yet.
async fn trust(seat: &str) {
    on(seat, |st| {
        let seats = st.roster();
        let caps = &mut st.active.as_mut().expect("active").prefs.seat_caps;
        for m in seats {
            let of = caps.entry(m).or_default();
            if !of.iter().any(|c| c == CONSULATE_CAP) {
                of.push(CONSULATE_CAP.to_string());
            }
        }
    })
    .await;
}

/// Where each seat stands, for a run that got stuck.
async fn shapes() {
    for s in SEATS {
        let job = on(s, |st| {
            let head = st.chain.head.as_ref().map(|h| h.height);
            let pending: Vec<_> =
                st.chain.pending_sigs.iter().map(|(id, p)| (*id, p.height, p.sigs.iter().map(|a| a.member.clone()).collect::<Vec<_>>())).collect();
            let blocked: Vec<_> = st.proposals.iter().filter(|(_, p)| p.state == ProposalState::Proposed).map(|(id, _)| (*id, st.sign_blocker(*id))).collect();
            format!(
                "synced {} group {} behind {} head {head:?} pending {pending:?} blocked {blocked:?}",
                st.ext_synced(),
                st.chain.consulate.group.len(),
                st.chain_behind(),
            )
        });
        match tokio::time::timeout(Duration::from_secs(5), job).await {
            Ok(shape) => println!("{s}: {shape}"),
            Err(_) => println!("{s}: closed"),
        }
    }
}

fn less(a: (usize, usize), b: (usize, usize)) -> (usize, usize) {
    (a.0 - b.0, a.1 - b.1)
}

async fn vote(a: &WalletHandle, b: &WalletHandle, surface: Surface, payload: serde_json::Value) {
    let op = payload["op"].as_str().expect("op").to_string();
    a.execute(Command::Propose { surface, payload }).await.expect("propose");
    common::approve_op(b, &op).await;
}

fn submit(key: &ConsulateKey, idem: &str, bytes: usize) -> impl FnOnce(&mut State) -> Result<(), String> + Send {
    let (key_id, idem, key) = (key.id().to_string(), idem.to_string(), key.to_text());
    move |st| {
        let key = ConsulateKey::parse(&key).expect("a key");
        let rid = st.republic_id();
        let salt = key.request_salt(&rid, &idem);
        let text = Some(ExtText("q".repeat(bytes)));
        let id = request_id(&rid, &key_id, &idem, None, &salt, &content_digest(text.as_ref(), None, &[]));
        let key_sig = key.sign_request(&rid, &id);
        let mut i =
            Intake { request: id.clone(), via: st.member(), at: crate::now_secs(), epoch: 0, sig: String::new() };
        i.sig = identity_sign(st.identity_sk.as_ref().expect("a key"), &i.signed_bytes(&rid));
        let r = Request {
            id, key: key_id, gen: 1, idem: ExtText(idem), about: None, salt, text, json: None, files: vec![], key_sig,
        };
        st.ext_put_local(vec![ExtRecord::Request(r), ExtRecord::Intake(i)]).map_err(|e| e.to_string())
    }
}

async fn rows(seat: &str) -> Option<BTreeMap<molt_net::ext_frames::Hash, molt_net::ext_frames::RowDigest>> {
    on(seat, |st| st.ext.open.as_ref().map(|o| o.shelf.rows())).await
}

async fn agree(seats: &[&str], n: usize) {
    let since = Instant::now();
    loop {
        let mut all = Vec::new();
        for s in seats {
            all.push(rows(s).await);
        }
        if all.iter().all(|r| r.as_ref().is_some_and(|r| r.len() == n) && *r == all[0]) {
            return;
        }
        assert!(since.elapsed() < Duration::from_secs(900), "{:?}", all.iter().map(|r| r.as_ref().map(BTreeMap::len)).collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

const AGAIN: &str = "chain alone again";
const BLOCKS: usize = 30;
const SEATS: [&str; 3] = ["ext-ada", "ext-ben", "ext-cyd"];

#[ignore = "a measurement of minutes"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn traffic_on_a_free_relay() {
    measure(1_000_000).await;
}

/// 60 notes a minute and connection, the default of the relay library.
#[ignore = "a measurement of minutes"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn traffic_on_a_throttled_relay() {
    measure(60).await;
}

async fn measure(notes_per_minute: u32) {
    println!("--- {notes_per_minute} notes a minute and connection");
    let tmp = tempfile::tempdir().expect("tmp");
    let db = Arc::new(MemoryDatabase::with_opts(MemoryDatabaseOptions { events: true, max_events: None }));
    let relay = nostr_relay_builder::LocalRelay::new(
        RelayBuilder::default()
            .database(db.clone())
            .default_filter_limit(100_000)
            .rate_limit(RateLimit { max_reqs: 500, notes_per_minute }),
    );
    relay.run().await.expect("relay runs");
    let url = relay.url().await.to_string();
    let (seats, _) = common::found_seats_with(tmp.path(), &url, &SEATS, 2, &["memory", "block-v2"]).await;
    let (a, b, c) = (&seats[0], &seats[1], &seats[2]);
    for s in SEATS {
        on(s, |st| st.chain.consulate_ready_override = Some(true)).await;
    }
    let features = on(SEATS[0], |st| st.effective_features()).await;
    let value = [features, vec![CONSULATE_FEATURE.to_string()]].concat().join(" ");
    trust(SEATS[0]).await;
    trust(SEATS[1]).await;
    vote(a, b, Surface::Organization, json!({ "op": "set_features", "value": value })).await;
    common::eventually("the consulate everywhere", 120, || async {
        let mut all = true;
        for s in SEATS {
            trust(s).await;
            all &= on(s, |st| st.consulate_enabled()).await;
        }
        all
    })
    .await;
    let key = ConsulateKey::draw().expect("random");
    let set = json!({
        "op": "key_set", "key": key.id(), "rev": 1, "gen": 1, "pk": key.pk(), "past": [], "overlap_secs": 0, "desc": "",
        "limits": { "open": 100, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null },
    });
    on(SEATS[0], move |st| st.propose_payload(Surface::Consulate, set).map(drop)).await.expect("put up");
    common::approve_op(b, "key_set").await;
    let since = Instant::now();
    common::eventually("caught up", 200, || async {
        if since.elapsed() > Duration::from_secs(198) {
            shapes().await;
        }
        let mut all = true;
        for s in SEATS {
            all &= on(s, |st| st.ext_synced() && !st.chain.consulate.group.is_empty()).await;
        }
        all
    })
    .await;

    tokio::time::sleep(Duration::from_secs(5)).await;
    let idle = on_relay(&db).await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    let noise = less(on_relay(&db).await, idle);
    println!("20 s without requests: {noise:?} (events, bytes)");
    for bytes in [1_000, 60_000] {
        let before = on_relay(&db).await;
        let n = if bytes == 1_000 { 1 } else { 2 };
        let from = Instant::now();
        on(SEATS[0], submit(&key, &format!("single{bytes}"), bytes)).await.expect("taken in");
        agree(&SEATS, n).await;
        let took = from.elapsed();
        tokio::time::sleep(Duration::from_secs(3)).await;
        println!("one request of {bytes} B: {:?} (events, bytes) in {took:?}", less(on_relay(&db).await, before));
    }

    let id = common::read_session(c).await.active_workspace.clone();
    let mut held = 2;
    for (label, requests) in [("chain alone", 0usize), ("with 100 requests of 4 kB", 100), (AGAIN, 0)] {
        if label == AGAIN && notes_per_minute == 60 {
            break;
        }
        c.execute(Command::CloseWorkspace).await.expect("close");
        let from = Instant::now();
        for i in 0..BLOCKS {
            let path = format!("{}-{i}.md", label.replace(' ', "-"));
            let diff = common::wiki_add(&path, &"w".repeat(500));
            vote_wiki(a, b, &diff).await;
        }
        println!("{label}: {BLOCKS} blocks sealed in {:?}", from.elapsed());
        let (from, since) = (on_relay(&db).await, Instant::now());
        for (at, seat) in SEATS[..2].iter().enumerate() {
            let jobs: Vec<_> =
                (0..requests).filter(|i| i % 2 == at).map(|i| submit(&key, &format!("r{i}"), 4_000)).collect();
            on(seat, move |st| jobs.into_iter().try_for_each(|job| job(st))).await.expect("taken in");
        }
        held += requests;
        agree(&SEATS[..2], held).await;
        println!("{label}: a and b exchange the requests: {:?} (events, bytes) in {:?}", less(on_relay(&db).await, from), since.elapsed());
        let target = common::head(a).await;
        let from = on_relay(&db).await;
        let at = Instant::now();
        c.execute(Command::OpenWorkspace { id: id.clone() }).await.expect("open");
        let mut chain = None;
        let since = Instant::now();
        let store = loop {
            if chain.is_none() && common::head(c).await >= target {
                chain = Some(at.elapsed());
            }
            let same = chain.is_some() && rows(SEATS[0]).await == rows(SEATS[2]).await;
            if same {
                break at.elapsed();
            }
            assert!(since.elapsed() < Duration::from_secs(600), "chain {chain:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        println!(
            "{label}: the blocks at c after {chain:?}, the store after {store:?}, {:?} (events, bytes) meanwhile",
            less(on_relay(&db).await, from)
        );
    }
}

async fn vote_wiki(a: &WalletHandle, b: &WalletHandle, diff: &str) {
    let before = common::head(a).await;
    let payload = json!({ "op": "wiki_patch", "value": diff, "summary": "x" });
    a.execute(Command::Propose { surface: Surface::Memory, payload }).await.expect("propose");
    let since = Instant::now();
    let mut said = BTreeMap::new();
    while common::head(a).await == before {
        let open = match b.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") {
            molt_core::Reply::Proposals { proposals, .. } => proposals,
            other => panic!("unexpected: {other:?}"),
        };
        for p in open.iter().filter(|p| p.state == ProposalState::Proposed) {
            if said.contains_key(&p.id.0) {
                continue;
            }
            let got = b.execute(Command::Approve { proposal: p.id, note: None }).await;
            said.insert(p.id.0, got.map(drop));
        }
        if since.elapsed() > Duration::from_secs(119) {
            shapes().await;
        }
        assert!(since.elapsed() < Duration::from_secs(120), "no block after {before}: {said:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}
