// SPDX-License-Identifier: GPL-3.0-or-later

//! Real engines over a local relay: one request and one message all the way,
//! and, run by hand, what the store costs beside a chain catch-up:
//! `cargo test -p molt-engine --lib ext_store::relay_tests -- --ignored --nocapture`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use molt_core::chain::{CONSULATE_CAP, CONSULATE_FEATURE};
use molt_core::consulate::client::{ExternalAnswer, ExternalAsk, ExternalCall, ExternalCode, ExternalError};
use molt_core::consulate::KeyText;
use molt_core::ext_store::{content_digest, request_id, ExtRecord, ExtText, Intake, Request, Role};
use molt_core::{Command, ProposalState, Reply, Surface};
use molt_storage::consulate_key::ConsulateKey;
use molt_storage::identity_sign;
use nostr_relay_builder::builder::{RateLimit, RelayBuilder};
use nostr_relay_builder::prelude::{Filter, JsonUtil, MemoryDatabase, MemoryDatabaseOptions, NostrDatabase};
use serde_json::{json, Value};

use crate::{State, WalletHandle};

#[path = "../../tests/common/mod.rs"]
pub(crate) mod common;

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

pub(crate) async fn on<T: Send + 'static>(seat: &str, f: impl FnOnce(&mut State) -> T + Send + 'static) -> T {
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
pub(crate) async fn trust(seat: &str, cap: &'static str) {
    on(seat, move |st| trusted(st, cap)).await;
}

pub(crate) fn trusted(st: &mut State, cap: &str) {
    let seats = st.roster();
    let caps = &mut st.active.as_mut().expect("active").prefs.seat_caps;
    for m in seats {
        let of = caps.entry(m).or_default();
        if !of.iter().any(|c| c == cap) {
            of.push(cap.to_string());
        }
    }
}

/// Where each seat stands, for a run that got stuck.
async fn shapes(seats: &[&str]) {
    for &s in seats {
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

/// A 2-of-3 with the Consulate on and one API key, every store caught up.
async fn consulate(root: &std::path::Path, url: &str, names: &[&'static str; 3]) -> (Vec<WalletHandle>, ConsulateKey) {
    let (seats, _) = common::found_seats_with(root, url, names, 2, &["memory", "block-v2"]).await;
    let (a, b) = (&seats[0], &seats[1]);
    for &s in names {
        on(s, |st| st.chain.consulate_ready_override = Some(true)).await;
    }
    let features = on(names[0], |st| st.effective_features()).await;
    let value = [features, vec![CONSULATE_FEATURE.to_string()]].concat().join(" ");
    let set = json!({ "op": "set_features", "value": value });
    // a seat's own report may take the trust back at any moment
    common::eventually("put up", 60, || async {
        trust(names[0], CONSULATE_CAP).await;
        a.execute(Command::Propose { surface: Surface::Organization, payload: set.clone() }).await.is_ok()
    })
    .await;
    common::eventually("voted", 60, || async {
        trust(names[1], CONSULATE_CAP).await;
        let open = match b.execute(Command::LIST_ALL_PROPOSALS).await.expect("list") {
            molt_core::Reply::Proposals { proposals, .. } => proposals,
            other => panic!("unexpected: {other:?}"),
        };
        let ours = open.iter().find(|p| p.state == ProposalState::Proposed && p.payload["op"] == "set_features");
        let Some(p) = ours else { return false };
        b.execute(Command::Approve { proposal: p.id, note: None }).await.map_err(|e| eprintln!("{e}")).is_ok()
    })
    .await;
    common::eventually("the consulate everywhere", 120, || async {
        let mut all = true;
        for &s in names {
            trust(s, CONSULATE_CAP).await;
            all &= on(s, |st| st.consulate_enabled()).await;
        }
        all
    })
    .await;
    let key = ConsulateKey::draw().expect("random");
    let set = json!({
        "op": "key_set", "key": key.id(), "rev": 1, "gen": 1, "pk": key.pk(), "past": [], "overlap_secs": 0, "desc": "",
        "limits": { "open": 100, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": 6000 },
    });
    on(names[0], move |st| st.propose_payload(Surface::Consulate, set).map(drop)).await.expect("put up");
    common::approve_op(b, "key_set").await;
    let since = Instant::now();
    common::eventually("caught up", 200, || async {
        if since.elapsed() > Duration::from_secs(198) {
            shapes(names).await;
        }
        let mut all = true;
        for &s in names {
            all &= on(s, |st| st.ext_synced() && !st.chain.consulate.group.is_empty()).await;
        }
        all
    })
    .await;
    (seats, key)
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
    let (seats, key) = consulate(tmp.path(), &url, &SEATS).await;
    let (a, b, c) = (&seats[0], &seats[1], &seats[2]);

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
            shapes(&SEATS).await;
        }
        assert!(since.elapsed() < Duration::from_secs(120), "no block after {before}: {said:?}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn call(w: &WalletHandle, key: &ConsulateKey, ask: ExternalAsk) -> Result<ExternalAnswer, ExternalError> {
    let call = ExternalCall { key: KeyText(key.to_text().to_string()), ask, scope: None };
    match w.execute(Command::ConsulateExternal(call)).await.expect("a reply") {
        Reply::ConsulateExternal { result } => *result,
        other => panic!("unexpected: {other:?}"),
    }
}

/// [`call`] once `w` serves.
async fn served(w: &WalletHandle, key: &ConsulateKey, ask: ExternalAsk) -> Value {
    let since = Instant::now();
    loop {
        match call(w, key, ask.clone()).await {
            Ok(answer) => return answer.body(),
            Err(e) if e.code == ExternalCode::NotSynced && since.elapsed() < Duration::from_secs(120) => {}
            Err(e) => panic!("{e:?}"),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn queue(w: &WalletHandle, key: &ConsulateKey) -> Vec<Value> {
    served(w, key, ExternalAsk::Queue).await["entries"].as_array().expect("a list").clone()
}

/// A seat is away, so no block is final: the ten minutes pass at `seat`.
async fn wait_over(seat: &str) {
    on(seat, |st| st.ext.open.as_mut().expect("open").release.wait_over()).await;
}

/// Taken in at one seat, decided while another is away, read at the third;
/// what the client confirmed at one is gone at every other, the late one too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_and_a_message_all_the_way() {
    const NAMES: [&str; 3] = ["way-ada", "way-ben", "way-cyd"];
    let tmp = tempfile::tempdir().expect("tmp");
    let (_relay, url) = common::relay().await;
    let (seats, key) = consulate(tmp.path(), &url, &NAMES).await;
    let (a, b, c) = (&seats[0], &seats[1], &seats[2]);
    let x = |t: &str| ExtText(t.to_string());

    let json = "{ \"n\": 1 }";
    let ask = ExternalAsk::Submit { idempotency_key: x("one"), text: Some(x("a question")), json: Some(x(json)), about: None, files: Vec::new() };
    let taken = served(a, &key, ask.clone()).await;
    let id = taken["id"].as_str().expect("an id").to_string();
    agree(&NAMES, 1).await;
    assert_eq!(served(b, &key, ask).await["id"], id, "a repeat at another seat is the same request");

    let away = common::read_session(c).await.active_workspace.clone();
    c.execute(Command::CloseWorkspace).await.expect("close");

    let answer = Command::ConsulateAnswer { request: id.clone(), role: Role::Answer, text: Some("yes".into()), json: None, files: vec![] };
    a.execute(answer).await.expect("put up");
    agree(&NAMES[..2], 1).await;
    common::approve_op(b, "answer").await;
    let result = || ExternalAsk::Result { id: x(&id) };
    common::eventually("the answer at b", 120, || async {
        wait_over(NAMES[1]).await;
        served(b, &key, result()).await["status"] == "answered"
    })
    .await;
    let at_b = served(b, &key, result()).await;
    assert_eq!(at_b["text"], "yes");

    let send = Command::ConsulateSend { key: key.id().to_string(), about: Some(id.clone()), text: Some("news".into()), json: None, files: vec![] };
    a.execute(send).await.expect("put up");
    agree(&NAMES[..2], 2).await;
    common::approve_op(b, "message").await;
    for (w, name) in [(a, NAMES[0]), (b, NAMES[1])] {
        common::eventually("both in the queue", 120, || async {
            wait_over(name).await;
            queue(w, &key).await.len() == 2
        })
        .await;
    }
    let listed = queue(a, &key).await;
    let message = listed.iter().find(|m| m["id"] != id.as_str()).expect("the message")["id"].as_str().expect("an id").to_string();
    assert_eq!(served(a, &key, ExternalAsk::Message { id: x(&message) }).await["text"], "news");
    served(a, &key, ExternalAsk::Confirm { id: x(&message) }).await;
    common::eventually("gone at b", 60, || async { queue(b, &key).await.len() == 1 }).await;
    assert_eq!(queue(b, &key).await[0]["id"], id.as_str(), "the answer is still to be fetched");

    c.execute(Command::OpenWorkspace { id: away }).await.expect("open");
    on(NAMES[2], |st| st.chain.consulate_ready_override = Some(true)).await;
    common::eventually("c has it all", 200, || async { rows(NAMES[0]).await == rows(NAMES[2]).await }).await;
    let released = || async { served(c, &key, result()).await["status"] == "answered" };
    common::eventually("the answer at c", 120, released).await;
    assert_eq!(served(c, &key, result()).await["answer_id"], at_b["answer_id"]);
    assert_eq!(queue(c, &key).await.len(), 1, "the message was confirmed while c was away");
}

/// Taken in with files at one seat; the second gets them from it, and the third,
/// away the whole time, from the second once the first and the relay's copy are
/// gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_reach_every_seat() {
    use super::files::whole_files;
    const NAMES: [&str; 3] = ["file-ada", "file-ben", "file-cyd"];
    let tmp = tempfile::tempdir().expect("tmp");
    let db = Arc::new(MemoryDatabase::with_opts(MemoryDatabaseOptions { events: true, max_events: None }));
    let limit = RateLimit { max_reqs: 500, notes_per_minute: 1_000_000 };
    let relay = nostr_relay_builder::LocalRelay::new(RelayBuilder::default().database(db.clone()).rate_limit(limit));
    relay.run().await.expect("relay runs");
    let url = relay.url().await.to_string();
    let (seats, key) = consulate(tmp.path(), &url, &NAMES).await;
    let (a, c) = (&seats[0], &seats[2]);
    let id = common::read_session(c).await.active_workspace.clone();
    // a piece a second: nobody has to ask for one that is on its way
    let pace = json!({ "mirror_publish_interval_secs": 1 });
    a.execute(Command::PatchSettings { patch: pace }).await.expect("the pace");
    let home = common::read_session(a).await.active_workspace.clone();
    a.execute(Command::CloseWorkspace).await.expect("close");
    a.execute(Command::OpenWorkspace { id: home }).await.expect("open");
    on(NAMES[0], |st| st.chain.consulate_ready_override = Some(true)).await;
    c.execute(Command::CloseWorkspace).await.expect("close");
    trust(NAMES[0], molt_core::ext_store::EXT_FILES_CAP).await;
    let files: [Vec<u8>; 2] = [vec![1; 50_000], vec![2; 10]];
    let job = submit_files(&key, files.to_vec());
    on(NAMES[0], job).await.expect("taken in");
    let whole = |seat: &'static str| async move { on(seat, |st| st.ext.open.as_ref().map_or(0, |o| whole_files(o))).await };
    assert_eq!(whole(NAMES[0]).await, 2);
    common::eventually("both files at b", 600, || async { whole(NAMES[1]).await == 2 }).await;
    let asked = on(NAMES[0], |st| st.ext.open.as_ref().and_then(|o| o.files.as_ref()).map(|f| f.carry.asked_by(NAMES[1]))).await;
    assert!(asked.is_some_and(|n| n < 2), "one came unasked: {asked:?}");
    a.execute(Command::CloseWorkspace).await.expect("close");
    let pieces = Filter::new().kind(nostr_relay_builder::prelude::Kind::Custom(molt_net::kinds::KIND_FILE_CHUNK));
    db.delete(pieces).await.expect("the relay forgets");
    c.execute(Command::OpenWorkspace { id }).await.expect("open");
    on(NAMES[2], |st| st.chain.consulate_ready_override = Some(true)).await;
    common::eventually("both files at c", 600, || async { whole(NAMES[2]).await == 2 }).await;
}

fn submit_files(key: &ConsulateKey, files: Vec<Vec<u8>>) -> impl FnOnce(&mut State) -> Result<(), String> + Send {
    let (key_id, key) = (key.id().to_string(), key.to_text());
    move |st| {
        let mut named = Vec::new();
        for (i, b) in files.iter().enumerate() {
            let size = u64::try_from(b.len()).expect("fits");
            let (ticket, blobs) = st.ext_file_begin::<super::Consulate>(&key_id, false, size).map_err(|e| format!("{e:?}"))?;
            let mut w = blobs.stage(size).map_err(|e| e.to_string())?;
            w.push(b).map_err(|e| e.to_string())?;
            let blob = w.finish().map_err(|e| e.to_string())?;
            let sha256 = blob.sha256.clone();
            st.ext_file_staged::<super::Consulate>(ticket, Some(blob)).map_err(|e| format!("{e:?}"))?;
            named.push(molt_core::ext_store::ExtFile { name: ExtText(format!("{i}.txt")), mime: ExtText("text/plain".into()), size, sha256 });
        }
        let key = ConsulateKey::parse(&key).expect("a key");
        let (rid, idem) = (st.republic_id(), "files");
        let salt = key.request_salt(&rid, idem);
        let text = Some(ExtText("q".into()));
        let id = request_id(&rid, &key_id, idem, None, &salt, &content_digest(text.as_ref(), None, &named));
        let key_sig = key.sign_request(&rid, &id);
        let mut i = Intake { request: id.clone(), via: st.member(), at: crate::now_secs(), epoch: 0, sig: String::new() };
        i.sig = identity_sign(st.identity_sk.as_ref().expect("a key"), &i.signed_bytes(&rid));
        let r = Request {
            id, key: key_id, gen: 1, idem: ExtText(idem.into()), about: None, salt, text, json: None, files: named, key_sig,
        };
        st.ext_put_local(vec![ExtRecord::Request(r), ExtRecord::Intake(i)]).map_err(|e| e.to_string())
    }
}
