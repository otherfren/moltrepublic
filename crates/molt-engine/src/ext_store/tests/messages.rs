// SPDX-License-Identifier: GPL-3.0-or-later

//! Messages to a client that asked for nothing, and what it has fetched.

use molt_core::ext_store::{message_id, Confirm, Message};

use super::super::consulate::MESSAGES_PER_SEAT;
use super::*;
use molt_core::consulate::MESSAGES_KEPT;

impl World {
    pub(super) fn message(&self, by: &str, n: usize, about: Option<&str>, epoch: u32) -> Message {
        let (rid, key) = (self.rid(), self.key.id().to_string());
        let salt = format!("{n:064x}");
        let text = Some(ExtText("news".to_string()));
        let m = Message {
            id: message_id(&rid, &key, about, &salt, &content_digest(text.as_ref(), None, &[])),
            key,
            epoch,
            about: about.map(str::to_string),
            salt,
            text,
            json: None,
            files: vec![],
            by: by.to_string(),
            at: self.now,
            sig: String::new(),
        };
        self.signed(m)
    }

    fn signed(&self, mut m: Message) -> Message {
        m.sig = self.sign(&m.by, &m.signed_bytes(&self.rid()));
        m
    }

    /// A message `by` writes; its id.
    pub(super) fn write(&mut self, by: &str, n: usize) -> String {
        self.write_about(by, n, None)
    }

    pub(super) fn write_about(&mut self, by: &str, n: usize, about: Option<&str>) -> String {
        let epoch = self.st(by).consulate_mode().rev;
        let m = self.message(by, n, about, epoch);
        let id = m.id.clone();
        self.st(by).ext_put_local(vec![ExtRecord::Message(m)]).expect("written");
        id
    }

    fn confirm(&self, key: &ConsulateKey, target: &str, version: &str, via: &str) -> Confirm {
        let mut c = Confirm {
            target: target.to_string(),
            version: version.to_string(),
            key: key.id().to_string(),
            gen: 1,
            key_sig: key.sign_confirm(&self.rid(), target, version),
            via: via.to_string(),
            at: self.now,
            sig: String::new(),
        };
        c.sig = self.sign(via, &c.signed_bytes(&self.rid()));
        c
    }

    pub(super) fn confirms(&mut self, name: &str, id: &str) -> Vec<Confirm> {
        let Some(e) = self.open(name).shelf.root(&hash_of(id)) else { return vec![] };
        e.records().filter_map(|h| if let ExtRecord::Confirm(c) = &h.rec { Some(c.clone()) } else { None }).collect()
    }

    fn sent(&mut self, id: &str) {
        for name in ABC {
            self.st(name).note_released(id, Some(id));
        }
    }
}

pub(super) fn send(w: &World, id: &str) -> Value {
    json!({ "op": "message", "id": id, "key": w.key.id() })
}

#[test]
fn a_message_reaches_a_seat_that_was_away() {
    let mut w = World::new(&ABC);
    let i = w.at("c");
    w.seats[i].up = false;
    let id = w.write("a", 1);
    w.run(6);
    let confirm = w.confirm(&w.key, &id, "", "b");
    w.st("b").ext_put_local(vec![ExtRecord::Confirm(confirm.clone())]).expect("kept");
    w.run(3);
    w.seats[i].up = true;
    w.restart("c");
    w.run(130);
    assert!(w.same_rows());
    for name in ABC {
        assert_eq!(w.confirms(name, &id), std::slice::from_ref(&confirm), "{name}");
        assert!(ABC.iter().all(|by| w.mark("c", &id, by).is_some_and(|m| m.stored && !m.ack && m.closed.is_none())));
    }
    w.restart("a");
    w.run(1);
    assert!(w.open("a").shelf.root(&hash_of(&id)).is_some(), "and it is on the disk");
}

#[test]
fn a_forged_message_is_dropped() {
    let mut w = World::new(&ABC);
    let good = w.message("c", 1, None, 0);
    let id = hash_of(&good.id);
    let lent = Message { by: "b".to_string(), ..good.clone() };
    let other = Message { text: Some(ExtText("other".to_string())), ..good.clone() };
    let later = w.signed(Message { epoch: 7, ..good.clone() });
    for bad in [lent, other, later] {
        w.send("c", "a", &[ExtRecord::Message(bad)]);
        w.run(1);
        assert!(w.open("a").shelf.root(&id).is_none());
    }
    w.send("c", "a", &[ExtRecord::Message(good)]);
    assert!(w.open("a").shelf.root(&id).is_some(), "the real one");
}

/// Nobody but the client says it has fetched something, and only what is
/// there.
#[test]
fn a_forged_confirm_is_dropped() {
    let mut w = World::new(&ABC);
    let id = w.write("a", 1);
    let request = w.submit("a", "one", "text");
    let (v1, v2) = (w.content(&request, "a", 1, "one"), w.content(&request, "a", 2, "two"));
    w.st("a").ext_put_local(vec![ExtRecord::Content(v1.clone()), ExtRecord::Content(v2.clone())]).expect("kept");
    w.run(8);
    let stranger = ConsulateKey::draw_for(w.key.id()).expect("random");
    let unknown = ConsulateKey::draw().expect("random");
    let good = w.confirm(&w.key, &id, "", "c");
    let bad = [
        w.confirm(&stranger, &id, "", "c"),
        w.confirm(&unknown, &id, "", "c"),
        w.confirm(&w.key, &id, &v1.version, "c"),
        w.confirm(&w.key, &request, "", "c"),
        w.confirm(&w.key, &request, &"77".repeat(32), "c"),
        Confirm { via: "b".to_string(), ..good.clone() },
        Confirm { version: v1.version.clone(), target: request.clone(), ..good.clone() },
    ];
    let before = w.open("a").shelf.rows();
    for c in bad {
        w.send("c", "a", &[ExtRecord::Confirm(c.clone())]);
        assert_eq!(w.open("a").shelf.rows(), before, "{c:?}");
    }
    w.send("c", "a", &[ExtRecord::Confirm(good)]);
    assert_eq!(w.confirms("a", &id).len(), 1);
    // a later answer is confirmed anew
    for v in [&v1.version, &v2.version] {
        let c = w.confirm(&w.key, &request, v, "c");
        w.send("c", "a", &[ExtRecord::Confirm(c)]);
    }
    assert_eq!(w.confirms("a", &request).len(), 2);
}

/// A message is the DAO's: a client's records do not hang under it.
#[test]
fn a_message_takes_no_request_records() {
    let mut w = World::new(&ABC);
    let id = w.write("a", 1);
    w.run(6);
    let before = w.open("a").shelf.rows();
    let records =
        [w.cancel(&id, "c"), w.intake(&id, "c", w.now, 0), ExtRecord::Content(w.content(&id, "c", 1, "answer"))];
    w.send("c", "a", &records);
    assert_eq!(w.open("a").shelf.rows(), before);
    let vote = answer(&w, &id, &"11".repeat(32));
    assert_eq!(w.st("a").ext_sign_blocker(&vote), Some(Why::RequestUnknown));
}

/// The id binds neither writer nor epoch, so any seat can sign a copy: it
/// closes nothing and pays for itself.
#[test]
fn a_copied_message_changes_nothing() {
    let mut w = World::new(&ABC);
    w.commit(mode(1, "off", 1));
    w.commit(mode(2, "on", 1));
    w.run(2);
    let id = w.write("b", 1);
    w.run(4);
    let old = w.signed(Message { by: "c".to_string(), at: 0, ..w.message("b", 1, None, 0) });
    w.send("c", "a", &[ExtRecord::Message(old)]);
    w.run(65);
    assert_eq!(w.closed("a", &id), None);
    w.commit(mode(3, "off", 3));
    w.commit(mode(4, "on", 3));
    let new = w.signed(Message { by: "a".to_string(), ..w.message("b", 1, None, 4) });
    w.send("a", "c", std::slice::from_ref(&ExtRecord::Message(new.clone())));
    w.run(2);
    w.send("a", "c", &[ExtRecord::Message(new)]);
    w.run(65);
    assert_eq!(w.closed("c", &id).map(|c| c.kind), Some(ClosedKind::Off), "no copy brings it back");
}

#[test]
fn undecided_messages_are_bounded_per_seat() {
    let mut w = World::new(&ABC);
    for n in 0..MESSAGES_PER_SEAT {
        w.write("a", n);
    }
    let more = w.message("a", 99, None, 0);
    assert_eq!(w.st("a").ext_put_local(vec![ExtRecord::Message(more.clone())]), Err(Why::TooManyDrafts));
    w.run(8);
    // a seat behind on the chain still sees decided ones as undecided
    for n in 100..100 + 3 * MESSAGES_PER_SEAT {
        let m = w.message("c", n, None, 0);
        w.send("c", "a", &[ExtRecord::Message(m)]);
    }
    let of = |w: &mut World, by: &str| {
        let e = w.open("a").shelf.roots().filter(|(_, e)| e.records().any(|h| matches!(&h.rec, ExtRecord::Message(m) if m.by == by)));
        e.count()
    };
    assert_eq!((of(&mut w, "a"), of(&mut w, "c")), (MESSAGES_PER_SEAT, 2 * MESSAGES_PER_SEAT));
    // none of it is the client's
    for n in 0..5 {
        w.submit("a", &format!("r{n}"), "t");
    }
    // a decided one makes room
    let first = w.message("a", 0, None, 0).id;
    w.commit(send(&w, &first));
    w.run(2);
    w.st("a").ext_put_local(vec![ExtRecord::Message(more)]).expect("room again");
}

#[test]
fn a_seat_signs_only_a_message_it_holds() {
    let mut w = World::new(&ABC);
    let id = w.write("a", 1);
    w.run(6);
    let vote = send(&w, &id);
    assert_eq!(w.st("b").ext_sign_blocker(&vote), None);
    let foreign = json!({ "op": "message", "id": id, "key": "00000000000000ab" });
    assert_eq!(w.st("b").ext_sign_blocker(&foreign), Some(Why::MessageUnknown));
    let request = w.submit("a", "one", "t");
    w.run(6);
    let other = send(&w, &request);
    assert_eq!(w.st("b").ext_sign_blocker(&other), Some(Why::MessageUnknown));
    w.lose_store("c");
    assert_eq!(w.st("c").ext_sign_blocker(&vote), Some(Why::StoreBehind));
    w.commit(mode(1, "off", 1));
    assert_eq!(w.st("b").ext_sign_blocker(&vote), Some(Why::MessageClosed));
}

/// The time runs from the release, never before; a pause does not end it.
#[test]
fn a_message_goes_some_time_after_its_release() {
    let mut w = World::new(&ABC);
    let (one, two) = (w.write("a", 1), w.write("a", 2));
    w.run(6);
    let vote = send(&w, &two);
    w.card("a", 70, &vote);
    w.commit(send(&w, &one));
    w.commit(mode(1, "paused", 0));
    w.skip(RETENTION + 100);
    assert_eq!((w.closed("a", &one), w.closed("a", &two)), (None, None), "nothing left yet");
    w.commit(mode(2, "on", 0));
    w.sent(&one);
    w.run(3);
    let closed = w.closed("a", &one).expect("sent");
    assert_eq!((closed.kind, closed.at), (ClosedKind::Sent, w.now - 3));
    let mark = w.mark("b", &one, "a").expect("a mark");
    assert_eq!((mark.closed, mark.released), (Some(closed), vec![one.clone()]));
    // an off takes no message back that left
    w.commit(mode(3, "off", 3));
    w.run(3);
    assert_eq!(w.closed("a", &one).map(|c| c.kind), Some(ClosedKind::Sent));
    assert_eq!(w.closed("a", &two).map(|c| c.kind), Some(ClosedKind::Off));
    w.now += RETENTION - 100;
    w.run(3);
    assert!(w.life("a", &one).is_some(), "not before its time");
    w.now += 200;
    w.run(3);
    assert!(w.open("a").shelf.roots().next().is_none());
    assert_eq!(w.open("a").shelf.tomb(&hash_of(&one)).map(|t| t.kind), Some(ClosedKind::Sent));
}

#[test]
fn off_and_a_revoked_key_close_a_decided_message() {
    for (end, kind) in [(mode(1, "off", 1), ClosedKind::Off), (Value::Null, ClosedKind::Revoked)] {
        let mut w = World::new(&ABC);
        let id = w.write("a", 1);
        w.run(6);
        w.commit(send(&w, &id));
        w.run(2);
        assert_eq!(w.closed("a", &id), None);
        let end = if end.is_null() { json!({ "op": "key_revoke", "key": w.key.id() }) } else { end };
        w.commit(end);
        w.run(2);
        assert_eq!(w.closed("a", &id).map(|c| c.kind), Some(kind));
        w.skip(RETENTION + 10);
        assert_eq!(w.open("a").shelf.roots().count(), 0, "it waits for no release");
    }
}

#[test]
fn a_displaced_message_waits_again() {
    let mut w = World::new(&ABC);
    let id = w.write("a", 1);
    w.run(6);
    let without = w.b.clone();
    w.commit(send(&w, &id));
    w.run(1);
    w.sent(&id);
    w.run(2);
    assert_eq!(w.closed("a", &id).map(|c| c.kind), Some(ClosedKind::Sent));
    w.st("a").adopt_chain(without.blocks.clone());
    w.run(2);
    let life = w.life("a", &id).expect("held");
    assert_eq!((life.closed, life.let_out), (None, false));
}

/// Displaced in the very beat it left: decided again, it waits for its own
/// release.
#[test]
fn a_release_does_not_outlive_its_block() {
    let mut w = World::new(&ABC);
    let id = w.write("a", 1);
    w.run(6);
    let without = w.b.clone();
    w.commit(send(&w, &id));
    w.run(1);
    w.sent(&id);
    w.st("a").adopt_chain(without.blocks.clone());
    w.run(2);
    assert!(!w.life("a", &id).expect("held").let_out);
}

/// The group keeps 128 of them: a seat that starts over learns the end of
/// an older one from the others.
#[test]
fn a_message_the_group_dropped_is_known_by_marks() {
    let mut w = World::new(&ABC);
    let id = w.write("a", 1);
    w.run(6);
    w.commit(send(&w, &id));
    w.run(1);
    w.sent(&id);
    w.run(3);
    let at = w.closed("a", &id).expect("sent").at;
    w.lose_store("c");
    for n in 0..MESSAGES_KEPT {
        w.commit(send(&w, &format!("{n:064x}")));
    }
    w.run(200);
    assert_eq!(w.closed("c", &id), Some(Closed { kind: ClosedKind::Sent, at }));
}

/// What a record refers to must be here when this seat takes it in; from a
/// peer it is kept.
#[test]
fn about_names_something_of_the_same_key() {
    let mut w = World::new(&ABC);
    let (note, request) = (w.write("a", 1), w.submit("a", "one", "t"));
    w.run(6);
    let gone = "77".repeat(32);
    let ask = |w: &World, idem: &str, about: &str| {
        let mut r = w.request(idem, "t");
        r.about = Some(about.to_string());
        r.id = r.derived_id(&w.rid());
        r.key_sig = w.key.sign_request(&w.rid(), &r.id);
        let intake = w.intake(&r.id, "a", w.now, 0);
        vec![ExtRecord::Request(r), intake]
    };
    for about in [&gone, &request] {
        let bad = ask(&w, "two", about);
        assert_eq!(w.st("a").ext_put_local(bad), Err(Why::AboutUnknown));
    }
    let good = ask(&w, "two", &note);
    w.st("a").ext_put_local(good).expect("a reply");
    for about in [&gone, &note] {
        let bad = w.message("a", 5, Some(about), 0);
        assert_eq!(w.st("a").ext_put_local(vec![ExtRecord::Message(bad)]), Err(Why::AboutUnknown));
    }
    let good = w.message("a", 5, Some(&request), 0);
    w.st("a").ext_put_local(vec![ExtRecord::Message(good)]).expect("a follow-up");
    let from_c = w.message("c", 6, Some(&gone), 0);
    let id = from_c.id.clone();
    w.send("c", "a", &[ExtRecord::Message(from_c)]);
    assert!(w.life("a", &id).is_some());
}
