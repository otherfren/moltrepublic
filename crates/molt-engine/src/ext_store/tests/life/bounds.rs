// SPDX-License-Identifier: GPL-3.0-or-later

//! What a client may learn, when, and how long it holds.

use molt_core::consulate::{DECISIONS_KEPT, MESSAGES_KEPT};

use super::*;

/// The chain goes on from `without`, another decision under the same
/// proposal id as `pid`.
fn displace(w: &mut World, without: &Builder, pid: u64, payload: &Value) {
    w.b = without.clone();
    w.b.commit(applied(pid, payload.clone()), &["a", "b"]);
    let blocks = w.b.blocks.clone();
    for name in ABC {
        w.st(name).adopt_chain(blocks.clone());
    }
}

/// `n` decisions on requests nobody holds.
fn others(w: &mut World, n: usize) {
    for i in 0..n {
        let gone = format!("{i:064x}");
        w.commit(discard(w, &gone));
    }
}

#[test]
fn a_decision_leaves_only_by_its_own_vote() {
    for below_a_cut in [false, true] {
        for kind in ["answer", "discard", "message"] {
            let mut w = World::serving(&ABC);
            let (id, other, note) = (w.take_in("a", "one"), w.take_in("a", "two"), w.write("a", 1));
            w.run(6);
            let version = w.draft(&id, "b", 1, "answer");
            let without = w.b.clone();
            let (root, vote) = match kind {
                "answer" => (&id, answer(&w, &id, &version)),
                "discard" => (&id, discard(&w, &id)),
                _ => (&note, send(&w, &note)),
            };
            let pid = w.commit(vote);
            w.run(2);
            assert!(w.life("a", root).is_some_and(|l| l.decided == Some(pid) && !l.let_out), "{kind}");
            let rival = discard(&w, &other);
            displace(&mut w, &without, pid, &rival);
            if below_a_cut {
                let blob = crate::chain::test_support::state_of(&w.b.blocks);
                let st = w.st("a");
                st.adopt_chain(without.blocks.clone());
                st.chain.checkpoint_blob = Some(blob);
                w.pass(1_200);
            } else {
                w.heads(&ABC);
                w.run(3);
                assert_eq!(w.status("a", &id), Status::Open, "{kind}");
                assert!(w.queue("a").is_empty(), "{kind}");
                assert_eq!(w.status("a", &other), Status::Discarded);
            }
            assert!(!w.life("a", root).expect("held").let_out, "{kind} {below_a_cut}");
        }
    }
}

/// The group keeps the newest decisions only: one pushed out before it left
/// stays here and says so.
#[test]
fn a_decision_off_the_record_stays() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.run(1);
    others(&mut w, DECISIONS_KEPT);
    w.heads(&ABC);
    w.run(3);
    assert!(!w.life("a", &id).expect("held").let_out);
    assert_eq!(code(w.call("a", ExternalAsk::Status { id: x(&id) })), Code::NotSynced, "another seat may know");
    assert_eq!(w.read("a", &id).release.and_then(|r| r.held).as_deref(), Some("no longer on record"));
    w.skip(RETENTION + 10);
    assert!(w.life("a", &id).is_none(), "it does not stay for good");
}

#[test]
fn a_message_off_the_record_was_not_sent() {
    let mut w = World::serving(&ABC);
    let note = w.write("a", 1);
    w.run(6);
    w.commit(send(&w, &note));
    w.run(1);
    for i in 0..MESSAGES_KEPT {
        let gone = format!("{i:064x}");
        w.commit(send(&w, &gone));
    }
    w.heads(&ABC);
    w.run(3);
    assert!(w.queue("a").is_empty());
    assert_eq!(w.state("a", &note), ItemState::Decided);
    assert_eq!(w.read("a", &note).release.and_then(|r| r.held).as_deref(), Some("no longer on record"));
}

/// What seats remember outlasts what the chain does.
#[test]
fn a_second_end_finds_no_signer() {
    let mut w = World::serving(&ABC);
    let (held, gone) = (w.take_in("a", "one"), w.take_in("a", "two"));
    w.run(6);
    w.commit(discard(&w, &gone));
    w.heads(&ABC);
    w.run(2);
    w.skip(RETENTION + 10);
    w.commit(discard(&w, &held));
    w.heads(&ABC);
    w.run(2);
    others(&mut w, DECISIONS_KEPT);
    w.run(2);
    for (id, why) in [(&held, Why::RequestClosed), (&gone, Why::RequestUnknown)] {
        let again = discard(&w, id);
        for name in ABC {
            let group = &w.st(name).chain.consulate.group;
            assert_eq!(molt_core::consulate::verdict(group, &again), Ok(molt_core::consulate::Effect::Took), "the chain forgot");
            assert_eq!(w.st(name).ext_sign_blocker(&again), Some(why.clone()), "{name}");
        }
    }
}

/// The wall clock goes back and forth; what counts is the time that passed.
#[test]
fn a_clock_set_back_counts_nothing_twice() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    w.commit(discard(&w, &id));
    let mut passed = 0;
    let mut beat = |w: &mut World, secs: u64| {
        passed += secs;
        w.st("a").ext.mono = Some(passed);
        w.run(1);
    };
    for _ in 0..30 {
        w.now -= 50;
        beat(&mut w, 1);
        w.now += 50;
        beat(&mut w, 1);
    }
    assert!(!w.life("a", &id).expect("held").let_out, "a minute");
    for _ in 0..10 {
        w.now -= 1;
        beat(&mut w, 60);
    }
    assert!(w.life("a", &id).expect("held").let_out, "ten more");
}

/// A seat cut off from the others does not learn of a revocation: it serves
/// what it has for twelve minutes after the last report, then nothing.
#[test]
fn a_seat_cut_off_serves_a_revoked_key_twelve_minutes() {
    let mut w = World::serving(&ABC);
    let (id, late) = (w.take_in("a", "one"), w.take_in("a", "two"));
    w.run(6);
    let version = w.draft(&id, "b", 1, "answer");
    w.commit(answer(&w, &id, &version));
    w.heads(&ABC);
    let told = w.now;
    w.run(1);
    let i = w.at("a");
    w.seats[i].up = false;
    let revoke = json!({ "op": "key_revoke", "key": w.key.id() });
    w.commit(revoke);
    w.heads(&["b", "c"]);
    let cut = |w: &mut World| {
        w.seats[i].up = true;
        w.beat_with(|from, to, _| from != "a" && to != "a");
        w.seats[i].up = false;
    };
    w.run(2);
    assert_eq!(code(w.call("b", ExternalAsk::Queue)), Code::InvalidKey);
    cut(&mut w);
    assert!(w.result("a", &id).answer_id.is_some());
    w.now = told + 719;
    cut(&mut w);
    assert!(w.result("a", &id).answer_id.is_some());
    w.now = told + 720;
    cut(&mut w);
    for ask in [
        ExternalAsk::Queue,
        ExternalAsk::Result { id: x(&id) },
        ExternalAsk::Status { id: x(&late) },
        ExternalAsk::Cancel { id: x(&late) },
        ExternalAsk::Confirm { id: x(&version) },
        submission("three", "text"),
    ] {
        assert_eq!(code(w.call("a", ask)), Code::NotSynced);
    }
}

/// The name stays taken after the content is gone.
#[test]
fn another_body_under_a_used_name_conflicts_for_good() {
    let mut w = World::serving(&ABC);
    let (id, note) = (w.take_in("a", "one"), w.write("a", 1));
    w.run(6);
    w.commit(discard(&w, &id));
    w.commit(send(&w, &note));
    w.heads(&ABC);
    w.run(4);
    w.now += RETENTION - 100;
    w.run(1);
    w.now += 200;
    w.run(3);
    w.heads(&ABC);
    assert!(w.life("a", &id).is_none());
    let (again, created) = w.request_call("a", submission("one", "text"));
    assert_eq!((again.id, again.expired, created), (id, true, false));
    assert_eq!(code(w.call("a", submission("one", "another"))), Code::Conflict);
    let about = ExternalAsk::Submit { idempotency_key: x("one"), text: Some(x("text")), json: None, about: Some(x(&note)), files: Vec::new() };
    assert_eq!(code(w.call("a", about)), Code::Conflict);
}

/// What an answer replaces is told on this seat's own word or that of m.
#[test]
fn one_seat_does_not_tell_of_a_draft() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    let (draft, version) = (w.draft(&id, "b", 1, "draft"), w.draft(&id, "b", 2, "answer"));
    w.commit(answer(&w, &id, &version));
    w.heads(&ABC);
    w.run(4);
    let says = |w: &mut World, by: &str| {
        let mut m = w.mark("a", &id, by).expect("a mark");
        m.n += 100;
        m.released = vec![draft.clone()];
        m.sig = w.sign(by, &m.signed_bytes(&w.rid()));
        w.send(by, "a", &[ExtRecord::Mark(m)]);
    };
    says(&mut w, "c");
    assert_eq!(w.result("a", &id).replaces, Vec::<String>::new());
    says(&mut w, "b");
    assert_eq!(w.result("a", &id).replaces, vec![draft.clone()]);
}

/// Room for another request would tell of a decision before it leaves.
#[test]
fn a_decision_frees_no_room_before_it_leaves() {
    let mut w = World::serving(&ABC);
    w.commit(json!({ "op": "settings", "rev": 1, "retention_secs": 259_200,
        "limits": { "open": 1, "bytes": 1_024, "per_min": 50, "per_hour": 50, "polls_per_min": 60 } }));
    w.heads(&ABC);
    let id = w.take_in("a", "one");
    w.run(6);
    w.commit(discard(&w, &id));
    w.heads(&["b"]);
    w.run(1);
    assert_eq!(w.status("a", &id), Status::Open);
    assert_eq!(code(w.call("a", submission("two", "text"))), Code::LimitOpen);
    let Reply::ConsulateKeys(k) = w.st("a").cmd_consulate_keys().expect("keys") else { panic!("keys") };
    assert_eq!(k.keys[0].open, 1);
    w.heads(&ABC);
    w.run(1);
    w.take_in("a", "two");
}

/// A seat whose clock is ahead costs the client one place in the window.
#[test]
fn a_time_ahead_counts_once() {
    let mut w = World::serving(&ABC);
    w.commit(json!({ "op": "settings", "rev": 1, "retention_secs": 259_200,
        "limits": { "open": 50, "bytes": 1_024, "per_min": 1, "per_hour": 50, "polls_per_min": 60 } }));
    w.heads(&ABC);
    let r = w.request("one", "text");
    let ahead = w.intake(&r.id, "b", w.now + 5_000, 0);
    let (id, came) = (r.id.clone(), w.now);
    w.send("b", "a", &[ExtRecord::Request(r), ahead]);
    w.run(1);
    assert_eq!(code(w.call("a", submission("two", "text"))), Code::RateLimited);
    assert!(w.request_call("a", ExternalAsk::Status { id: x(&id) }).0.received_at.is_some_and(|at| at <= came + 1));
    w.run(61);
    w.take_in("a", "two");
}

#[test]
fn a_clock_set_back_does_not_stop_the_polls() {
    let mut w = World::serving(&ABC);
    let id = w.take_in("a", "one");
    w.st("a").ext.mono = Some(1_000);
    for _ in 0..60 {
        w.status("a", &id);
    }
    assert_eq!(code(w.call("a", ExternalAsk::Queue)), Code::RateLimited);
    w.now -= 40;
    w.st("a").ext.mono = Some(1_059);
    w.run(1);
    w.heads(&ABC);
    assert_eq!(w.call("a", ExternalAsk::Queue).expect_err("refused").retry_after_seconds, Some(1));
    w.st("a").ext.mono = Some(1_060);
    w.queue("a");
}

#[test]
fn no_text_shows_in_debug() {
    let mut w = World::serving(&ABC);
    let json = json!({ "k": "SENTINEL" }).to_string();
    let ask = ExternalAsk::Submit { idempotency_key: x("SENTINEL"), text: Some(x("SENTINEL")), json: Some(x(&json)), about: None, files: Vec::new() };
    let id = w.request_call("a", ask).0.id;
    let key = w.key.id().to_string();
    let note = w.st("a").cmd_consulate_send(key, None, Some("SENTINEL".into()), None, vec![]);
    note.expect("put up");
    w.st("a").cmd_consulate_answer(id.clone(), Role::Answer, Some("SENTINEL".into()), Some(json), vec![]).expect("put up");
    let list = w.list("a", &ListQuery::default());
    assert_eq!(list.rows.len(), 2);
    let mut shown = format!("{list:?}");
    for row in &list.rows {
        let item = w.read("a", &row.id);
        shown += &format!("{item:?}{:?}", Reply::ConsulateItem(Box::new(item.clone())));
        assert!(serde_json::to_string(&item).expect("json").contains("SENTINEL"));
    }
    assert!(shown.contains(&id) && !shown.contains("SENTINEL"), "{shown}");
}
