// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::chain::test_support::{applied, genesis_of, genesis_seat, op, Builder};
use crate::vault::receipts::TestQueue;
use molt_core::vault::{secret_id, SecretText};

#[tokio::test(flavor = "multi_thread")]
async fn rotation_waits_for_depositor_and_recovers_one_missing_share() {
    let names = ["a", "b", "c", "d", "e"];
    let mut b = Builder::new_with_features(&names, 3, &["block-v2", "vault"], true);
    b.commit_org(1, "set_features", "vault-rotation", &names[..3]);
    let ctx = crate::vault::ctx_from_founding(3, &genesis_of(&b).0).expect("rotation fixture");
    let input = molt_vault::DepositInput {
        republic_id: &b.republic_id,
        depositor: "a",
        name: "test",
        kind: "text",
        replaces: "",
        text: &SecretText("round".into()),
        ctx: &ctx,
    };
    let (dep, file, shares) = molt_vault::build_protected(
        &input,
        1,
        b.key("a"),
        &mut super::super::deposit::os_rng().expect("rotation fixture"),
    )
    .expect("rotation fixture");
    let (other, _, more) = molt_vault::build_protected(
        &molt_vault::DepositInput {
            name: "parallel",
            ..input
        },
        1,
        b.key("a"),
        &mut super::super::deposit::os_rng().expect("rng"),
    )
    .expect("second deposit");
    let sid = secret_id(&b.republic_id, &dep);
    let id = bytes(&sid).expect("rotation fixture");
    b.commit(applied(2, op(&dep)), &names[..3]);
    b.commit(applied(3, op(&other)), &names[..3]);
    let mut states = Vec::new();
    let mut dirs = Vec::new();
    for name in names.iter() {
        let mut st = genesis_seat(name, &b, b.blocks.clone());
        dirs.push(crate::net::vault_payload::tests::attach_storage(
            &mut st,
            &[],
        ));

        st.vault_rx.test_queue = Some(TestQueue {
            room: 10000,
            ..Default::default()
        });
        states.push(st);
    }
    let mut votes = Vec::new();
    for (dep, shares) in [(&other, &more), (&dep, &shares)] {
        let sid = secret_id(&b.republic_id, dep);
        let id = bytes(&sid).expect("id");
        for (i, st) in states.iter_mut().enumerate() {
            if (1..=3).contains(&i) {
                let h = &st.active.as_ref().expect("rotation fixture").handle;
                h.stage_vault_epoch_blocking(
                    id,
                    None,
                    id,
                    zeroize::Zeroizing::new(*shares[i - 1].1.as_bytes()),
                )
                .expect("rotation fixture");
                h.activate_vault_epoch_blocking(id, None, id)
                    .expect("rotation fixture");
            }
        }
        for cycle in 0..20 {
            let start = usize::from(cycle < 3);
            let mut sent = Vec::new();
            for st in &mut states[start..] {
                advance(st, &sid, dep, None, true).expect("advance");
                sent.append(
                    &mut st
                        .vault_rx
                        .test_queue
                        .as_mut()
                        .expect("rotation fixture")
                        .sent,
                );
            }
            for f in sent {
                if let VaultFrame::Rotation(f) = f {
                    for st in &mut states[start..] {
                        if st.member() != f.by {
                            receive(st, &f.by, &sid, &f.body);
                        }
                    }
                }
            }
            if cycle == 2 {
                for st in &states[1..] {
                    assert!(load(st, &sid).expect("rotation fixture").ready.is_empty());
                }
            }
            if states
                .iter()
                .all(|st| load(st, &sid).is_some_and(|r| r.confirmed.len() == 5))
            {
                break;
            }
        }
        let cert = load(&states[0], &sid)
            .expect("rotation fixture")
            .certificate()
            .expect("unanimous");
        assert_eq!(cert.stored.len(), 4);
        molt_vault::verify_epoch(&cert, &b.republic_id, &ctx).expect("rotation fixture");
        for st in &states {
            assert_eq!(
                load(st, &sid)
                    .expect("rotation fixture")
                    .certificate()
                    .as_ref(),
                Some(&cert)
            );
            assert!(st
                .active
                .as_ref()
                .expect("rotation fixture")
                .handle
                .active_vault_epoch_blocking(id, bytes(&cert.digest()).expect("rotation fixture"))
                .is_err());
        }

        votes.push(serde_json::to_value(VaultOp::Rotate(Box::new(cert))).expect("vote"));
    }
    let payload = votes.pop().expect("second card");
    b.commit(applied(4, votes.pop().expect("first card")), &names[..3]);
    let st = &mut states[1];
    st.adopt_chain(b.blocks.clone());
    assert!(st.vault_rotation_cut_due());
    st.proposals.insert(
        5,
        molt_core::ProposalRecord::new(Surface::Vault, payload.clone(), "a".into()),
    );
    let round = load(st, &sid).expect("second round");
    vote(st, &sid, &dep, &round);
    assert!(
        st.chain.pending_sigs.contains_key(&5),
        "finish existing votes before the cut"
    );
    let cert = round.certificate().expect("second certificate");
    b.commit(applied(5, payload), &names[..3]);
    crate::chain::verify_chain(&b.blocks).expect("certified transition");
    for st in &mut states {
        st.adopt_chain(b.blocks.clone());
        assert!(st.vault_rotation_cut_due());
        assert!(current(st, &sid).expect("rotation fixture").epoch.is_none());
    }
    let kind = states[0].cut_kind(false);
    let (blob, fold) = states[0].own_cut_state(5, kind).expect("rotation fixture");
    let anchor = b.commit(kind.change(5, fold.hash), &names);
    crate::chain::verify_chain(&b.blocks).expect("unanimous checkpoint");
    let base = fold.vault.expect("rotation fixture");
    let mut available = Vec::new();
    for (i, st) in states.iter_mut().enumerate() {
        st.set_checkpoint_blob(Some(blob.clone()));
        st.adopt_chain(vec![anchor.clone()]);
        assert!(st.adopt_vault_base(Some(molt_core::vault::vault_base_canonical_bytes(&base))));
        let covered = current(st, &sid).expect("rotation fixture");
        let r = load(st, &sid).expect("rotation fixture");
        st.chain.lock.fail_chain_writes = true;
        assert!(activate(st, &sid, &covered, &r).is_none());
        assert!(load(st, &sid).is_some());
        st.chain.lock.fail_chain_writes = false;
        let mut projection = covered.clone();
        projection.frozen = true;
        activate(st, &sid, &projection, &r)
            .expect("a later freeze does not block the durable switch");
        st.vault_rx.status.retirement.clear();
        st.presence.clock_override = Some(cert.activated_at + 91 * 86400);
        tick(st);
        let report = status(st, &sid, &covered).expect("after local switch");
        assert_eq!(
            report.cleanup_pending.len(),
            4,
            "only the local retirement is known"
        );
        assert_eq!(report.activated_at, cert.activated_at);
        assert_eq!(report.overdue_days, 1);
        st.vault_rx.test_queue = Some(TestQueue {
            room: 1,
            ..Default::default()
        });
        st.presence.clock_override = Some(cert.activated_at + 91 * 86400 + 30);
        tick(st);
        assert!(
            matches!(st.vault_rx.test_queue.as_ref().expect("group").sent.first(),
            Some(VaultFrame::Rotation(packet)) if packet.body.starts_with('R')),
            "pending rotation takes the single slot before cleanup gossip"
        );
        let old_vote =
            serde_json::to_value(VaultOp::Rotate(Box::new(cert.clone()))).expect("old vote");
        st.proposals.insert(
            42,
            molt_core::ProposalRecord::new(Surface::Vault, old_vote, "a".into()),
        );
        st.supersede_stale_vault_cards();
        assert!(
            st.proposals[&42].superseded,
            "stale vote must not block later checkpoints"
        );
        if i > 0 {
            let share = crate::vault::initial::share(st, &covered, &sid).expect("rotation fixture");
            available.push(molt_vault::SeatShare {
                seat: st.member(),
                x: u8::try_from(i + 1).expect("rotation fixture"),
                share,
            });
            assert!(st
                .active
                .as_ref()
                .expect("rotation fixture")
                .handle
                .active_vault_epoch_blocking(id, id)
                .is_err());
        }
    }
    assert_eq!(base.deposits.len(), 2);
    assert!(base.deposits.iter().all(|v| v.deposit.epoch.is_some()));
    let d = &base
        .deposits
        .iter()
        .find(|v| v.deposit.name == dep.name)
        .expect("primary deposit")
        .deposit;
    assert_eq!(d.payload, dep.payload);
    assert!(molt_vault::read(d, &b.republic_id, &available[2..], &file).is_err());
    assert_eq!(
        molt_vault::read(d, &b.republic_id, &available[1..], &file)
            .expect("rotation fixture")
            .text
            .0,
        "round"
    );
}

#[test]
fn retry_resumes_after_backpressure_and_disputed_round_cannot_confirm() {
    let mut r = Round::new("p", "d").expect("keys");
    r.sent = (0..100).map(|i| i.to_string()).collect();
    let mut queue = Vec::new();
    for _ in 0..2 {
        let start = queue.len();
        r.resend(|packet| {
            if queue.len() - start == 64 {
                return false;
            }
            queue.push(packet.to_string());
            true
        });
    }
    assert_eq!(queue[..100], r.sent);
    r.hello.insert(1, Hello::default());
    r.confirmed.insert(1, String::new());
    r.candidate = Some(EpochCertificate::default());
    assert!(r.certificate().is_some());
    r.disputed = true;
    assert!(r.certificate().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn rotation_lost_round_keys_require_unanimous_abort_before_fresh_retry() {
    let names = ["a", "b", "c", "d", "e"];
    let mut b = Builder::new_with_features(&names, 3, &["block-v2", "vault"], true);
    b.commit_org(1, "set_features", "vault-rotation", &names[..3]);
    let ctx = crate::vault::ctx_from_founding(3, &genesis_of(&b).0).expect("rotation fixture");
    let input = molt_vault::DepositInput {
        republic_id: &b.republic_id,
        depositor: "a",
        name: "test",
        kind: "text",
        replaces: "",
        text: &SecretText("round".into()),
        ctx: &ctx,
    };
    let (dep, file, shares) = molt_vault::build_protected(
        &input,
        1,
        b.key("a"),
        &mut super::super::deposit::os_rng().expect("rotation fixture"),
    )
    .expect("rotation fixture");
    let sid = secret_id(&b.republic_id, &dep);
    let id = bytes(&sid).expect("rotation fixture");
    b.commit(applied(2, op(&dep)), &names[..3]);
    let mut states = Vec::new();
    let mut dirs = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let mut st = genesis_seat(name, &b, b.blocks.clone());
        dirs.push(crate::net::vault_payload::tests::attach_storage(
            &mut st,
            &[],
        ));

        st.vault_rx.test_queue = Some(TestQueue {
            room: 10000,
            ..Default::default()
        });
        if (1..=3).contains(&i) {
            let h = &st.active.as_ref().expect("rotation fixture").handle;
            h.stage_vault_epoch_blocking(
                id,
                None,
                id,
                zeroize::Zeroizing::new(*shares[i - 1].1.as_bytes()),
            )
            .expect("rotation fixture");
            h.activate_vault_epoch_blocking(id, None, id)
                .expect("rotation fixture");
        }
        states.push(st);
    }

    let mut stale = String::new();
    for cycle in 0..5 {
        if cycle == 1 {
            states[1]
                .active
                .as_ref()
                .expect("holder")
                .handle
                .clear_vault_round_blocking(id)
                .expect("lost journal");
        }
        let mut sent = Vec::new();
        for st in &mut states {
            advance(st, &sid, &dep, None, true).expect("participation");
            sent.append(&mut st.vault_rx.test_queue.as_mut().expect("group").sent);
        }
        for f in sent {
            if let VaultFrame::Rotation(f) = f {
                if f.by == "b" && cycle == 0 {
                    stale = f.body.clone()
                }
                for st in &mut states {
                    if st.member() != f.by {
                        receive(st, &f.by, &sid, &f.body);
                    }
                }
            }
        }
    }
    let prior = load(&states[0], &sid).expect("round");
    let a = prior.abort(&sid);
    assert_eq!(a.signatures.len(), 5);
    assert!(prior.certificate().is_none());
    for st in &states {
        approve_abort(st, &a).expect("verified dispute");
    }
    let payload = serde_json::to_value(VaultOp::AbortRotation(Box::new(a))).expect("abort");
    b.commit(applied(3, payload), &names[..3]);
    let st = &mut states[0];
    st.adopt_chain(b.blocks.clone());
    assert_eq!(current(st, &sid).expect("active").attempt, 0);
    let kind = st.cut_kind(false);
    let (blob, fold) = st.own_cut_state(3, kind).expect("abort folded");
    let anchor = b.commit(kind.change(3, fold.hash), &names);
    crate::chain::verify_chain(&b.blocks).expect("verified abort");
    st.set_checkpoint_blob(Some(blob));
    st.adopt_chain(vec![anchor]);
    let base = fold.vault.expect("base");
    assert!(st.adopt_vault_base(Some(molt_core::vault::vault_base_canonical_bytes(&base))));
    let next = current(st, &sid).expect("active");
    assert_eq!(next.attempt, 1);
    advance(st, &sid, &next, None, true).expect("retry");
    receive(st, "b", &sid, &stale);
    let retry = load(st, &sid).expect("retry state");
    assert_eq!(retry.hello.len(), 1);
    assert_ne!(retry.key, prior.key);
    assert_eq!(next.payload.hash, molt_storage::content_hash(&file));
}

#[test]
fn rotation_proof_budget_is_checked_before_enrollment() {
    let roster: Vec<String> = (1..=255).map(|i| format!("seat-{i}")).collect();
    assert!(proof_fits(&roster[..5], 3));
    assert!(proof_fits(&roster[..13], 11));
    assert!(!proof_fits(&roster, 253));
    let largest = (4..=255)
        .rev()
        .find(|&n| proof_fits(&roster[..n], u8::try_from(n - 2).expect("threshold")))
        .expect("supported size");
    assert!(largest >= 5);
    assert!(!proof_fits(
        &roster[..=largest],
        u8::try_from(largest - 1).expect("threshold")
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn rotation_never_runs_on_an_unapproved_device_key() {
    let mut b = Builder::new_with_features(&["a", "b", "c", "d"], 2, &["block-v2", "vault"], true);
    b.commit_org(1, "set_features", "vault-rotation", &["a", "b"]);
    let mut st = genesis_seat("b", &b, b.blocks.clone());
    let _dir = crate::net::vault_payload::tests::attach_storage(&mut st, &[]);
    st.nostr = Some(crate::NostrTransport {
        sk: Zeroizing::new(vec![19; 32]),
        relays: vec![],
        rotation_seed: [0; 32],
    });
    assert!(!st.seat_stopped());
    assert!(
        !eligible(&st),
        "a never-anchored replacement cannot participate"
    );
}

#[test]
fn a_round_written_without_a_carried_journal_still_loads_and_keeps_its_shape() {
    let round = Round::new("parent", "devices").expect("rng");
    let raw = encode(&round);
    let shape: serde_json::Value = serde_json::from_slice(&raw).expect("json");
    assert!(shape.get("initial").is_none());
    let back: Round = serde_json::from_slice(&raw).expect("v0.1.15 round");
    assert!(back.initial.is_none());
}

use crate::vault::initial::integration::{undelivered, Fixture};

/// A second valid signature of `sk`: the same statement, another nonce.
fn second_signature(sk: &molt_storage::SigningKey, msg: &[u8]) -> String {
    use sha2::Digest as _;
    fn reduce<T: Copy + From<u64> + std::ops::Add<Output = T> + std::ops::Mul<Output = T>>(_: T, wide: &[u8]) -> T {
        wide.iter()
            .rev()
            .fold(T::from(0), |acc, b| acc * T::from(256) + T::from(u64::from(*b)))
    }
    let nonce = molt_storage::derive_identity_key(b"another nonce", "test").0;
    let r = nonce.verifying_key().to_bytes();
    let mut h = sha2::Sha512::new();
    h.update(r);
    h.update(sk.verifying_key().to_bytes());
    h.update(msg);
    let secret = sk.to_scalar();
    let s = nonce.to_scalar() + reduce(secret, &h.finalize()) * secret;
    format!("{}{}", hex::encode(r), hex::encode(s.to_bytes()))
}

/// Four seats, every share delivered, one round certified on each of them.
fn certified() -> Fixture {
    let mut f = undelivered();
    let sid = f.sid.clone();
    for i in 1..4 {
        crate::vault::initial::tick(&mut f.seats[i]);
        f.pump();
    }
    for _ in 0..20 {
        for st in &mut f.seats {
            request(st, &sid).expect("participation");
        }
        f.pump();
    }
    for st in &f.seats {
        assert!(load(st, &sid).expect("round").certificate().is_some());
    }
    f
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_counts_with_any_valid_signatures_of_the_seats() {
    let mut f = certified();
    let sid = f.sid.clone();
    let mut round = load(&f.seats[0], &sid).expect("round");
    let cert = round.certificate().expect("certificate");
    let c = Context::new(&f.seats[0], &sid, &f.dep).expect("context");
    let stage = RotationStage::Confirmed(bytes(&cert.digest()).expect("digest"));
    let msg = c.attestation(&cert, 4, stage).expect("statement");
    let other = second_signature(f.b.key("d"), &msg);
    assert_ne!(other, round.confirmed[&4]);
    assert!(c.verify(4, &msg, &other));
    round.confirmed.insert(4, other);
    store(&f.seats[0], &sid, &round).expect("stored");
    approve(&f.seats[0], &cert).expect("the same certified epoch");
    let mut forged = cert.clone();
    forged.confirmations[3] = forged.confirmations[2].clone();
    assert!(approve(&f.seats[0], &forged).is_err());

    let st = &mut f.seats[0];
    for (id, cert) in [(6, forged), (7, cert.clone()), (8, cert.clone()), (9, cert)] {
        let payload = serde_json::to_value(VaultOp::Rotate(Box::new(cert))).expect("op");
        st.proposals
            .insert(id, molt_core::ProposalRecord::new(Surface::Vault, payload, "b".into()));
    }
    vote(st, &sid, &f.dep, &round);
    assert!(!st.chain.pending_sigs.contains_key(&6));
    assert!(st.chain.pending_sigs.contains_key(&7), "the first open card gets the vote");
    assert_eq!(st.chain.pending_sigs.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_abort_counts_with_any_valid_signatures_of_the_seats() {
    let f = certified();
    let sid = &f.sid;
    let mut round = load(&f.seats[0], sid).expect("round");
    round.disputed = true;
    let statement = round.abort(sid);
    for (x, seat) in (1..).zip(["a", "b", "c", "d"]) {
        let msg = statement.signing_bytes(&f.b.republic_id, seat);
        round.aborts.insert(x, identity_sign(f.b.key(seat), &msg));
    }
    store(&f.seats[0], sid, &round).expect("stored");
    let mut abort = round.abort(sid);
    abort.signatures[3] =
        second_signature(f.b.key("d"), &statement.signing_bytes(&f.b.republic_id, "d"));
    assert_ne!(abort, round.abort(sid));
    approve_abort(&f.seats[0], &abort).expect("the same abort");
    abort.signatures[3] = abort.signatures[2].clone();
    assert!(approve_abort(&f.seats[0], &abort).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn two_readiness_signatures_of_one_seat_dispute_the_round() {
    let mut f = certified();
    let sid = f.sid.clone();
    let mut theirs = load(&f.seats[3], &sid).expect("round");
    let cert = theirs.certificate().expect("certificate");
    let c = Context::new(&f.seats[3], &sid, &f.dep).expect("context");
    let msg = c.attestation(&cert, 4, RotationStage::Ready).expect("statement");
    theirs.emit(&c, Message::Ready(second_signature(f.b.key("d"), &msg)));
    let body = theirs.sent.last().expect("packet").clone();
    assert!(!load(&f.seats[0], &sid).expect("round").disputed);
    receive(&mut f.seats[0], "d", &sid, &body);
    assert!(load(&f.seats[0], &sid).expect("round").disputed);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_share_is_not_announced_as_missing() {
    let mut f = undelivered();
    let sid = f.sid.clone();
    crate::vault::initial::tick(&mut f.seats[1]);
    f.pump();
    assert!(f.share(1).is_some());
    let name = format!("vault-local-{sid}.state");
    let mut pending = vec![f.dirs[1].path().to_path_buf()];
    let mut file = None;
    while let Some(dir) = pending.pop() {
        for e in std::fs::read_dir(dir).expect("dir").flatten() {
            if e.path().is_dir() {
                pending.push(e.path());
            } else if e.file_name().to_str() == Some(&name) {
                file = Some(e.path());
            }
        }
    }
    let file = file.expect("custody file");
    let good = std::fs::read(&file).expect("custody");
    std::fs::write(&file, b"unreadable").expect("damage");
    let c = Context::new(&f.seats[1], &sid, &f.dep).expect("context");
    let mut round = Round::new(&sid, "devices").expect("rng");
    assert!(c.join(&mut round).is_none());
    assert!(round.hello.is_empty());
    std::fs::write(&file, good).expect("repair");
    c.join(&mut round).expect("joined");
    assert!(round.hello[&2].has);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_share_received_after_a_short_join_starts_a_fresh_attempt() {
    let mut f = undelivered();
    let sid = f.sid.clone();
    crate::vault::initial::tick(&mut f.seats[2]);
    f.pump();
    f.receipt("b");
    f.receipt("c");
    for st in &mut f.seats {
        request(st, &sid).expect("join");
    }
    f.pump();
    let round = load(&f.seats[0], &sid).expect("round");
    assert_eq!(round.hello.len(), 4);
    assert!(round.sources(4, 2, 1).is_none(), "one share is not enough");
    assert!(!round.disputed);
    crate::vault::initial::tick(&mut f.seats[1]);
    f.pump();
    assert!(f.share(1).is_some());
    for _ in 0..3 {
        for st in &mut f.seats {
            request(st, &sid).expect("participation");
        }
        f.pump();
    }
    let abort = load(&f.seats[0], &sid).expect("round").abort(&sid);
    for st in &f.seats {
        approve_abort(st, &abort).expect("unanimous");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_packet_never_replaces_an_older_local_round() {
    let mut f = certified();
    let sid = f.sid.clone();
    let id = bytes(&sid).expect("id");
    let st = &mut f.seats[1];
    let round = load(st, &sid).expect("round");
    let next = bytes(&round.certificate().expect("certificate").digest()).expect("digest");
    store(st, &sid, &round.on_devices("replaced")).expect("older table");
    let packet = Packet {
        parent: sid.clone(),
        devices: devices(st).expect("devices"),
        attempt: 0,
        msg: Message::Confirm(String::new()),
        signature: String::new(),
    };
    let body = format!("R{}", serde_json::to_string(&packet).expect("packet"));
    receive(st, "d", &sid, &body);
    st.active
        .as_ref()
        .expect("storage")
        .handle
        .activate_vault_epoch_blocking(id, Some(id), next)
        .expect("the staged share is untouched");
}
