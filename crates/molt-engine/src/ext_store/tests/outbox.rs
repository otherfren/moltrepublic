// SPDX-License-Identifier: GPL-3.0-or-later

//! In which order a seat's own records leave.

use super::*;

/// What `seat` sent, in order: its record and the request that is about.
fn sent(w: &World, seat: &str) -> Vec<(ExtRecord, Hash)> {
    let parts = w.log.iter().filter(|(from, _)| from == seat).filter_map(|(_, f)| match ExtFrame::from_frame(f) {
        Ok(ExtFrame::Part(p)) => ExtRecord::read(&p.bytes).ok(),
        _ => None,
    });
    parts.map(|r| { let root = r.root(); (r, root) }).collect()
}

/// The world with a key that may have many requests open, and another one.
fn busy() -> (World, ConsulateKey) {
    let mut w = World::new(&ABC);
    let keys = [(); 2].map(|()| {
        let key = ConsulateKey::draw().expect("random");
        let mut set = key_set(&key);
        set["limits"]["open"] = json!(100);
        w.commit(set);
        key
    });
    let [many, few] = keys;
    w.key = many;
    (w, few)
}

/// `n` requests of the world's key taken in at `a`, their ids in order.
fn requests(w: &mut World, n: usize) -> Vec<Hash> {
    (0..n).map(|i| hash_of(&w.submit("a", &format!("r{i}"), "text"))).collect()
}

#[test]
fn api_keys_take_turns_and_the_dao_waits_for_none() {
    let (mut w, mut other) = busy();
    std::mem::swap(&mut w.key, &mut other);
    let early = w.submit("b", "early", "text");
    std::mem::swap(&mut w.key, &mut other);
    w.run(5);
    let many = requests(&mut w, 100);
    std::mem::swap(&mut w.key, &mut other);
    let few = requests(&mut w, 2);
    let answer = w.content(&early, "a", 1, "an answer");
    w.st("a").ext_put_local(vec![ExtRecord::Content(answer)]).expect("put up");
    w.log.clear();
    w.run(60);
    let sent = sent(&w, "a");
    let at = |id: &Hash| sent.iter().position(|(r, root)| root == id && matches!(r, ExtRecord::Intake(_))).expect("it left");
    assert!(sent.iter().take(3).any(|(r, _)| matches!(r, ExtRecord::Content(_))), "the DAO's own");
    assert!(at(&few[0]) < 8 && at(&few[1]) < 12, "{} {}", at(&few[0]), at(&few[1]));
    // within a key the order stays, and none is forgotten
    assert!(many.windows(2).all(|two| at(&two[0]) < at(&two[1])));
    let request = |id: &Hash| sent.iter().position(|(r, root)| root == id && matches!(r, ExtRecord::Request(_))).expect("it left");
    assert!(many.iter().chain(&few).all(|id| request(id) < at(id)), "a request before what is about it");
}

/// Its end is worth nothing to who does not have the request.
#[test]
fn what_is_about_a_request_never_passes_it() {
    let (mut w, _) = busy();
    let ids = requests(&mut w, 20);
    let last = hex::encode(ids[19]);
    let cancel = w.cancel(&last, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("withdrawn");
    w.log.clear();
    w.run(20);
    let about: Vec<_> = sent(&w, "a").into_iter().filter(|(_, root)| *root == ids[19]).map(|(r, _)| r).collect();
    assert!(matches!(about[..], [ExtRecord::Request(_), ExtRecord::Intake(_), ExtRecord::Cancel(_), ..]), "{about:?}");
}

/// Every seat gets what was pushed out by its summaries.
#[test]
fn a_full_outbox_drops_from_the_longest_line() {
    let (mut w, mut other) = busy();
    let lost = requests(&mut w, 1)[0];
    let one = w.key.id().to_string();
    std::mem::swap(&mut w.key, &mut other);
    let few = requests(&mut w, 1)[0];
    let o = w.open("a");
    for n in 0..OUTBOX_MAX {
        let mut name = [7; 32];
        name[..8].copy_from_slice(&n.to_le_bytes());
        o.outbox.push(Some(&one), name, (name, 0));
    }
    assert_eq!(o.outbox.len(), OUTBOX_MAX);
    w.log.clear();
    w.run(2);
    let left = |w: &World, id: &Hash| sent(w, "a").iter().any(|(r, root)| root == id && matches!(r, ExtRecord::Request(_)));
    assert!(left(&w, &few) && !left(&w, &lost));
    w.run(2 * SUMMARY_SECS);
    assert!(w.same_rows() && w.open("c").shelf.root(&lost).is_some(), "the summary brought it");
}

/// A line whose first record is not on the disk yet holds up no other.
#[test]
fn a_line_that_waits_for_the_disk_holds_up_no_other() {
    let (h, on_disk) = (|n: u8| [n; 32], |step: u64| step <= 1);
    let mut q = super::super::outbox::Outbox::default();
    q.push(Some("one"), h(1), (h(1), 2));
    q.push(None, h(2), (h(2), 2));
    q.push(Some("other"), h(3), (h(3), 1));
    assert_eq!((q.pop(on_disk), q.pop(on_disk)), (Some(h(3)), None));
    q.push(Some("one"), h(4), (h(4), 1));
    assert_eq!(q.pop(on_disk), None, "nor does it leave out of turn");
    assert_eq!((q.pop(|_| true), q.pop(|_| true), q.pop(|_| true)), (Some(h(2)), Some(h(1)), Some(h(4))));
    assert_eq!(q.len(), 0);
}
