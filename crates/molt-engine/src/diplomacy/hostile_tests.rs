// SPDX-License-Identifier: GPL-3.0-or-later

//! What up to m-1 hostile seats of ours cannot do with false small records.

use molt_core::consulate::ModeValue;
use molt_core::diplomacy::{Folder, Statement, DIPLOMACY_FEATURE};
use molt_core::ext_store::{Arrival, Book, DipContent, DipMark, DipRecord, ExtText, Sent};
use molt_net::ext_frames::{want_frame, ExtFrame, Hash};
use molt_storage::identity_sign;
use rand_chacha::rand_core::{RngCore, SeedableRng};
use rand_chacha::ChaCha20Rng;
use serde_json::json;

use super::contact_tests::Dao;
use super::drive_tests::{runtime, Desk};
use super::message_tests::disk;
use super::review_tests::{hand, holds, kind, put_up, rows, Ghost, DAY, MESSAGE};
use crate::ext_store::shelf::hash_of;
use crate::wallet_run::tests::finalize;
use crate::State;

const SEATS: [&str; 10] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];

pub(super) fn dao(seats: usize, m: u8) -> Dao {
    Dao::of(Desk::of(&SEATS[..seats], m, &[DIPLOMACY_FEATURE]), "Ada")
}

pub(super) fn arrival(a: &mut Dao, digest: &str, via: &str, at: u64, invite: Option<String>) -> DipRecord {
    let rid = a.seat().republic_id();
    let mut arr = Arrival { digest: digest.into(), via: via.into(), at, invite, sig: String::new() };
    arr.sig = identity_sign(a.d.b.key(via), &arr.signed_bytes(&rid));
    DipRecord::Arrival(arr)
}

fn mark(a: &mut Dao, root: &str, by: &str, n: u64, sent: Sent) -> DipRecord {
    let rid = a.seat().republic_id();
    let mut m = DipMark { root: root.into(), by: by.into(), n, stored: true, sent: Some(sent), released: false, held_gen: 1, sig: String::new() };
    m.sig = identity_sign(a.d.b.key(by), &m.signed_bytes(&rid));
    DipRecord::Mark(m)
}

fn to_all(a: &mut Dao, from: &str, rec: &DipRecord) {
    for (st, _) in a.d.seats.iter_mut().filter(|(st, _)| st.member() != from) {
        hand(st, from, rec);
    }
}

fn digest(st: &State, id: &Hash) -> Option<[u8; 16]> {
    st.dip.ext.open.as_ref().expect("open").shelf.rows().get(id).copied()
}

/// Each of `by` says the card came by a link nobody has.
fn false_arrivals(a: &mut Dao, card: &str, by: &[&str]) {
    let at = a.d.now + 3_000;
    for by in by {
        let rec = arrival(a, card, by, at, Some("ff".repeat(32)));
        to_all(a, by, &rec);
    }
}

/// Attempts to reach a contact in two days. Three of seven tell of false
/// arrivals once, after the vote.
fn reached(attack: bool) -> usize {
    let (mut a, mut b) = (dao(3, 2), dao(7, 4));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    b.apply(vote);
    if attack {
        false_arrivals(&mut b, &draft.draft, &["e", "f", "g"]);
    }
    b.d.all(finalize);
    b.pass(300);
    b.pass_by(2 * DAY, 600, 1);
    b.out.len()
}

#[test]
fn false_arrivals_cut_no_contact_off() {
    let rt = runtime();
    let _guard = rt.enter();
    assert!(reached(false) > 0, "control");
    assert!(reached(true) > 0, "never reached");
}

#[test]
fn false_arrivals_remove_no_draft() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (dao(7, 4), dao(3, 2));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    b.decide(vote);
    b.pass(300);
    a.hear(&mut b);
    let before = a.view().drafts;
    assert_eq!(before.len(), 1, "control");
    false_arrivals(&mut a, &before[0].draft, &["e", "f", "g"]);
    a.pass(120);
    assert_eq!(a.view().drafts.len(), 1);
}

/// All seats lost the way to a contact. Its next link leads there again.
#[test]
fn a_new_link_reaches_a_contact_that_was_cut_off() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    b.apply(vote);
    false_arrivals(&mut b, &draft.draft, &["a", "b", "c"]);
    let own = b.d.now + 3_000;
    let rec = arrival(&mut b, &draft.draft, "a", own, Some("ff".repeat(32)));
    hand(b.seat(), "b", &rec);
    b.d.all(finalize);
    b.pass_by(7_200, 60, 1);
    assert!(b.out.is_empty(), "control: cut off");
    let next = a.link();
    b.import(&next);
    assert!(b.view().drafts.is_empty(), "still the contact");
    b.pass(300);
    assert!(!b.out.is_empty());
    a.hear(&mut b);
    assert_eq!(a.view().drafts.len(), 1);
    // with the way open the key is taken
    assert!(b.seat().cmd_diplomacy_link_import(&next).is_err());
}

/// More small records than one root keeps, in another order at each seat.
fn small_records(marks: bool, seats: usize, m: u8, keeps: usize) {
    let mut a = dao(seats, m);
    let p = Ghost::new(&mut a, 1, "P");
    for seed in 0..2 {
        let mut rng = ChaCha20Rng::seed_from_u64(seed);
        let s = p.message(&format!("{seed:064x}"), "hello");
        p.mail(a.seat(), &s, Some("hello"));
        a.pass(300);
        let (root, id) = (s.digest(), hash_of(&s.digest()));
        let base = a.d.now + 1_000;
        let mut all = Vec::new();
        for (i, by) in (0_u64..).zip(&SEATS[1..seats]) {
            if marks {
                all.push(mark(&mut a, &root, by, 1 << 60, Sent { k: 1, at: base + 100 * i + 50 }));
                // the newer one tells of an earlier attempt
                all.push(mark(&mut a, &root, by, 1 << 61, Sent { k: 1, at: base + 10 * i }));
            } else {
                for _ in 0..2 {
                    let invite = (rng.next_u32() % 3 == 0).then(|| "ab".repeat(32));
                    let at = base + u64::from(rng.next_u32() % 2_000);
                    all.push(arrival(&mut a, &root, by, at, invite));
                }
            }
        }
        for seat in 0..seats {
            let mut mine: Vec<DipRecord> = all.iter().filter(|_| rng.next_u32() % 4 > 0).cloned().collect();
            for i in (1..mine.len()).rev() {
                mine.swap(i, usize::try_from(rng.next_u32()).expect("small") % (i + 1));
            }
            let from = if seat == 2 { "b" } else { "c" };
            mine.iter().for_each(|r| hand(&mut a.d.seats[seat].0, from, r));
        }
        a.pass_by(3_600, 60, 2);
        let first = digest(&a.d.seats[0].0, &id);
        assert!(a.d.seats.iter().all(|(st, _)| digest(st, &id) == first), "m={m} seed {seed}: the stores differ");
        a.pass_by(1_800, 60, 2);
        assert_eq!(digest(&a.d.seats[0].0, &id), first, "m={m} seed {seed}: no end");
        let e = a.seat().dip.ext.open.as_ref().expect("open").shelf.root(&id).expect("held");
        let kept = if marks { super::book::marks(e).count() } else { super::book::arrivals(e).count() };
        assert_eq!(kept, keeps, "m={m}");
    }
}

#[test]
fn small_records_in_any_order_leave_the_same_ones() {
    let rt = runtime();
    let _guard = rt.enter();
    for (seats, m, keeps) in [(4, 2, 3), (5, 4, 4)] {
        small_records(false, seats, m, keeps);
        small_records(true, seats, m, keeps);
    }
}

#[test]
#[ignore = "minutes"]
fn small_records_in_any_order_leave_the_same_ones_in_a_large_dao() {
    let rt = runtime();
    let _guard = rt.enter();
    for (seats, m, keeps) in [(9, 8, 8), (10, 9, 8)] {
        small_records(false, seats, m, keeps);
        small_records(true, seats, m, keeps);
    }
}

/// What the four honest of seven seats send in an hour.
fn sends(attack: bool) -> usize {
    let mut a = dao(7, 4);
    let p = Ghost::new(&mut a, 1, "P");
    let card = put_up(&mut a, &p.peer, "Hello");
    let id = card["id"].as_str().expect("id").to_string();
    a.decide(card);
    a.pass_by(6 * 3_600, 20, 2);
    if attack {
        let root = hex::encode(a.seat().dip.ext.open.as_ref().expect("open").shelf.index().own_message(&id).expect("signed"));
        let at = a.d.now + 3_500;
        for by in ["e", "f", "g"] {
            let rec = mark(&mut a, &root, by, u64::MAX, Sent { k: 0, at });
            to_all(&mut a, by, &rec);
        }
    }
    let mut n = 0;
    for _ in 0..360 {
        a.d.now += 10;
        a.d.beat();
        a.d.beat();
        for (st, _) in &mut a.d.seats[..4] {
            n += st.dip.post.out.replace(Vec::new()).expect("kept").iter().filter(|x| kind(x) == MESSAGE).count();
        }
    }
    n
}

#[test]
fn false_marks_make_no_seat_repeat_itself() {
    let rt = runtime();
    let _guard = rt.enter();
    let (control, n) = (sends(false), sends(true));
    assert!(n <= control + 5, "{control} -> {n}");
}

/// What the four honest of seven seats try on each of four days, while the
/// others renew marks of a high count.
fn tries_a_day() -> Vec<usize> {
    let mut a = dao(7, 4);
    let p = Ghost::new(&mut a, 1, "P");
    let card = put_up(&mut a, &p.peer, "Hello");
    let id = card["id"].as_str().expect("id").to_string();
    a.decide(card);
    a.pass_by(120, 20, 2);
    let root = hex::encode(a.seat().dip.ext.open.as_ref().expect("open").shelf.index().own_message(&id).expect("signed"));
    let mut days = vec![0; 4];
    for n in &mut days {
        for tick in 0..288 {
            if tick % 48 == 0 {
                let now = a.d.now;
                for by in ["e", "f", "g"] {
                    let rec = mark(&mut a, &root, by, (1 << 60) + now, Sent { k: u32::MAX, at: now + 3_500 });
                    to_all(&mut a, by, &rec);
                }
            }
            a.d.now += 300;
            a.d.beat();
            for (st, _) in &mut a.d.seats[..4] {
                *n += st.dip.post.out.replace(Vec::new()).expect("kept").iter().filter(|x| kind(x) == MESSAGE).count();
            }
        }
    }
    days
}

#[test]
fn marks_of_others_put_an_attempt_off_a_day_at_most() {
    let rt = runtime();
    let _guard = rt.enter();
    let days = tries_a_day();
    assert!(days.iter().all(|n| (3..=5).contains(n)), "{days:?}");
}

/// `on` is applied, not final. A real cut took the votes before it.
fn mode_after_a_cut(void: Option<u32>) -> ModeValue {
    let mut a = Dao::new("Ada");
    a.mode("paused");
    a.mode("off");
    let (_, cut) = crate::chain::diplomacy_tests::cut_of(&a.d.b);
    a.d.b.push(cut.clone());
    a.d.all(|st| st.receive_block(cut.clone()));
    a.d.all(finalize);
    assert!(a.seat().chain.checkpoint_blob.is_some() && a.seat().chain.blocks[0].height == cut.height, "pruned");
    if let Some(rev) = void {
        a.decide(json!({ "op": "mode", "rev": rev, "value": "paused", "off_rev": 0 }));
    }
    a.apply(json!({ "op": "mode", "rev": 3, "value": "on", "off_rev": 2 }));
    a.pass(30);
    assert_eq!(a.seat().diplomacy_mode().value, ModeValue::On, "applied");
    a.seat().dip_mode()
}

#[test]
fn a_void_vote_after_a_cut_loosens_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    assert_eq!([None, Some(1), Some(2)].map(mode_after_a_cut), [ModeValue::Off; 3]);
}

/// Void for its `off_rev`, not for its number.
#[test]
fn a_void_vote_of_the_next_number_loosens_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.mode("off");
    a.decide(json!({ "op": "mode", "rev": 2, "value": "paused", "off_rev": 0 }));
    assert_eq!(a.seat().diplomacy_mode().value, ModeValue::Off, "void");
    a.apply(json!({ "op": "mode", "rev": 2, "value": "on", "off_rev": 1 }));
    a.pass(30);
    assert_eq!((a.seat().diplomacy_mode().value, a.seat().dip_mode()), (ModeValue::On, ModeValue::Off));
}

/// One of two texts of an id has our receipt. A seat says again and again that
/// the other just came.
#[test]
fn one_seat_keeps_no_rival_text() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let id = "aa".repeat(32);
    let mut two = [("one", p.message(&id, "one")), ("two", p.message(&id, "two"))];
    two.sort_by_key(|(_, s)| Statement::digest(s));
    // the seat takes the higher no more once it has the lower
    for (text, s) in two.iter().rev() {
        p.mail(a.seat(), s, Some(text));
    }
    let (low, high) = (&two[0].1, &two[1].1);
    assert!(holds(a.seat(), low) && holds(a.seat(), high), "control");
    for _ in 0..12 {
        let now = a.d.now;
        let rec = arrival(&mut a, &high.digest(), "c", now, None);
        to_all(&mut a, "c", &rec);
        a.pass_by(1_800, 60, 1);
    }
    assert!(!holds(a.seat(), high) && holds(a.seat(), low));
    assert_eq!(rows(a.seat(), Folder::Inbox).len(), 1);
}

/// Seconds after a start until a seat speaks that no other tells a head: with
/// a relay for `on` beats, then without for `off`.
fn speaks_after(on: u64, off: u64) -> Option<u64> {
    let mut a = Dao::new("Ada");
    a.d.unsure = vec![2];
    a.d.seats[2].0.chain.peer_head_n.clear();
    a.d.reopen_seat(2);
    (0..1_080_u64).find_map(|i| {
        a.d.seats[2].0.dao.deaf = i % (on + off) >= on;
        a.pass(10);
        (!a.d.seats[2].0.dao_chain_waits()).then_some(i * 10)
    })
}

/// The time adds up over losses of any length, but after a long one the seat
/// has to be there for one round of head reports.
#[test]
fn long_losses_silence_no_seat_for_good() {
    let rt = runtime();
    let _guard = rt.enter();
    assert!(speaks_after(54, 27).is_some());
    let long = speaks_after(54, 36).expect("silent for three hours");
    assert!((900 + 400..=900 + 440).contains(&long), "{long}");
    assert_eq!(speaks_after(30, 36), None, "a newer head may have come in every gap");
}

/// One text of c to `peer` with two valid signatures.
fn signed_twice(a: &mut Dao, peer: &str) -> [DipContent; 2] {
    use curve25519_dalek::{edwards::EdwardsPoint, scalar::Scalar};
    use sha2::{Digest, Sha512};
    let (rid, now) = (a.seat().republic_id(), a.d.now);
    let mut c = DipContent {
        id: "ee".repeat(32), peer: peer.into(), reply_to: None, salt: "11".repeat(32), text: Some(ExtText("Hello".into())), json: None,
        files: Vec::new(), by: "c".into(), at: now, sig: String::new(),
    };
    let (sk, msg) = (a.d.b.key("c").clone(), c.signed_bytes(&rid));
    c.sig = identity_sign(&sk, &msg);
    let vk = sk.verifying_key().to_bytes();
    let r = Scalar::from(987_654_321_u64);
    let big_r = EdwardsPoint::mul_base(&r).compress().to_bytes();
    let k = Scalar::from_bytes_mod_order_wide(&Sha512::new().chain_update(big_r).chain_update(vk).chain_update(&msg).finalize().into());
    let second = DipContent { sig: hex::encode([big_r, (r + k * sk.to_scalar()).to_bytes()].concat()), ..c.clone() };
    assert!(molt_storage::identity_verify(&hex::encode(vk), &msg, &second.sig) && second.sig != c.sig);
    [c, second]
}

/// The hostile author of a text signs it twice.
#[test]
fn one_text_with_two_signatures_ends_as_one_record() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let rid = a.seat().republic_id();
    let [c, second] = signed_twice(&mut a, &p.peer);
    hand(&mut a.d.seats[0].0, "c", &DipRecord::Content(c.clone()));
    hand(&mut a.d.seats[1].0, "c", &DipRecord::Content(second));
    a.decide(json!({ "op": "message", "id": c.id, "peer": p.peer, "reply_to": null, "version": c.derived_version(&rid), "epoch": 0 }));
    a.pass_by(6 * 3_600, 60, 2);
    let id = hash_of(&c.id);
    assert_eq!(rows(a.seat(), Folder::Outbox).len(), 1);
    assert_eq!(digest(&a.d.seats[0].0, &id), digest(&a.d.seats[1].0, &id));
}

/// The place of a small record is paid for when its root opens, whatever the
/// seat is called.
#[test]
fn a_long_name_costs_a_root_nothing_more() {
    let rt = runtime();
    let _guard = rt.enter();
    for long in ["n".repeat(64), "ü".repeat(64), "\"".repeat(64)] {
        let long: &'static str = Box::leak(long.into_boxed_str());
        let mut a = Dao::of(Desk::of(&["a", "b", long], 2, &[DIPLOMACY_FEATURE]), "Ada");
        let p = Ghost::new(&mut a, 1, "P");
        let s = p.message(&"aa".repeat(32), "hello");
        p.mail(a.seat(), &s, Some("hello"));
        let load = |a: &mut Dao| a.seat().dip.ext.open.as_ref().expect("open").shelf.total().index;
        let before = load(&mut a);
        let at = a.d.now + 3_000;
        for rec in [
            arrival(&mut a, &s.digest(), long, at, Some("ab".repeat(32))),
            mark(&mut a, &s.digest(), long, u64::MAX, Sent { k: u32::MAX, at }),
        ] {
            let hash = a.seat().dip.ext.open.as_ref().expect("open").shelf.name(&rec);
            hand(a.seat(), long, &rec);
            assert!(a.seat().dip.ext.open.as_ref().expect("open").shelf.holds(&hash), "control");
        }
        assert_eq!(load(&mut a), before);
    }
}

/// The signature that wins goes out once it is on the disk, and the other one
/// never again.
#[test]
fn a_second_signature_replaces_the_first_on_the_disk_too() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let rid = a.seat().republic_id();
    let mut both = signed_twice(&mut a, &p.peer);
    both.sort_by(|x, y| y.sig.cmp(&x.sig));
    let [loser, winner] = both;
    a.decide(json!({ "op": "message", "id": loser.id, "peer": p.peer, "reply_to": null, "version": loser.derived_version(&rid), "epoch": 0 }));
    let id = hash_of(&loser.id);
    let name = |st: &State, c: &DipContent| st.dip.ext.open.as_ref().expect("open").shelf.name(&DipRecord::Content(c.clone()));
    let on_disk = |st: &State, c: &DipContent| st.dip.ext.open.as_ref().expect("open").shelf.on_disk(&name(st, c));
    let beats = |a: &mut Dao, n: u64| {
        let mut sent = Vec::new();
        for _ in 0..n {
            a.d.now += 1;
            let now = a.d.now;
            let st = a.seat();
            st.dip_tick(now);
            st.ext_send(now);
            sent.extend(st.dip.ext.sent.replace(Vec::new()).expect("a test wire"));
        }
        let parts = sent.iter().filter_map(|f| if let Ok(ExtFrame::Part(p)) = ExtFrame::from_frame(f) { Some(p.bytes) } else { None });
        parts.filter_map(|b| if let Ok(DipRecord::Content(c)) = DipRecord::from_bytes(&b) { Some(c.sig) } else { None }).collect::<Vec<_>>()
    };
    hand(a.seat(), "c", &DipRecord::Content(loser.clone()));
    beats(&mut a, 5);
    assert!(on_disk(a.seat(), &loser));
    disk(&a, 0, false);
    hand(a.seat(), "c", &DipRecord::Content(winner.clone()));
    let lacks = [name(a.seat(), &loser)].into();
    let ask = want_frame(Book::Diplomacy, &[id].into(), &lacks).expect("fits");
    a.seat().cmd_net_ext_frame("b", &ask).expect("ack");
    assert_eq!(beats(&mut a, 30), Vec::<String>::new());
    disk(&a, 0, true);
    assert_eq!(beats(&mut a, 30), [winner.sig.as_str()]);
    a.d.reopen_seat(0);
    beats(&mut a, 1);
    assert!(on_disk(a.seat(), &winner) && !on_disk(a.seat(), &loser), "after a restart");
}
