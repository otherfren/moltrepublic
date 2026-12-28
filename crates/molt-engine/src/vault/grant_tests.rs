// SPDX-License-Identifier: GPL-3.0-or-later

//! Grant and read unit tests (vault build plan S4): the grant id, void
//! grants, answer attribution and AAD, the founding reader key, bad
//! answers, nothing secret persisted, and the displaced audit (D17).

use super::*;
use crate::chain::test_support::{applied, ctx_of, genesis_of, grant_op, idx, op, wire, Builder, SEATS};
use molt_core::vault::{secret_id, SecretText, VaultGrantState};
use molt_core::{ChainBlock, ChainChange, ProposalId, ProposalRecord, WorkspaceEvent};
use std::sync::{Arc, Mutex};

fn seed_of(member: &str) -> [u8; 32] {
    let (entropy, npk, _) = Builder::seat_keys(idx(member));
    *molt_vault::derive_vault_seed(&entropy, &npk, "id")
}

fn seat(member: &str, b: &Builder, chain: Vec<ChainBlock>) -> crate::State {
    let (identities, features) = genesis_of(b);
    let mut st = crate::tests::plain_state();
    st.replica = Some(crate::ReplicaState {
        name: "R".to_string(),
        member: member.to_string(),
        roster: SEATS.iter().map(ToString::to_string).collect(),
        rule_m: 2,
        identities,
        agenda: "one".to_string(),
        features,
        republic_id: b.republic_id.clone(),
        founded_ts: 0,
    });
    st.adopt_chain(chain);
    st.identity_sk = Some(b.key(member).clone());
    st.vault_seed = Some(zeroize::Zeroizing::new(seed_of(member)));
    st
}

fn deposit(b: &Builder, depositor: &str, name: &str, text: &str) -> (VaultDeposit, Vec<u8>) {
    deposit_over(b, depositor, name, text, "")
}

fn deposit_over(b: &Builder, depositor: &str, name: &str, text: &str, replaces: &str) -> (VaultDeposit, Vec<u8>) {
    let ctx = ctx_of(b);
    let text = SecretText(text.to_string());
    let input = molt_vault::DepositInput { republic_id: &b.republic_id, depositor, name, kind: "text", replaces, text: &text, ctx: &ctx };
    let mut rng = os_rng().expect("rng");
    molt_vault::build_deposit(&input, &seed_of(depositor), b.key(depositor), &mut rng).expect("built")
}

/// Hold the payload, and keep its bytes for a read.
fn hold(st: &mut crate::State, b: &Builder, dep: &VaultDeposit, file: &[u8]) {
    let named = crate::net::vault_payload::NamedPayload {
        secret_id: secret_id(&b.republic_id, dep),
        hash: dep.payload.hash.clone(),
        size: dep.payload.size,
    };
    st.vault_sync_held();
    assert!(st.vault_store_payload(&named, file), "held");
    st.grants_rt().payloads.insert(named.secret_id, file.to_vec());
}

fn card(payload: Value, by: &str) -> ProposalRecord {
    ProposalRecord::new(Surface::Vault, payload, by.to_string())
}

fn refused(r: Result<Reply, MoltError>, want: &VaultRefusal) {
    match r {
        Err(MoltError::Vault(got)) if &got == want => {}
        other => panic!("expected `{want}`, got {other:?}"),
    }
}

/// Every answer `st` published, `(grant_id, enc hex)`.
fn answers_sent(st: &crate::State) -> Vec<(String, String)> {
    st.vault_grants
        .sent
        .iter()
        .filter_map(|f| match f {
            VaultFrame::Resp(r) => Some((r.grant_id.clone(), r.enc.0.clone())),
            _ => None,
        })
        .collect()
}

/// Every other seat reports this seat's head: F reaches it.
fn final_all(st: &mut crate::State) {
    let head = st.chain.blocks.last().expect("a head").clone();
    let id = st.block_id_of(&head);
    let me = st.member();
    for s in SEATS.iter().filter(|s| **s != me) {
        st.chain.peer_on_branch.insert((*s).to_string(), (0, head.height, id.clone(), 0));
    }
}

/// F reaches the head, then the presence beat answers what is due.
fn settle(st: &mut crate::State) {
    final_all(st);
    sweep(st, crate::now_secs());
}

fn finish_answers(st: &mut crate::State) {
    assert!(st.active.as_ref().expect("storage").handle.flush_blocking());
    st.vault_finish_answers();
}

/// `transport.state` as a restart reads it: through the writer, from disk.
async fn on_disk(st: &crate::State) -> molt_core::TransportState {
    let handle = st.active.as_ref().expect("storage").handle.clone();
    handle.load_transport_state().await
}

/// A seat of `b` on `chain` with a real workspace on disk.
fn stored(member: &str, b: &Builder, chain: Vec<ChainBlock>) -> (crate::State, tempfile::TempDir) {
    let mut st = seat(member, b, chain);
    let tmp = crate::net::vault_payload::tests::attach_storage(&mut st, &[]);
    (st, tmp)
}

/// `st` closed and reopened on its own disk, on `chain`.
async fn restarted(st: &crate::State, member: &str, b: &Builder, chain: Vec<ChainBlock>) -> (crate::State, tempfile::TempDir) {
    let ts = on_disk(st).await;
    let (mut again, tmp) = stored(member, b, chain);
    again.vault_load_grants(&ts);
    (again, tmp)
}

fn grant_card_of<'a>(v: &'a VaultView, gid: &str) -> &'a VaultGrantView {
    v.grants.iter().find(|g| g.grant_id == gid).expect("the grant card")
}

/// A deposit `n` of `a` committed at height 1.
fn deposited() -> (Builder, VaultDeposit, Vec<u8>, String) {
    let mut b = Builder::vault();
    let (x, xf) = deposit(&b, "a", "n", "one");
    b.commit(applied(10, op(&x)), &["a", "b"]);
    let sid = secret_id(&b.republic_id, &x);
    (b, x, xf, sid)
}

#[test]
fn grant_id_recomputes_or_the_grant_is_refused() {
    let (b, _, _, sid) = deposited();
    let mut st = seat("b", &b, b.blocks.clone());
    let forged = grant_op(&sid, "d", 13);
    assert!(!st.receive_proposed(12, Surface::Vault, forged.clone(), "c"), "dropped at ingest");
    st.proposals.insert(12, card(forged, "c"));
    refused(st.cmd_approve(ProposalId(12), None), &VaultRefusal::NotVerified);

    let mut c = seat("c", &b, b.blocks.clone());
    let id = match c.cmd_vault_grant(sid.clone(), "d".into()).expect("proposed") {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected: {other:?}"),
    };
    let payload = c.proposals.get(&id).expect("the card").payload.clone();
    assert_eq!(payload, grant_op(&sid, "d", id), "grant_id binds the minted id");
    assert!(c.chain.pending_sigs.get(&id).is_some_and(|p| p.sigs.iter().any(|s| s.member == "c")));
    assert!(st.receive_proposed(id, Surface::Vault, payload.clone(), "c"));
    st.cmd_approve(ProposalId(id), None).expect("an honest grant is approved");

    // the same payload on a card whose id it does not bind is never signed
    let mut twin = seat("b", &b, b.blocks.clone());
    twin.proposals.insert(id, card(payload.clone(), "c"));
    twin.proposals.insert(id + 4, card(payload, "c"));
    refused(twin.cmd_approve(ProposalId(id + 4), None), &VaultRefusal::NotVerified);

    assert!(matches!(c.cmd_vault_grant(sid.clone(), "e".into()), Err(MoltError::BadPayload(_))));
    assert!(matches!(c.cmd_vault_grant("ab".repeat(32), "d".into()), Err(MoltError::BadPayload(_))));
}

#[test]
fn a_grant_on_a_replaced_version_is_void_and_unanswered() {
    let (mut b, _, _, sid_x) = deposited();
    let live = b.commit(applied(12, grant_op(&sid_x, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(live));
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 1, "a valid grant is answered once final");

    let (y, _) = deposit_over(&b, "a", "n", "two", &sid_x);
    let replace = b.commit(applied(14, op(&y)), &["a", "b"]);
    let void = b.commit(applied(16, grant_op(&sid_x, "d", 16)), &["a", "b"]);
    wire(&mut c, "a", 2, WorkspaceEvent::Committed(replace));
    wire(&mut c, "a", 3, WorkspaceEvent::Committed(void));
    settle(&mut c);
    assert_eq!(c.chain.head.as_ref().map(|h| h.height), Some(4));
    assert_eq!(answers_sent(&c).len(), 1, "a void grant is not answered");

    let view = c.vault_view();
    for gid in [grant_id(&sid_x, "d", 12), grant_id(&sid_x, "d", 16)] {
        assert_eq!(grant_card_of(&view, &gid).state, VaultGrantState::Void);
        c.cmd_net_vault_ask(&"d".to_string(), gid).expect("ack");
    }
    assert_eq!(answers_sent(&c).len(), 1, "nobody answers a replaced version");

    let mut d = seat("d", &b, b.blocks.clone());
    refused(d.cmd_vault_read(sid_x), &VaultRefusal::NotTheReader);
}

/// `d` reads; `b` and `c` hold shares and answer. Height 1 the deposit,
/// then one grant to `d` per id in `ids`.
fn granted(ids: &[u64]) -> (Builder, VaultDeposit, Vec<u8>, String) {
    let (mut b, x, xf, sid) = deposited();
    for id in ids {
        b.commit(applied(*id, grant_op(&sid, "d", *id)), &["a", "b"]);
    }
    (b, x, xf, sid)
}

/// `member`'s answers to every grant of `b`, as a holder applying them.
fn answers_of(member: &str, b: &Builder) -> Vec<(String, String)> {
    let mut st = seat(member, b, b.blocks[..2].to_vec());
    for (i, blk) in b.blocks[2..].iter().enumerate() {
        wire(&mut st, "a", u64::try_from(i + 1).expect("small"), WorkspaceEvent::Committed(blk.clone()));
        settle(&mut st);
    }
    answers_sent(&st)
}

fn reader(b: &Builder, x: &VaultDeposit, xf: &[u8]) -> crate::State {
    let mut d = seat("d", b, b.blocks.clone());
    hold(&mut d, b, x, xf);
    d
}

#[test]
fn an_answer_for_another_grant_does_not_open() {
    let (b, x, xf, sid) = granted(&[12, 14]);
    let (g1, g2) = (grant_id(&sid, "d", 12), grant_id(&sid, "d", 14));
    let from_c = answers_of("c", &b);
    let enc1 = from_c.iter().find(|(g, _)| *g == g1).map(|(_, e)| e.clone()).expect("c answered g1");
    let mut d = reader(&b, &x, &xf);
    let c = "c".to_string();

    d.cmd_net_vault_resp(&c, g2.clone(), SecretHex(enc1.clone())).expect("ack");
    let v = d.vault_view();
    assert_eq!(grant_card_of(&v, &g2).bad_answers, ["c"]);
    assert_eq!(d.vault_have(&sid), 1, "only the own share");

    d.cmd_net_vault_resp(&c, g1.clone(), SecretHex(enc1)).expect("ack");
    assert_eq!(d.vault_have(&sid), 2);
    assert!(grant_card_of(&d.vault_view(), &g1).bad_answers.is_empty());
}

#[test]
fn an_answer_is_attributed_to_its_mls_sender() {
    let (b, x, xf, sid) = granted(&[12]);
    let g = grant_id(&sid, "d", 12);
    let (_, enc_b) = answers_of("b", &b).pop().expect("b answered");
    let mut d = reader(&b, &x, &xf);

    // c relays b's answer: sealed for seat b, it opens nothing as c
    d.cmd_net_vault_resp(&"c".to_string(), g.clone(), SecretHex(enc_b.clone())).expect("ack");
    assert_eq!(d.vault_have(&sid), 1);
    assert_eq!(grant_card_of(&d.vault_view(), &g).bad_answers, ["c"]);

    d.cmd_net_vault_resp(&"b".to_string(), g.clone(), SecretHex(enc_b)).expect("ack");
    assert_eq!(d.vault_have(&sid), 2, "b's own answer counts, once");
    // a non-holder's frame is not even judged
    d.cmd_net_vault_resp(&"a".to_string(), g.clone(), SecretHex("00".repeat(80))).expect("ack");
    assert_eq!(grant_card_of(&d.vault_view(), &g).bad_answers, ["c"]);
}

#[test]
fn answers_seal_to_the_founding_vault_pk_of_the_reader() {
    let (b, _, _, sid) = granted(&[12]);
    let g = grant_id(&sid, "d", 12);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    // a working table naming another key for d is never used
    if let Some(r) = c.replica.as_mut() {
        if let Some(i) = r.identities.iter_mut().find(|i| i.member == "d") {
            i.vault_pk = molt_vault::vault_keypair(&seed_of("b")).1;
        }
    }
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    settle(&mut c);
    let (_, enc) = answers_sent(&c).pop().expect("c answered");
    let enc = hex::decode(enc).expect("hex");
    let aad = resp_aad(&b.republic_id, &g, "c");
    let (d_sk, _) = molt_vault::vault_keypair(&seed_of("d"));
    molt_vault::open_resp(&d_sk, &enc, &aad).expect("opens with d's founding key");
    for other in ["a", "b"] {
        let (sk, _) = molt_vault::vault_keypair(&seed_of(other));
        for seat in SEATS {
            assert!(
                molt_vault::open_resp(&sk, &enc, &resp_aad(&b.republic_id, &g, seat)).is_err(),
                "{other} opened an answer for d"
            );
        }
    }
}

/// Collects every formatted tracing line.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut b) = self.0.lock() {
            b.extend_from_slice(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().expect("lock").clone()).expect("utf8")
    }
}

fn captured<T>(f: impl FnOnce() -> T) -> (T, String) {
    let cap = Captured::default();
    let sink = cap.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .finish();
    let out = crate::tests::with_log(subscriber, f);
    (out, cap.text())
}

#[test]
fn a_bad_answer_names_its_seat_and_the_read_still_succeeds_with_m_good() {
    let (b, x, xf, sid) = granted(&[12]);
    let g = grant_id(&sid, "d", 12);
    let mut d = reader(&b, &x, &xf);
    let mut events = d.subscribe_events();

    // c seals a share off the polynomial, properly, to d
    let d_pk = &ctx_of(&b).holders_in_genesis_order[3].2;
    let mut rng = os_rng().expect("rng");
    let garbage = molt_vault::seal_resp(d_pk, &Share::from_bytes([9; 32]), &resp_aad(&b.republic_id, &g, "c"), &mut rng)
        .expect("sealed");
    d.cmd_net_vault_resp(&"c".to_string(), g.clone(), SecretHex(hex::encode(garbage))).expect("ack");
    match d.cmd_vault_read(sid.clone()).expect("pending") {
        Reply::VaultPending { have: 1, need: 2, .. } => {}
        other => panic!("unexpected: {other:?}"),
    }
    assert!(d.vault_grants.sent.iter().any(|f| matches!(f, VaultFrame::Ask(a) if a.grant_id == g)), "it asked");
    assert!(!std::iter::from_fn(|| events.try_recv().ok()).any(|e| matches!(e, molt_core::Event::VaultReadable { .. })));

    let (_, enc_b) = answers_of("b", &b).pop().expect("b answered");
    d.cmd_net_vault_resp(&"b".to_string(), g.clone(), SecretHex(enc_b)).expect("ack");
    assert!(std::iter::from_fn(|| events.try_recv().ok())
        .any(|e| matches!(e, molt_core::Event::VaultReadable { secret_id } if secret_id == sid)));
    let card = grant_card_of(&d.vault_view(), &g).clone();
    assert_eq!((card.answers, card.need, card.state), (2, 2, VaultGrantState::Committed));
    assert_eq!(card.bad_answers, ["c"]);
    match d.cmd_vault_read(sid.clone()).expect("read") {
        Reply::VaultText { text, name, .. } => assert_eq!((text.0.as_str(), name.as_str()), ("one", "n")),
        other => panic!("unexpected: {other:?}"),
    }

    let mut b_seat = seat("b", &b, b.blocks.clone());
    refused(b_seat.cmd_vault_read(sid), &VaultRefusal::NotTheReader);
}

/// What `st` would write: the snapshot its log replays to, the grant part
/// of `transport.state`, the cards, the chain and the view.
fn persisted(st: &crate::State) -> Vec<(&'static str, String)> {
    let mut ts = molt_core::TransportState::default();
    merge_displaced(&mut ts, &st.vault_grants.displaced);
    vec![
        ("snapshot", serde_json::to_string(&st.snapshot_now()).expect("json")),
        ("transport", serde_json::to_string(&ts).expect("json")),
        ("cards", serde_json::to_string(&st.proposals).expect("json")),
        ("chain", serde_json::to_string(&st.chain.blocks).expect("json")),
        ("view", serde_json::to_string(&st.vault_view()).expect("json")),
    ]
}

#[test]
fn the_plaintext_is_never_persisted() {
    let mut b = Builder::vault();
    let text = "quartz-lantern-73";
    let (x, xf) = deposit(&b, "a", "n", text);
    b.commit(applied(10, op(&x)), &["a", "b"]);
    let sid = secret_id(&b.republic_id, &x);
    b.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let (_, enc_c) = answers_of("c", &b).pop().expect("c answered");
    let mut d = reader(&b, &x, &xf);
    let (reply, logs) = captured(|| {
        d.cmd_net_vault_resp(&"c".to_string(), grant_id(&sid, "d", 12), SecretHex(enc_c)).expect("ack");
        let reply = d.cmd_vault_read(sid.clone()).expect("read");
        tracing::debug!(?reply, "dispatch");
        reply
    });
    assert!(matches!(&reply, Reply::VaultText { text: t, .. } if t.0 == text));
    assert!(logs.contains("dispatch"), "the capture works");
    assert!(!logs.contains(text), "a log line carries the text");
    assert!(!format!("{reply:?}").contains(text));
    for (what, s) in persisted(&d) {
        assert!(!s.contains(text), "the text is in the {what}");
    }
}

#[test]
fn opened_shares_are_never_persisted() {
    let (mut b, x, xf, sid) = deposited();
    let ctx = ctx_of(&b);
    let c_share = {
        let c = seat("c", &b, b.blocks.clone());
        hex::encode(c.vault_my_share(&x, &ctx).expect("c's share").as_bytes())
    };
    let (states, logs) = captured(|| {
        // c verifies a pending deposit of the same version
        let mut v = seat("c", &b, b.blocks[..1].to_vec());
        assert!(v.receive_proposed(10, Surface::Vault, op(&x), "a"));
        hold(&mut v, &b, &x, &xf);
        v.cmd_approve(ProposalId(10), None).expect("c verifies");

        b.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
        let mut c = seat("c", &b, b.blocks[..2].to_vec());
        wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
        settle(&mut c);
        let (_, enc) = answers_sent(&c).pop().expect("c answered");
        let mut d = reader(&b, &x, &xf);
        d.cmd_net_vault_resp(&"c".to_string(), grant_id(&sid, "d", 12), SecretHex(enc)).expect("ack");
        d.cmd_vault_read(sid.clone()).expect("read");
        vec![v, c, d]
    });
    assert!(!logs.contains(&c_share), "a log line carries the share");
    for st in &states {
        let frames = st.vault_grants.sent.iter().map(|f| String::from_utf8_lossy(&f.to_frame()).to_string()).collect::<String>();
        for (what, s) in persisted(st).into_iter().chain([("frames", frames)]) {
            assert!(!s.contains(&c_share), "the share is in the {what}");
        }
    }
}

#[test]
fn a_reorged_grant_is_not_answered_twice_and_stays_audited() {
    let (b, _, _, sid) = deposited();
    let fork_base = b.clone();
    let gid = grant_id(&sid, "d", 12);
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 1);

    let z = contender(&fork_base, &g_block);
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(z.clone()));
    assert_eq!(c.chain.blocks.last(), Some(&z), "the grant was displaced");
    let card = grant_card_of(&c.vault_view(), &gid).clone();
    assert_eq!((card.state, card.name.as_str(), card.reader.as_str()), (VaultGrantState::Displaced, "n", "d"));
    assert_eq!(c.vault_grants.displaced.len(), 1, "the audit line is kept");

    // the re-vote commits on the new branch: audited, not answered again
    let mut win = fork_base;
    win.push(z);
    let again = win.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut c, "b", 2, WorkspaceEvent::Committed(again));
    settle(&mut c);
    assert_eq!(c.chain.head.as_ref().map(|h| h.height), Some(3));
    assert_eq!(answers_sent(&c).len(), 1, "answered once");
    let v = c.vault_view();
    assert_eq!(v.grants.iter().filter(|g| g.grant_id == gid).count(), 1);
    assert_eq!(grant_card_of(&v, &gid).state, VaultGrantState::Committed);

    // the reader may still ask
    c.cmd_net_vault_ask(&"d".to_string(), gid.clone()).expect("ack");
    assert_eq!(answers_sent(&c).len(), 2, "an ask is answered");
    c.cmd_net_vault_ask(&"d".to_string(), gid.clone()).expect("ack");
    c.cmd_net_vault_ask(&"b".to_string(), gid).expect("ack");
    assert_eq!(answers_sent(&c).len(), 2, "once per ten seconds, and only to the reader");
}

#[test]
fn a_seat_without_a_vault_seed_neither_grants_nor_answers() {
    let (b, _, _, sid) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    c.vault_seed = None;
    refused(c.cmd_vault_grant(sid, "d".into()), &VaultRefusal::NoVaultKey);
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    assert!(answers_sent(&c).is_empty());
}

#[test]
fn a_base_pending_seat_queues_its_answer() {
    let (b, _, _, _) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    c.vault_seams.set_base_pending(true);
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    final_all(&mut c);
    assert!(answers_sent(&c).is_empty());
    c.vault_seams.set_base_pending(false);
    c.vault_flush_queued();
    assert_eq!(answers_sent(&c).len(), 1);

    let mut d = seat("d", &b, b.blocks.clone());
    d.vault_seams.set_base_pending(true);
    assert!(matches!(d.cmd_vault_read(String::new()), Err(MoltError::VaultBasePending { .. })));
}

fn line(gid: &str) -> VaultDisplacedGrant {
    VaultDisplacedGrant { grant_id: gid.to_string(), name: "n".to_string(), reader: "d".to_string() }
}

#[test]
fn displaced_persists_merge_in_any_order_and_survive_a_reopen() {
    let (b, _, _, sid) = deposited();
    let (g1, g2) = (grant_id(&sid, "d", 12), grant_id(&sid, "d", 14));
    // one reorg, two persist tasks: the longer snapshot lands first
    let mut ts = molt_core::TransportState::default();
    assert!(merge_displaced(&mut ts, &[line(&g1), line(&g2)]));
    merge_displaced(&mut ts, &[line(&g1)]);
    assert!(!merge_displaced(&mut ts, &[line(&g2)]), "nothing new");
    let on_disk: molt_core::TransportState =
        serde_json::from_str(&serde_json::to_string(&ts).expect("json")).expect("json");

    let mut c = seat("c", &b, b.blocks.clone());
    c.vault_load_grants(&on_disk);
    let v = c.vault_view();
    for g in [&g1, &g2] {
        assert_eq!(grant_card_of(&v, g).state, VaultGrantState::Displaced);
    }
}

#[test]
fn a_pending_read_asks_once_per_ten_seconds() {
    let (b, x, xf, sid) = granted(&[12]);
    let mut d = reader(&b, &x, &xf);
    for _ in 0..2 {
        assert!(matches!(d.cmd_vault_read(sid.clone()), Ok(Reply::VaultPending { have: 1, need: 2, .. })));
    }
    let asks = d.vault_grants.sent.iter().filter(|f| matches!(f, VaultFrame::Ask(_))).count();
    assert_eq!(asks, 1);
}

#[test]
fn a_grant_recommitted_after_a_reopen_is_not_answered_again() {
    let (b, _, _, sid) = deposited();
    let change = applied(12, grant_op(&sid, "d", 12));
    let link = |blk: &ChainBlock| molt_storage::content_hash(&molt_core::chain::block_link_bytes(&b.republic_id, blk));
    let mut twins: Vec<ChainBlock> = [["a", "b"], ["a", "c"], ["a", "d"], ["b", "c"], ["b", "d"], ["c", "d"]]
        .iter()
        .map(|s| b.seal(2, change.clone(), s))
        .collect();
    twins.sort_by_key(|blk| link(blk));
    let (win, lose) = (twins[0].clone(), twins[5].clone());
    // c answered `lose` before it closed; it reopens on that chain
    let mut chain = b.blocks.clone();
    chain.push(lose);
    let mut c = seat("c", &b, chain);
    // an older snapshot: no answered set yet
    c.vault_load_grants(&molt_core::TransportState::default());

    // the same grant at the same height wins the tie-break: kept, re-applied
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(win.clone()));
    assert_eq!(c.chain.blocks.last(), Some(&win), "the twin was adopted");
    settle(&mut c);
    assert!(answers_sent(&c).is_empty(), "answered again after a reopen");
}

#[test]
fn an_answer_that_was_not_queued_is_not_counted() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    c.grants_rt().publish_fails = true;
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    settle(&mut c);
    assert!(!c.vault_grants.answered.contains(&gid), "a dropped answer counts as answered");

    c.cmd_net_vault_ask(&"d".to_string(), gid.clone()).expect("ack");
    c.grants_rt().publish_fails = false;
    c.cmd_net_vault_ask(&"d".to_string(), gid).expect("ack");
    assert_eq!(answers_sent(&c).len(), 3, "a dropped answer throttles the next ask");
}

#[test]
fn a_grant_queued_then_displaced_is_answered_once_when_it_recommits() {
    let (b, _, _, sid) = deposited();
    let fork_base = b.clone();
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    c.vault_seams.set_base_pending(true);
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    assert!(answers_sent(&c).is_empty(), "queued");

    let z = contender(&fork_base, &g_block);
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(z.clone()));
    assert_eq!(c.vault_grants.displaced.len(), 1, "the audit line is kept");

    c.vault_seams.set_base_pending(false);
    c.vault_flush_queued();
    let mut win = fork_base;
    win.push(z);
    let again = win.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut c, "b", 2, WorkspaceEvent::Committed(again));
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 1, "answered exactly once");
}

/// A block at `g_block`'s height on `fork_base` that wins the tip tie-break.
fn contender(fork_base: &Builder, g_block: &ChainBlock) -> ChainBlock {
    let link = |blk: &ChainBlock| molt_storage::content_hash(&molt_core::chain::block_link_bytes(&fork_base.republic_id, blk));
    (100..)
        .map(|n| {
            fork_base.seal(
                2,
                ChainChange::Applied { proposal_id: n, surface: Surface::Memory, payload: serde_json::json!({ "op": "add_note", "id": n }) },
                &["a", "b"],
            )
        })
        .find(|z| link(z) < link(g_block))
        .expect("a smaller contender")
}

#[tokio::test]
async fn a_displaced_line_reaches_the_disk_and_survives_a_reopen() {
    let (b, _, _, sid) = deposited();
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    let _tmp = crate::net::vault_payload::tests::attach_storage(&mut c, &[]);
    let dir = c.active.as_ref().expect("active").dir.clone();
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(contender(&b, &g_block)));
    assert_eq!(c.vault_grants.displaced.len(), 1);

    let handle = c.active.as_ref().expect("active").handle.clone();
    let mut on_disk = Vec::new();
    for _ in 0..200 {
        on_disk = handle.load_transport_state().await.vault_displaced;
        if !on_disk.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(on_disk.len(), 1, "the audit line was written");
    handle.close(None);
    let (ws, _) = molt_storage::open_workspace(&dir).expect("reopen");
    assert_eq!(ws.read_transport_state().vault_displaced, c.vault_grants.displaced);
}

#[test]
fn a_grant_at_the_open_cap_is_refused() {
    let (b, _, _, sid) = deposited();
    let mut c = seat("c", &b, b.blocks.clone());
    crate::chain::test_support::fill_to_open_cap(&mut c);
    let (seq, next_id) = (c.next_seq, c.next_id);
    let r = c.cmd_vault_grant(sid, "d".into());
    assert!(matches!(r, Err(MoltError::OpenProposalsCap(64))), "{r:?}");
    assert_eq!((c.next_seq, c.next_id), (seq, next_id), "nothing recorded or minted");
}

/// G2 KEYSTONE (effect gate E-V): a grant displaced before F passes never
/// sends a share, neither on commit, nor on an ask, nor on the beat.
#[test]
fn a_grant_displaced_before_final_never_sends_a_share() {
    let (b, _, _, sid) = deposited();
    let gid = grant_id(&sid, "d", 12);
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    assert!(!c.is_final(2), "b and d have not reported");
    sweep(&mut c, crate::now_secs());
    c.cmd_net_vault_ask(&"d".to_string(), gid.clone()).expect("ack");
    assert!(answers_sent(&c).is_empty(), "a share left before final");
    assert_eq!(c.vault_answers_waiting(), vec![(gid.clone(), 2)]);

    wire(&mut c, "b", 1, WorkspaceEvent::Committed(contender(&b, &g_block)));
    settle(&mut c);
    c.cmd_net_vault_ask(&"d".to_string(), gid).expect("ack");
    assert!(answers_sent(&c).is_empty(), "a displaced grant was answered");
    assert!(c.vault_answers_waiting().is_empty());
}

/// Once final, the reader's ask is answered, and the beat answers a grant
/// nobody asked for; an ask counts as the answer.
#[test]
fn a_final_grant_is_answered_once_by_the_ask_or_the_beat() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    assert!(answers_sent(&c).is_empty());
    final_all(&mut c);
    c.cmd_net_vault_ask(&"d".to_string(), gid).expect("ack");
    assert_eq!(answers_sent(&c).len(), 1, "the first ask after final is answered");
    sweep(&mut c, crate::now_secs());
    assert_eq!(answers_sent(&c).len(), 1, "the beat does not answer again");

    let mut e = seat("b", &b, b.blocks[..2].to_vec());
    wire(&mut e, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    settle(&mut e);
    settle(&mut e);
    assert_eq!(answers_sent(&e).len(), 1, "the beat answers once");
}

/// G2 KEYSTONE: a grant answered before a restart is not answered again
/// (through the real writer and the file).
#[tokio::test]
async fn a_grant_answered_before_a_restart_is_not_answered_again() {
    let (b, _, _, sid) = granted(&[12]);
    let (mut c, _tmp) = stored("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    settle(&mut c);
    finish_answers(&mut c);
    assert_eq!(answers_sent(&c).len(), 1);
    assert_eq!(on_disk(&c).await.vault_answered, Some(vec![grant_id(&sid, "d", 12)]));

    let (mut again, _t2) = restarted(&c, "c", &b, b.blocks.clone()).await;
    settle(&mut again);
    assert!(answers_sent(&again).is_empty(), "answered again after a restart");
}

/// The case the per-incarnation heuristic covered: answered, displaced,
/// reopened, then re-committed - never answered twice.
#[tokio::test]
async fn a_grant_answered_then_displaced_is_not_answered_after_a_reopen_and_recommit() {
    let (b, _, _, sid) = deposited();
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let (mut c, _tmp) = stored("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    settle(&mut c);
    finish_answers(&mut c);
    assert_eq!(answers_sent(&c).len(), 1);
    let z = contender(&b, &g_block);
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(z.clone()));

    let mut win = b.clone();
    win.push(z);
    let (mut again, _t2) = restarted(&c, "c", &b, win.blocks.clone()).await;
    let recommit = win.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut again, "b", 2, WorkspaceEvent::Committed(recommit));
    settle(&mut again);
    assert!(answers_sent(&again).is_empty(), "answered twice across a reopen");
}

/// G2 KEYSTONE: a grant pending at shutdown is answered after the restart
/// once F passes, and not before.
#[tokio::test]
async fn a_grant_pending_at_shutdown_is_answered_after_the_restart_once_final() {
    let (b, _, _, sid) = granted(&[12]);
    let (mut c, _tmp) = stored("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    assert!(answers_sent(&c).is_empty());
    let ts = on_disk(&c).await;
    assert!(ts.vault_applied.contains_key(&grant_id(&sid, "d", 12)), "the mark reached the disk");

    let (mut again, _t2) = restarted(&c, "c", &b, b.blocks.clone()).await;
    sweep(&mut again, crate::now_secs());
    assert!(answers_sent(&again).is_empty(), "answered before final");
    settle(&mut again);
    finish_answers(&mut again);
    assert_eq!(answers_sent(&again).len(), 1, "never answered after the restart");
}

/// A workspace written before the gate keeps the old open rule once: every
/// applied grant counts as answered, and the set is written from then on.
#[tokio::test]
async fn an_older_snapshot_counts_every_applied_grant_as_answered() {
    let (b, _, _, sid) = granted(&[12]);
    let (mut c, _tmp) = stored("c", &b, b.blocks.clone());
    c.vault_load_grants(&molt_core::TransportState::default());
    settle(&mut c);
    assert!(answers_sent(&c).is_empty());
    assert_eq!(on_disk(&c).await.vault_answered, Some(vec![grant_id(&sid, "d", 12)]));
}

/// `c` holding grant 12 applied at height 2, unfinal, with `waited` seconds
/// on its mark.
fn waiting(b: &Builder, waited: u64) -> crate::State {
    let mut c = seat("c", b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    for m in c.grants_rt().applied.values_mut() {
        m.waited = waited;
    }
    c
}

/// G2 KEYSTONE (OD2): a grant still applied after 24 h this seat observed
/// is answered unfinal, and the observed time survives a restart.
#[tokio::test]
async fn a_grant_unfinal_for_24_observed_hours_is_answered_across_a_restart() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let (mut c, _tmp) = stored("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    let block = c.vault_grants.applied.get(&gid).expect("marked at the commit").block.clone();
    // one beat short of the bound, written the way the beat writes it
    let mark = VaultApplyMark { block, waited: FINAL_WAIT_MAX_SECS - BEAT_STEP_MAX_SECS };
    c.active.as_ref().expect("storage").handle.save_vault_answers(vec![molt_core::vault::VaultAnswerOp::Mark(gid, mark)]);

    let (mut again, _t2) = restarted(&c, "c", &b, b.blocks.clone()).await;
    assert!(!again.is_final(2));
    let t = crate::now_secs();
    sweep(&mut again, t);
    assert!(answers_sent(&again).is_empty(), "answered before the bound");
    sweep(&mut again, t + BEAT_STEP_MAX_SECS);
    finish_answers(&mut again);
    assert_eq!(answers_sent(&again).len(), 1, "the bound did not answer");
    assert!(again.vault_answers_waiting().is_empty());
}

/// The observed wait reaches the disk as it grows.
#[tokio::test]
async fn the_observed_wait_reaches_the_disk() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let (mut c, _tmp) = stored("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    let t = crate::now_secs();
    for k in 0..=5 {
        sweep(&mut c, t + k * BEAT_STEP_MAX_SECS);
    }
    assert_eq!(on_disk(&c).await.vault_applied.get(&gid).map(|m| m.waited), Some(5 * BEAT_STEP_MAX_SECS));
}

/// The bound counts seconds this seat observed: a clock jump forward, or a
/// box asleep, counts as one capped beat.
#[test]
fn a_clock_jump_counts_as_one_capped_beat() {
    let (b, _, _, _) = granted(&[12]);
    let mut c = waiting(&b, 0);
    let t = crate::now_secs();
    sweep(&mut c, t);
    sweep(&mut c, t + 2 * FINAL_WAIT_MAX_SECS);
    assert_eq!(c.vault_grants.applied.values().map(|m| m.waited).collect::<Vec<_>>(), vec![BEAT_STEP_MAX_SECS]);
    sweep(&mut c, t);
    assert_eq!(c.vault_grants.applied.values().map(|m| m.waited).collect::<Vec<_>>(), vec![BEAT_STEP_MAX_SECS], "a clock going back counts nothing");
    assert!(answers_sent(&c).is_empty());
}

/// No mark means no 24 h exit: an unmarked waiting grant starts at zero.
#[tokio::test]
async fn an_unmarked_grant_starts_its_wait_at_zero() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let (c, _tmp) = stored("c", &b, b.blocks.clone());
    let ts = molt_core::TransportState { vault_answered: Some(Vec::new()), ..molt_core::TransportState::default() };
    let mut again = c;
    again.vault_load_grants(&ts);
    assert_eq!(again.vault_grants.applied.get(&gid).map(|m| m.waited), Some(0));
    sweep(&mut again, crate::now_secs());
    assert!(answers_sent(&again).is_empty(), "an unmarked grant timed out");
    assert_eq!(on_disk(&again).await.vault_applied.get(&gid).map(|m| m.waited), Some(0));
}

/// A mark for a block no longer held, or for a grant no longer applied, is
/// dropped at the open (a crash between displace and its save).
#[test]
fn a_stale_mark_is_dropped_at_the_open() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let mut ts = molt_core::TransportState { vault_answered: Some(Vec::new()), ..molt_core::TransportState::default() };
    let old = VaultApplyMark { block: "ab".repeat(32), waited: FINAL_WAIT_MAX_SECS };
    ts.vault_applied.insert(gid.clone(), old);
    ts.vault_applied.insert("gone".to_string(), VaultApplyMark::default());
    let mut c = seat("c", &b, b.blocks.clone());
    c.vault_load_grants(&ts);
    assert_eq!(c.vault_grants.applied.keys().collect::<Vec<_>>(), vec![&gid]);
    assert_eq!(c.vault_grants.applied.get(&gid).map(|m| m.waited), Some(0), "the other block's wait carried over");
    sweep(&mut c, crate::now_secs());
    assert!(answers_sent(&c).is_empty());
}

/// The bound never answers a displaced grant; a re-apply starts afresh.
#[test]
fn the_24_hour_bound_never_answers_a_displaced_grant() {
    let (b, _, _, sid) = deposited();
    let gid = grant_id(&sid, "d", 12);
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    for m in c.grants_rt().applied.values_mut() {
        m.waited = FINAL_WAIT_MAX_SECS - 1;
    }
    let z = contender(&b, &g_block);
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(z.clone()));
    assert!(!c.vault_grants.applied.contains_key(&gid), "the wait is dropped with the block");
    let t = crate::now_secs();
    sweep(&mut c, t);
    sweep(&mut c, t + 60);
    assert!(answers_sent(&c).is_empty());

    let mut win = b;
    win.push(z);
    let again = win.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut c, "b", 2, WorkspaceEvent::Committed(again));
    sweep(&mut c, t + 120);
    assert_eq!(c.vault_grants.applied.get(&gid).map(|m| m.waited), Some(BEAT_STEP_MAX_SECS));
    assert!(answers_sent(&c).is_empty(), "the displaced apply's wait carried over");
}

/// Decided: a grant the new branch keeps, but in ANOTHER block, waits
/// afresh (the mark is keyed to the block).
#[test]
fn a_grant_kept_in_another_block_starts_a_fresh_wait() {
    let (b, _, _, sid) = deposited();
    let gid = grant_id(&sid, "d", 12);
    let change = applied(12, grant_op(&sid, "d", 12));
    let link = |blk: &ChainBlock| molt_storage::content_hash(&molt_core::chain::block_link_bytes(&b.republic_id, blk));
    let mut twins: Vec<ChainBlock> = [["a", "b"], ["a", "c"], ["a", "d"], ["b", "c"], ["b", "d"], ["c", "d"]]
        .iter()
        .map(|s| b.seal(2, change.clone(), s))
        .collect();
    twins.sort_by_key(|blk| link(blk));
    let (win, lose) = (twins[0].clone(), twins[5].clone());
    let mut chain = b.blocks.clone();
    chain.push(lose);
    let mut c = seat("c", &b, chain);
    c.vault_load_grants(&molt_core::TransportState { vault_answered: Some(Vec::new()), ..Default::default() });
    for m in c.grants_rt().applied.values_mut() {
        m.waited = FINAL_WAIT_MAX_SECS;
    }
    let before = c.vault_grants.applied.get(&gid).map(|m| m.block.clone());
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(win.clone()));
    assert_eq!(c.chain.blocks.last(), Some(&win), "the twin was adopted");
    // before any beat: the old block's full wait opens nothing
    c.cmd_net_vault_ask(&"d".to_string(), gid.clone()).expect("ack");
    assert!(answers_sent(&c).is_empty(), "another block's wait answered");
    let t = crate::now_secs();
    sweep(&mut c, t);
    sweep(&mut c, t + 60);
    let mark = c.vault_grants.applied.get(&gid).cloned().expect("a mark");
    assert_ne!(Some(mark.block), before, "the mark follows the block");
    assert!(mark.waited <= BEAT_STEP_MAX_SECS, "the wait carried across blocks");
    assert!(answers_sent(&c).is_empty());
}

/// An abandoned branch never times out, and nothing is answered on it.
#[test]
fn an_abandoned_branch_never_answers_by_the_bound() {
    let (b, _, _, sid) = granted(&[12]);
    let mut c = waiting(&b, FINAL_WAIT_MAX_SECS);
    c.chain.branch.file.abandoned = Some(molt_core::branch::BranchAbandoned { base_height: 1, by: vec!["a".into()], height: 3 });
    sweep(&mut c, crate::now_secs());
    c.cmd_net_vault_ask(&"d".to_string(), grant_id(&sid, "d", 12)).expect("ack");
    assert!(answers_sent(&c).is_empty(), "answered on an abandoned branch");
    assert!(matches!(c.handle(molt_core::Command::ReleaseEffects), Err(MoltError::Branch(_))));
    assert!(answers_sent(&c).is_empty());

    // nothing accrues there either: a lost branch.state must not time it out
    let mut e = waiting(&b, FINAL_WAIT_MAX_SECS - BEAT_STEP_MAX_SECS);
    e.chain.branch.file.abandoned = Some(molt_core::branch::BranchAbandoned { base_height: 1, by: vec!["a".into()], height: 3 });
    let t = crate::now_secs();
    sweep(&mut e, t);
    sweep(&mut e, t + BEAT_STEP_MAX_SECS);
    let waited: Vec<u64> = e.vault_grants.applied.values().map(|m| m.waited).collect();
    assert_eq!(waited, vec![FINAL_WAIT_MAX_SECS - BEAT_STEP_MAX_SECS], "the wait accrued while abandoned");
}

/// No mark, no exit: a grant answered, displaced, then re-applied unfinal in
/// a new block (the commit marks nothing, it counts as answered) is not
/// answered on an ask.
#[test]
fn a_reapplied_answered_grant_without_a_mark_is_not_answered_on_ask() {
    let (b, _, _, sid) = deposited();
    let gid = grant_id(&sid, "d", 12);
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 1);
    let z = contender(&b, &g_block);
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(z.clone()));
    let mut win = b;
    win.push(z);
    let again = win.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut c, "b", 2, WorkspaceEvent::Committed(again));
    assert!(!c.is_final(3), "the re-apply is not final");
    assert!(!c.vault_grants.applied.contains_key(&gid), "no mark");
    c.cmd_net_vault_ask(&"d".to_string(), gid).expect("ack");
    assert_eq!(answers_sent(&c).len(), 1, "an unmarked unfinal grant was answered");
}

/// A refused answer is remembered: the beat does not retry it each beat.
#[test]
fn a_refused_answer_is_not_retried_by_the_beat() {
    let (b, _, _, _) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    c.grants_rt().publish_fails = true;
    settle(&mut c);
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 1, "the beat retried a refused answer");
}

fn released(st: &mut crate::State) -> usize {
    match st.handle(molt_core::Command::ReleaseEffects).expect("release") {
        Reply::Released { count } => count,
        other => panic!("unexpected: {other:?}"),
    }
}

/// OD3: `release_effects` answers exactly the waiting grants, once; a
/// second release is a no-op.
#[test]
fn a_release_answers_every_waiting_grant_once() {
    let (b, _, _, _) = granted(&[12, 14]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    for (i, blk) in b.blocks[2..].iter().enumerate() {
        wire(&mut c, "a", u64::try_from(i + 1).expect("small"), WorkspaceEvent::Committed(blk.clone()));
    }
    assert_eq!(c.vault_answers_waiting().len(), 2);
    assert!(answers_sent(&c).is_empty());
    assert_eq!(released(&mut c), 2);
    assert_eq!(answers_sent(&c).len(), 2);
    assert_eq!(released(&mut c), 0, "a second release fires nothing");
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 2, "the beat answered a released grant again");
}

/// G6: a waiting answer is listed in status; the reader's card names the
/// seats its final height waits for, until final.
#[test]
fn a_waiting_answer_is_listed_and_the_readers_card_names_the_wait() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    let listed: Vec<_> = c.effects_waiting().into_iter().map(|e| (e.effect, e.id, e.height)).collect();
    assert_eq!(listed, vec![(molt_core::GatedEffect::VaultAnswer, gid.clone(), 2)]);

    let mut d = seat("d", &b, b.blocks[..2].to_vec());
    wire(&mut d, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    let card_wait = |st: &crate::State| {
        let mut view = VaultView::default();
        fill(st, &mut view);
        grant_card_of(&view, &gid).answers_wait.clone()
    };
    assert!(!d.final_wait().is_empty());
    assert_eq!(card_wait(&d), d.final_wait(), "the reader's card names the wait");
    assert!(card_wait(&c).is_empty(), "a holder's card does not");
    final_all(&mut d);
    assert!(card_wait(&d).is_empty(), "final: nothing waits");
}

/// A final grant is not the release's: it fires nothing, the beat answers.
#[test]
fn a_release_leaves_a_final_grant_to_the_beat() {
    let (b, _, _, _) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    final_all(&mut c);
    assert_eq!(released(&mut c), 0);
    assert!(answers_sent(&c).is_empty());
    sweep(&mut c, crate::now_secs());
    assert_eq!(answers_sent(&c).len(), 1);
}

/// OD3: a release never answers a grant a reorg displaced.
#[test]
fn a_release_never_answers_a_displaced_grant() {
    let (b, _, _, sid) = deposited();
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(contender(&b, &g_block)));
    assert_eq!(released(&mut c), 0);
    assert!(answers_sent(&c).is_empty(), "a displaced grant was released");
}

/// A released grant that a fork then displaces is noted once (the
/// `effect=released_then_displaced` line).
#[test]
fn a_released_then_displaced_grant_is_noted_once() {
    let (b, _, _, sid) = deposited();
    let gid = grant_id(&sid, "d", 12);
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    assert_eq!(released(&mut c), 1);
    assert!(c.vault_grants.released.contains(&gid));
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(contender(&b, &g_block)));
    assert!(!c.vault_grants.released.contains(&gid), "noted and dropped");
}

/// An evicted seat cannot release: the answer could never be sent.
#[test]
fn an_evicted_seat_cannot_release() {
    let (b, _, _, _) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks.clone());
    c.delivery.evicted = true;
    assert!(matches!(c.handle(molt_core::Command::ReleaseEffects), Err(MoltError::SeatEvicted)));
}

/// At a cut the answer state keeps only grants still live or audited.
#[tokio::test]
async fn the_answer_state_is_pruned_to_live_grants() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let (mut c, _tmp) = stored("c", &b, b.blocks.clone());
    let ops = vec![
        molt_core::vault::VaultAnswerOp::Answered(vec![gid.clone(), "gone".to_string()]),
        molt_core::vault::VaultAnswerOp::Mark("gone".to_string(), VaultApplyMark::default()),
    ];
    c.active.as_ref().expect("storage").handle.save_vault_answers(ops);
    let ts = on_disk(&c).await;
    c.vault_load_grants(&ts);
    c.grants_rt().answered.insert("gone".to_string());
    prune_answers(&mut c);
    assert_eq!(c.vault_grants.answered, BTreeSet::from([gid.clone()]));
    assert!(c.vault_grants.applied.is_empty());
    let disk = on_disk(&c).await;
    assert_eq!((disk.vault_answered, disk.vault_applied.len()), (Some(vec![gid]), 0));
}

#[tokio::test]
async fn protected_share_requires_the_active_epoch_and_matches_the_local_seat() {
    let b = Builder::vault();
    let ctx = ctx_of(&b);
    let text = SecretText("test".to_string());
    let input = molt_vault::DepositInput {
        republic_id: &b.republic_id,
        depositor: "a",
        name: "test",
        kind: "text",
        replaces: "",
        text: &text,
        ctx: &ctx,
    };
    let (dep, _, shares) =
        molt_vault::build_protected(&input, 42, b.key("a"), &mut os_rng().expect("rng")).expect("built");
    let id: [u8; 32] = hex::decode(secret_id(&b.republic_id, &dep))
        .expect("hex")
        .try_into()
        .expect("digest");
    for member in ["b", "c"] {
        let (mut st, _tmp) = stored(member, &b, b.blocks.clone());
        st.vault_seed = None;
        let handle = st.active.as_ref().expect("workspace").handle.clone();
        let share = shares.iter().find(|(x, _)| *x == 2).expect("b");
        handle
            .stage_vault_epoch_blocking(id, None, id, zeroize::Zeroizing::new(*share.1.as_bytes()))
            .expect("stage");
        assert!(st.vault_my_share(&dep, &ctx).is_none());
        handle.activate_vault_epoch_blocking(id, None, id).expect("activate");
        assert_eq!(st.vault_my_share(&dep, &ctx).is_some(), member == "b");
    }
}

#[test]
fn protected_reader_signs_the_exact_session_and_each_holder_is_bound() {
    let b = Builder::vault();
    let st = seat("d", &b, b.blocks.clone());
    let ctx = ctx_of(&b);
    let g = VaultGrant {
        reader: "d".into(),
        secret_id: "id".into(),
        grant_id: "gid".into(),
    };
    let session = ReaderSession::new(&st, &g, "epoch".into(), "devices".into()).expect("session");
    let req = &session.request;
    assert!(req.authentic(&st, &g, &ctx));
    let mut changed = req.clone();
    changed.devices.push('x');
    assert!(!changed.authentic(&st, &g, &ctx));
    let mut changed = req.clone();
    changed.epoch.push('x');
    assert!(!changed.authentic(&st, &g, &ctx));
    let mut changed = req.clone();
    changed.nonce = "11".repeat(32);
    assert!(!changed.authentic(&st, &g, &ctx));
    let other = ReaderSession::new(&st, &g, "epoch".into(), "devices".into()).expect("session");
    assert_ne!(other.request.pk, req.pk);
    let mut changed = req.clone();
    changed.pk.clone_from(&other.request.pk);
    assert!(!changed.authentic(&st, &g, &ctx));
    let share = Share::from_bytes([1; 32]);
    let aad = req.binding(&st, &g, "b");
    let sealed = molt_vault::seal_resp(&req.pk, &share, &aad, &mut os_rng().expect("rng")).expect("sealed");
    assert!(molt_vault::open_resp(&session.sk, &sealed, &aad).is_ok());
    assert!(molt_vault::open_resp(&session.sk, &sealed, &req.binding(&st, &g, "c")).is_err());
    assert!(molt_vault::open_resp(&other.sk, &sealed, &aad).is_err());
}

#[tokio::test]
async fn protected_grant_only_answers_the_signed_request_and_discards_on_device_change() {
    fn body(st: &mut crate::State) -> String {
        let q = st.vault_rx.test_queue.as_mut().expect("queue");
        let VaultFrame::Rotation(frame) = q.sent.pop().expect("message") else {
            panic!("legacy frame")
        };
        frame.body.strip_prefix('G').expect("session").to_string()
    }
    let names = ["a", "b", "c", "d"];
    let mut b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
    let ctx = ctx_of(&b);
    let text = SecretText("test".to_string());
    let input = molt_vault::DepositInput {
        republic_id: &b.republic_id,
        depositor: "a",
        name: "test",
        kind: "text",
        replaces: "",
        text: &text,
        ctx: &ctx,
    };
    let (dep, file, shares) =
        molt_vault::build_protected(&input, 42, b.key("a"), &mut os_rng().expect("rng")).expect("built");
    let sid = secret_id(&b.republic_id, &dep);
    let id: [u8; 32] = hex::decode(&sid).expect("hex").try_into().expect("digest");
    b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
    b.commit(applied(10, op(&dep)), &names[..2]);
    b.commit(applied(12, grant_op(&sid, "d", 12)), &names[..2]);
    let gid = grant_id(&sid, "d", 12);
    let (mut holder, _tmp) = stored("b", &b, b.blocks.clone());
    let (mut reader, _tmp2) = stored("d", &b, b.blocks.clone());
    for st in [&mut holder, &mut reader] {
        let x = seat_x(&ctx, &st.member()).expect("seat");
        let share = shares.iter().find(|(i, _)| *i == x).expect("share");
        let handle = st.active.as_ref().expect("workspace").handle.clone();
        handle
            .stage_vault_epoch_blocking(id, None, id, zeroize::Zeroizing::new(*share.1.as_bytes()))
            .expect("stage");
        handle.activate_vault_epoch_blocking(id, None, id).expect("activate");
        st.vault_rx.test_queue = Some(crate::vault::receipts::TestQueue {
            room: 10,
            sent: Vec::new(),
        });
        if st.member() == "d" {
            settle(st);
        }
        assert!(super::super::rotation::eligible(st));
    }
    holder.cmd_net_vault_ask(&"d".to_string(), gid.clone()).expect("legacy");
    assert!(answers_sent(&holder).is_empty());
    assert!(!holder.grants_rt().answered.contains(&gid));
    reader.vault_seed = None;
    hold(&mut reader, &b, &dep, &file);
    assert!(matches!(
        reader.cmd_vault_read(sid.clone()),
        Ok(Reply::VaultPending { have: 1, need: 2, .. })
    ));
    let ask = body(&mut reader);
    on_session(&mut holder, "c", &sid, &ask);
    on_session(&mut holder, "d", "wrong", &ask);
    assert!(!holder.grants_rt().answered.contains(&gid));
    on_session(&mut holder, "d", &sid, &ask);
    assert!(holder.grants_rt().requests.contains_key(&gid));
    assert!(!holder.grants_rt().answered.contains(&gid));
    settle(&mut holder);
    finish_answers(&mut holder);
    assert!(holder.grants_rt().answered.contains(&gid));
    let answer = body(&mut holder);
    on_session(&mut reader, "c", &sid, &answer);
    assert_eq!(reader.vault_have(&sid), 1);
    on_session(&mut reader, "b", &sid, &answer);
    assert_eq!(reader.vault_have(&sid), 2);
    assert!(molt_vault::read(&dep, &b.republic_id, &reader.vault_reader_shares(&sid), &file).is_ok());
    let (tx, rx) = tokio::sync::oneshot::channel();
    reader.deferred_reply = Some(tx);
    assert!(matches!(reader.cmd_vault_read(sid.clone()), Ok(Reply::Ack)));
    assert!(reader.grants_rt().sessions.is_empty());
    assert!(matches!(rx.await.expect("reply"),Ok(Reply::VaultText{text,..}) if text.0 == "test"));
    reader.vault_ask(&sid);
    on_session(&mut reader, "b", &sid, &answer);
    assert_eq!(reader.vault_have(&sid), 1);
    let next = body(&mut reader);
    holder.grants_rt().asked.clear();
    on_session(&mut holder, "d", &sid, &next);
    let second = body(&mut holder);
    on_session(&mut reader, "b", &sid, &second);
    assert_eq!(reader.vault_have(&sid), 2);
    reader.chain.anchors.insert("b".to_string(), "55".repeat(32));
    assert_eq!(reader.vault_have(&sid), 1);
    sweep(&mut reader, crate::now_secs());
    assert!(reader.grants_rt().sessions.is_empty());
    reader.vault_ask(&sid);
    on_session(&mut reader, "b", &sid, &answer);
    assert_eq!(reader.vault_have(&sid), 1);
}

#[tokio::test]
async fn a_resume_lifts_only_a_pause_older_than_its_card() {
    let names = ["a", "b", "c", "d"];
    let mut b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
    let ctx = ctx_of(&b);
    let input = molt_vault::DepositInput {
        republic_id: &b.republic_id,
        depositor: "a",
        name: "test",
        kind: "text",
        replaces: "",
        text: &SecretText("material".into()),
        ctx: &ctx,
    };
    let (dep, _, _) =
        molt_vault::build_protected(&input, 42, b.key("a"), &mut os_rng().expect("rng")).expect("deposit");
    let sid = secret_id(&b.republic_id, &dep);
    let freeze = serde_json::json!({"op":"freeze","secret_id":sid,"frozen":true});
    let resume = serde_json::json!({"op":"freeze","secret_id":sid,"frozen":false});
    b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
    b.commit(applied(10, op(&dep)), &names[..2]);
    let (mut h, _tmp) = stored("b", &b, b.blocks.clone());
    assert!(h.receive_proposed(20, Surface::Vault, resume.clone(), "a"));
    let Ok(Reply::Proposed { id, .. }) = h.cmd_propose(Surface::Vault, freeze) else {
        panic!("a freeze card")
    };
    assert!(id.0 > 20);
    assert!(h.vault_paused(&sid));
    let older = b.commit(applied(20, resume.clone()), &names[..2]);
    wire(&mut h, "a", 1, WorkspaceEvent::Committed(older));
    assert_eq!(h.chain.head.as_ref().map(|t| t.height), Some(3));
    assert!(h.vault_paused(&sid), "that card is older than the pause");
    let newer = b.commit(applied(id.0 + 100, resume), &names[..2]);
    wire(&mut h, "a", 2, WorkspaceEvent::Committed(newer));
    assert_eq!(h.chain.head.as_ref().map(|t| t.height), Some(4));
    assert!(!h.vault_paused(&sid));
}

#[tokio::test]
async fn freeze_pauses_locally_before_vote_and_survives_the_cut_without_blocking_rotation() {
    let names = ["a", "b", "c", "d"];
    let mut b = Builder::new_with_features(&names, 2, &["block-v2", "vault"], true);
    let ctx = ctx_of(&b);
    let input = molt_vault::DepositInput {
        republic_id: &b.republic_id,
        depositor: "a",
        name: "test",
        kind: "text",
        replaces: "",
        text: &SecretText("material".into()),
        ctx: &ctx,
    };
    let (dep, _, shares) =
        molt_vault::build_protected(&input, 42, b.key("a"), &mut os_rng().expect("rng")).expect("deposit");
    let sid = secret_id(&b.republic_id, &dep);
    let id: [u8; 32] = hex::decode(&sid).expect("hex").try_into().expect("digest");
    let freeze = serde_json::json!({"op":"freeze","secret_id":sid,"frozen":true});
    let resume = serde_json::json!({"op":"freeze","secret_id":sid,"frozen":false});
    let (legacy, _, _, legacy_sid) = granted(&[12]);
    let mut old = seat("b", &legacy, legacy.blocks.clone());
    assert!(old
        .cmd_propose(
            Surface::Vault,
            serde_json::json!({"op":"freeze","secret_id":legacy_sid,"frozen":true})
        )
        .is_err());
    b.commit_org(1, "set_features", "vault-rotation", &names[..2]);
    b.commit(applied(10, op(&dep)), &names[..2]);
    let grant = grant_op(&sid, "d", 12);
    b.commit(applied(12, grant.clone()), &names[..2]);
    let (mut h, _tmp) = stored("b", &b, b.blocks.clone());
    let (mut reader, _tmp2) = stored("d", &b, b.blocks.clone());
    let handle = h.active.as_ref().expect("workspace").handle.clone();
    handle
        .stage_vault_epoch_blocking(id, None, id, zeroize::Zeroizing::new(*shares[0].1.as_bytes()))
        .expect("stage");
    handle.activate_vault_epoch_blocking(id, None, id).expect("activate");
    for st in [&mut h, &mut reader] {
        st.vault_rx.test_queue = Some(crate::vault::receipts::TestQueue {
            room: 10,
            sent: Vec::new(),
        });
        settle(st);
    }
    reader.vault_ask(&sid);
    let VaultFrame::Rotation(ask) = reader
        .vault_rx
        .test_queue
        .as_mut()
        .expect("queue")
        .sent
        .pop()
        .expect("request")
    else {
        panic!("protected")
    };
    let body = ask.body.strip_prefix('G').expect("session");
    assert!(!h.vault_paused(&sid));
    let mut invalid = freeze.clone();
    invalid["extra"] = true.into();
    assert!(h.cmd_propose(Surface::Vault, invalid).is_err());
    assert!(!h.vault_paused(&sid));
    assert!(matches!(
        h.cmd_propose(Surface::Vault, freeze.clone()),
        Ok(Reply::Proposed { .. })
    ));
    assert!(h.vault_paused(&sid));
    assert!(!h.vault_state().versions[&sid].deposit.frozen);
    on_session(&mut h, "d", &sid, body);
    assert!(!h.grants_rt().answered.contains(&grant_id(&sid, "d", 12)));
    assert!(h.vault_my_share(&dep, &ctx).is_some());
    b.commit(applied(20, freeze.clone()), &names[..2]);
    reader.adopt_chain(b.blocks.clone());
    assert!(reader.vault_state().versions[&sid].deposit.frozen);
    refused(reader.cmd_vault_read(sid.clone()), &VaultRefusal::Frozen);
    sweep(&mut reader, crate::now_secs());
    assert!(reader.grants_rt().sessions.is_empty());
    reader.vault_ask(&sid);
    assert!(reader.grants_rt().sessions.is_empty());
    let group = vec![(10, op(&dep)), (12, grant), (20, freeze)];
    let (mut folded, base) = crate::chain::vault_base::summarize(&group, None, &b.republic_id).expect("fold");
    assert!(base.deposits[0].deposit.frozen);
    assert_eq!(base.deposits[0].grants.len(), 1);
    molt_vault::verify_base(&base, &b.republic_id, &ctx).expect("frozen base");
    folded.push((21, resume.clone()));
    let (_, active) = crate::chain::vault_base::summarize(&folded, Some(&base), &b.republic_id).expect("resume");
    assert_eq!(active.deposits[0].deposit, dep);
    b.commit(applied(21, resume.clone()), &names[..2]);
    h.adopt_chain(b.blocks.clone());
    h.after_vault_applied(u64::MAX, &resume);
    assert!(!h.vault_paused(&sid));
    settle(&mut h);
    on_session(&mut h, "d", &sid, body);
    finish_answers(&mut h);
    assert!(h.grants_rt().answered.contains(&grant_id(&sid, "d", 12)));
}

#[tokio::test]
async fn vault_effect_waits_for_the_marker_after_a_refused_write() {
    use std::sync::atomic::Ordering;
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let (mut c, _tmp) = stored("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    let h = c.active.as_ref().expect("storage").handle.clone();
    assert!(h.flush_blocking());
    h.__seam().state_fails.store(100, Ordering::SeqCst);
    settle(&mut c);
    assert!(h.flush_blocking() && h.failed());
    c.cmd_net_vault_ask(&"d".into(), gid.clone()).expect("ask");
    assert!(answers_sent(&c).is_empty(), "response before disk confirmation");
    h.__seam().state_fails.store(0, Ordering::SeqCst);
    assert!(h.flush_blocking());
    settle(&mut c);
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 1);
    let disk = on_disk(&c).await;
    assert_eq!(disk.vault_answered, Some(vec![gid.clone()]));
    assert!(!disk.vault_applied.contains_key(&gid));
    let (mut again, _t2) = restarted(&c, "c", &b, b.blocks.clone()).await;
    settle(&mut again);
    assert!(answers_sent(&again).is_empty());
}

#[tokio::test]
async fn a_displaced_release_cannot_bypass_the_writer_on_recommit() {
    use std::sync::atomic::Ordering;
    let (mut b, _, _, sid) = deposited();
    let gid = grant_id(&sid, "d", 12);
    let (mut c, _tmp) = stored("c", &b, b.blocks.clone());
    let g = b.clone().commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g.clone()));
    let h = c.active.as_ref().expect("storage").handle.clone();
    h.__seam().state_fails.store(100, Ordering::SeqCst);
    assert_eq!(released(&mut c), 1);
    let other = contender(&b, &g);
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(other.clone()));
    b.push(other);
    let again = b.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut c, "b", 2, WorkspaceEvent::Committed(again));
    settle(&mut c);
    assert!(c.is_final(3));
    c.cmd_net_vault_ask(&"d".into(), gid).expect("ask");
    assert!(answers_sent(&c).is_empty(), "recommit bypassed the failed write");
    h.__seam().state_fails.store(0, Ordering::SeqCst);
    finish_answers(&mut c);
    assert_eq!(answers_sent(&c).len(), 1);
}
