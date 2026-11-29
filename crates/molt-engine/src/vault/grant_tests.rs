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
        st.chain.peer_on_branch.insert((*s).to_string(), (0, head.height, id.clone()));
    }
}

/// F reaches the head, then the presence beat answers what is due.
fn settle(st: &mut crate::State) {
    final_all(st);
    sweep(st, crate::now_secs());
}

/// What `st` would have on disk for its answers.
fn on_disk(st: &crate::State) -> molt_core::TransportState {
    let mut ts = molt_core::TransportState::default();
    merge_displaced(&mut ts, &st.vault_grants.displaced);
    let answered: Vec<String> = st.vault_grants.answered.iter().cloned().collect();
    merge_answers(&mut ts, &answered, &st.vault_grants.applied, false);
    serde_json::from_str(&serde_json::to_string(&ts).expect("json")).expect("json")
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
    let out = tracing::subscriber::with_default(subscriber, f);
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
    assert_eq!(c.vault_answers_waiting(crate::now_secs()), vec![(gid.clone(), 2)]);

    wire(&mut c, "b", 1, WorkspaceEvent::Committed(contender(&b, &g_block)));
    settle(&mut c);
    c.cmd_net_vault_ask(&"d".to_string(), gid).expect("ack");
    assert!(answers_sent(&c).is_empty(), "a displaced grant was answered");
    assert!(c.vault_answers_waiting(crate::now_secs()).is_empty());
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

/// G2 KEYSTONE: a grant answered before a restart is not answered again.
#[test]
fn a_grant_answered_before_a_restart_is_not_answered_again() {
    let (b, _, _, _) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 1);
    let ts = on_disk(&c);

    let mut again = seat("c", &b, b.blocks.clone());
    again.vault_load_grants(&ts);
    settle(&mut again);
    assert!(answers_sent(&again).is_empty(), "answered again after a restart");
}

/// G2 KEYSTONE: a grant pending at shutdown is answered after the restart
/// once F passes, and not before.
#[test]
fn a_grant_pending_at_shutdown_is_answered_after_the_restart_once_final() {
    let (b, _, _, _) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    assert!(answers_sent(&c).is_empty());
    let ts = on_disk(&c);
    assert_eq!(ts.vault_answered, Some(Vec::new()), "the gate's set is written");

    let mut again = seat("c", &b, b.blocks.clone());
    again.vault_load_grants(&ts);
    sweep(&mut again, crate::now_secs());
    assert!(answers_sent(&again).is_empty(), "answered before final");
    settle(&mut again);
    assert_eq!(answers_sent(&again).len(), 1, "never answered after the restart");
}

/// A workspace written before the gate keeps the old open rule once: every
/// applied grant counts as answered, and the set is written from then on.
#[test]
fn an_older_snapshot_counts_every_applied_grant_as_answered() {
    let (b, _, _, sid) = granted(&[12]);
    let mut c = seat("c", &b, b.blocks.clone());
    c.vault_load_grants(&molt_core::TransportState::default());
    settle(&mut c);
    assert!(answers_sent(&c).is_empty());
    assert_eq!(on_disk(&c).vault_answered, Some(vec![grant_id(&sid, "d", 12)]));
}

/// G2 KEYSTONE (OD2): a grant still applied 24 h after it applied here is
/// answered unfinal; the clock is the persisted apply time, not the open.
#[test]
fn a_grant_unfinal_for_24_hours_is_answered_from_the_persisted_apply_time() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let mut c = seat("c", &b, b.blocks[..2].to_vec());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(b.blocks[2].clone()));
    let now = crate::now_secs();
    let applied_at = *c.vault_grants.applied.get(&gid).expect("the apply time is kept");
    assert!(now.saturating_sub(applied_at) < 5);

    sweep(&mut c, applied_at + FINAL_WAIT_MAX_SECS - 1);
    assert!(answers_sent(&c).is_empty(), "answered before the bound");

    // a restart a day later: the bound runs from the apply, not the open
    let mut ts = on_disk(&c);
    ts.vault_applied.insert(gid, now - FINAL_WAIT_MAX_SECS);
    let mut again = seat("c", &b, b.blocks.clone());
    again.vault_load_grants(&ts);
    assert!(!again.is_final(2));
    sweep(&mut again, now);
    assert_eq!(answers_sent(&again).len(), 1, "the bound did not answer");
    assert!(again.vault_answers_waiting(now).is_empty());
}

/// The bound never answers a displaced grant, and a re-applied one starts
/// a fresh clock.
#[test]
fn the_24_hour_bound_never_answers_a_displaced_grant() {
    let (b, _, _, sid) = deposited();
    let gid = grant_id(&sid, "d", 12);
    let mut lose = b.clone();
    let g_block = lose.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    let mut c = seat("c", &b, b.blocks.clone());
    wire(&mut c, "a", 1, WorkspaceEvent::Committed(g_block.clone()));
    let z = contender(&b, &g_block);
    wire(&mut c, "b", 1, WorkspaceEvent::Committed(z.clone()));
    assert!(!c.vault_grants.applied.contains_key(&gid), "the clock is dropped with the block");
    sweep(&mut c, crate::now_secs() + 2 * FINAL_WAIT_MAX_SECS);
    assert!(answers_sent(&c).is_empty());

    let mut win = b;
    win.push(z);
    let again = win.commit(applied(12, grant_op(&sid, "d", 12)), &["a", "b"]);
    wire(&mut c, "b", 2, WorkspaceEvent::Committed(again));
    sweep(&mut c, crate::now_secs() + FINAL_WAIT_MAX_SECS - 60);
    assert!(answers_sent(&c).is_empty(), "the displaced apply's clock carried over");
}

fn released(st: &mut crate::State) -> usize {
    match st.cmd_release_effects().expect("release") {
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
    assert_eq!(c.vault_answers_waiting(crate::now_secs()).len(), 2);
    assert!(answers_sent(&c).is_empty());
    assert_eq!(released(&mut c), 2);
    assert_eq!(answers_sent(&c).len(), 2);
    assert_eq!(released(&mut c), 0, "a second release fires nothing");
    settle(&mut c);
    assert_eq!(answers_sent(&c).len(), 2, "answered again once final");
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

/// At a cut the persisted sets keep only grants still live or audited.
#[test]
fn the_answer_sets_are_pruned_to_live_grants() {
    let (b, _, _, sid) = granted(&[12]);
    let gid = grant_id(&sid, "d", 12);
    let mut c = seat("c", &b, b.blocks.clone());
    let mut ts = molt_core::TransportState::default();
    let stale = BTreeMap::from([("gone".to_string(), 1)]);
    merge_answers(&mut ts, &[gid.clone(), "gone".to_string()], &stale, false);
    c.vault_load_grants(&ts);
    prune_answers(&mut c);
    assert_eq!(c.vault_grants.answered, BTreeSet::from([gid.clone()]));
    assert!(c.vault_grants.applied.is_empty());
    let answered: Vec<String> = c.vault_grants.answered.iter().cloned().collect();
    assert!(merge_answers(&mut ts, &answered, &c.vault_grants.applied, true));
    assert_eq!((ts.vault_answered, ts.vault_applied.len()), (Some(vec![gid]), 0));
}
