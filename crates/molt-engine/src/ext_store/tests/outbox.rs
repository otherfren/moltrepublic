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
    assert!(sent.iter().take(4).any(|(r, _)| matches!(r, ExtRecord::Content(_))), "the DAO's own");
    assert!(at(&few[0]) < 8 && at(&few[1]) < 12, "{} {}", at(&few[0]), at(&few[1]));
    // within a key the order stays, and none is forgotten
    assert!(many.windows(2).all(|two| at(&two[0]) < at(&two[1])));
    let request = |id: &Hash| sent.iter().position(|(r, root)| root == id && matches!(r, ExtRecord::Request(_))).expect("it left");
    assert!(many.iter().chain(&few).all(|id| request(id) < at(id)), "a request before what is about it");
}

/// What is about a request leaves right behind it, not behind the whole line.
#[test]
fn what_is_about_a_waiting_request_leaves_with_it() {
    let (mut w, _) = busy();
    let ids = requests(&mut w, 20);
    let cancel = w.cancel(&hex::encode(ids[0]), "a");
    w.st("a").ext_put_local(vec![cancel]).expect("withdrawn");
    let answer = w.content(&hex::encode(ids[1]), "a", 1, "an answer");
    w.st("a").ext_put_local(vec![ExtRecord::Content(answer)]).expect("put up");
    w.log.clear();
    w.run(20);
    let sent = sent(&w, "a");
    let kinds = |id: &Hash| -> Vec<(usize, ExtRecord)> { sent.iter().cloned().enumerate().filter(|(_, (_, root))| root == id).map(|(at, (r, _))| (at, r)).collect() };
    let (one, two) = (kinds(&ids[0]), kinds(&ids[1]));
    assert!(matches!(one[..], [(_, ExtRecord::Request(_)), (_, ExtRecord::Intake(_)), (2, ExtRecord::Cancel(_)), ..]), "{one:?}");
    assert!(matches!(two[..], [(_, ExtRecord::Request(_)), (_, ExtRecord::Intake(_)), (at, ExtRecord::Content(_)), ..] if at < 8), "{two:?}");
}

/// Every seat gets what was pushed out by its summaries, and nothing leaves
/// by halves.
#[test]
fn a_full_outbox_drops_whole_requests_from_the_longest_line() {
    let (mut w, mut other) = busy();
    w.open("a").outbox.max = 101;
    std::mem::swap(&mut w.key, &mut other);
    let few = requests(&mut w, 2);
    std::mem::swap(&mut w.key, &mut other);
    let many = requests(&mut w, 100);
    assert_eq!(w.open("a").outbox.len(), 100);
    w.log.clear();
    w.run(30);
    let left = |w: &World, id: &Hash| {
        let all = sent(w, "a");
        let has = |f: fn(&ExtRecord) -> bool| all.iter().any(|(r, root)| root == id && f(r));
        (has(|r| matches!(r, ExtRecord::Request(_))), has(|r| matches!(r, ExtRecord::Intake(_))))
    };
    assert!(few.iter().all(|id| left(&w, id) == (true, true)));
    assert_eq!(left(&w, &many[99]), (true, true));
    assert!(many.iter().all(|id| { let (r, i) = left(&w, id); r == i }), "no halves");
    assert_eq!(left(&w, &many[0]), (false, false), "the oldest went");
    w.run(2 * SUMMARY_SECS);
    assert!(w.same_rows() && many.iter().all(|id| w.open("c").shelf.root(id).is_some()), "the summary brought them");
}

type Queue = super::super::outbox::Outbox;

fn all_of(q: &mut Queue) -> Vec<u8> {
    std::iter::from_fn(|| q.pop(|_| true)).map(|h| h[0]).collect()
}

/// Peers keep a request without its intake only for a while, and few of them.
#[test]
fn a_turn_is_a_whole_request() {
    let mut q = Queue::default();
    let h = |n: u8| [n; 32];
    for n in 0..32_u8 {
        let key = format!("{n:02}");
        q.push(Some(&key), h(n), (h(n), 0));
        q.push(Some(&key), h(n), (h(100 + n), 0));
    }
    q.push(None, h(200), (h(200), 0));
    q.push(None, h(201), (h(201), 0));
    // an updated mark on a request that waits
    q.push(None, h(1), (h(202), 0));
    let order = all_of(&mut q);
    assert_eq!(order[..8], [0, 100, 200, 1, 101, 202, 201, 2]);
    assert!((0..32_u8).all(|n| order.windows(2).any(|w| w == [n, 100 + n])), "{order:?}");
    assert_eq!(order.len(), 67);
}

/// A line whose first record is not on the disk yet holds up no other.
#[test]
fn a_line_that_waits_for_the_disk_holds_up_no_other() {
    let (h, on_disk) = (|n: u8| [n; 32], |step: u64| step <= 1);
    let mut q = Queue::default();
    q.push(Some("one"), h(1), (h(1), 2));
    q.push(None, h(2), (h(2), 2));
    q.push(Some("other"), h(3), (h(3), 1));
    q.push(None, h(3), (h(5), 2));
    assert_eq!((q.pop(on_disk), q.pop(on_disk)), (Some(h(3)), None));
    q.push(Some("one"), h(4), (h(4), 1));
    assert_eq!(q.pop(on_disk), None, "nor does it leave out of turn");
    assert_eq!(all_of(&mut q), [5, 2, 1, 4]);
    assert_eq!(q.len(), 0);
}
