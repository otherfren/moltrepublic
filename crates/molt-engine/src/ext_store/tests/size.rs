//! What a full store costs. Run in release.

use molt_core::ext_store::Message;
use molt_storage::ext_files::INDEX_CAP;

use super::super::consulate::seats_cost;
use super::super::shelf::{json_len, len64};
use super::*;

impl World {
    /// a's store with requests until the index is full, each with an
    /// intake, a version and every seat's mark; and all tombstones.
    fn fill(&mut self, seats: &[&str]) {
        let now = self.now;
        let closed = Some(Closed { kind: ClosedKind::Discard, at: now });
        let (request, text) = (self.request("idempotency-key-of-a-client", &"t".repeat(2_000)), "answer ".repeat(100));
        let version = self.content(&request.id, "b", 1, &text);
        let intakes: Vec<ExtRecord> = seats.iter().map(|s| self.intake(&request.id, s, now, 0)).collect();
        let marks: Vec<ExtRecord> = seats.iter().map(|s| self.signed_mark(&request.id, s, 2, false, closed)).collect();
        let n = u64::try_from(seats.len()).expect("few");
        let shelf = &mut self.open("a").shelf;
        for i in 0..ROOTS_MAX {
            let at = usize::try_from(i % n).expect("few");
            let id = hex::encode(shelf_id(&char::from(b'a' + u8::try_from(i / 100 % 200).expect("few") / 10).to_string(), i));
            let mut r = request.clone();
            r.id = id.clone();
            let group = format!("{:016x}", i % 32);
            if shelf.open_root(ExtRecord::Request(r), seats[at], &group, seats.len(), false).is_err() {
                break;
            }
            let mut records = vec![intakes[at].clone(), ExtRecord::Content(version.clone())];
            records.extend(marks.iter().cloned());
            for mut rec in records {
                match &mut rec {
                    ExtRecord::Intake(x) => x.request = id.clone(),
                    ExtRecord::Content(x) => (x.request, x.by) = (id.clone(), seats[at].to_string()),
                    ExtRecord::Mark(x) => x.request = id.clone(),
                    _ => {}
                }
                let _full = shelf.put(rec, false);
            }
        }
        let ids: Vec<Hash> = (0..u64::try_from(TOMBS_MAX).expect("fits")).map(|i| shelf_id("t", i)).collect();
        for id in ids {
            let tomb = Tomb {
                id: hex::encode(id),
                owner: "b".to_string(),
                group: "k".repeat(16),
                retry: "r".repeat(64),
                kind: ClosedKind::Answer,
                closed_at: now,
                deleted_at: now,
            };
            let mut r = request.clone();
            r.id = hex::encode(id);
            shelf.open_root(ExtRecord::Request(r), "zz", "k", 3, false).ok();
            shelf.bury(&id, tomb);
        }
        drop(shelf.step().expect("serialises"));
        shelf.stepped(true);
    }
}

#[test]
#[ignore = "a measurement, in release"]
fn what_a_full_store_costs() {
    let seats = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
    let mut w = World::new(&seats);
    w.fill(&seats);
    let now = w.now;
    w.st("a").with_ext(|st, o: &mut Open| {
        println!("roots {} tombs {} {:?}", o.shelf.roots().count(), o.shelf.tombs().count(), o.shelf.total());
        o.shelf.touch();
        assert!(st.ext_write(o, now));
        let one = *o.shelf.roots().next().expect("a root").0;
        for _ in 0..3 {
            o.shelf.edit(&one, |l: &mut Life| l.since += 1);
            let t = std::time::Instant::now();
            st.ext_write_soon(o, now);
            println!("handed over {:?}", t.elapsed());
            assert!(o.writing.is_some());
            State::ext_written(o, true);
            assert!(!o.shelf.dirty());
            println!("durable {:?}", t.elapsed());
        }
        // everything changed at once
        let ids: Vec<Hash> = o.shelf.roots().map(|(id, _)| *id).collect();
        for id in &ids {
            o.shelf.edit(id, |l: &mut Life| l.since += 1);
        }
        let t = std::time::Instant::now();
        st.ext_write_soon(o, now);
        println!("handed over, all changed {:?}", t.elapsed());
        State::ext_written(o, true);
        println!("durable {:?}", t.elapsed());
        for n in 1..3 {
            o.swept_at = 0;
            let t = std::time::Instant::now();
            st.ext_sweep(o, now + n);
            println!("sweep {:?}", t.elapsed());
        }
    });
}

/// The write that is not waited for: records leave and the summary goes out
/// only once they are durable, and a failed step is owed again.
#[test]
fn a_store_writes_beside_the_beat() {
    let mut w = World::new(&ABC);
    let i = w.at("a");
    w.seats[i].slow_disk = true;
    let settle = |w: &mut World| {
        for _ in 0..40 {
            // what the writer has is on the disk, or failed
            State::ext_written(w.open("a"), true);
            w.run(1);
        }
    };
    let id = w.submit("b", "one", "text");
    w.run(2);
    assert!(w.open("a").writing.is_some() && w.mark("b", &id, "a").is_none(), "its mark waits for the disk");
    settle(&mut w);
    assert!(w.mark("b", &id, "a").is_some());
    // changed while a step is on its way
    let first = w.submit("a", "two", "text");
    w.st("a").with_ext(|st, o: &mut Open| {
        o.shelf.touch();
        st.ext_write_soon(o, 0);
    });
    assert!(w.open("a").writing.is_some());
    let second = w.submit("a", "three", "text");
    let o = w.open("a");
    assert!(o.writing.is_none() && !o.shelf.dirty(), "what is answered is durable");
    settle(&mut w);
    w.log.clear();
    w.now += SUMMARY_SECS;
    settle(&mut w);
    let of_a = w.log.iter().filter(|(from, f)| from == "a" && matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Summary(_)))).count();
    assert!(of_a >= 1, "its summary goes out");
    // the disk refuses one step
    let (store, aside) = (w.seats[i].dir.join("consulate"), w.seats[i].dir.join("aside"));
    std::fs::rename(&store, &aside).expect("moved");
    std::fs::write(&store, b"in the way").expect("blocked");
    let third = w.submit("b", "four", "text");
    settle(&mut w);
    assert!(w.open("a").write_failed && w.mark("b", &third, "a").is_none());
    let hash = w.open("a").shelf.root(&hash_of(&third)).and_then(|e| e.records().next()).expect("the request").hash;
    let st = &w.seats[i].st;
    assert!(st.ext_bytes(st.ext.open.as_ref().expect("open"), &hash).is_some(), "still in memory");
    std::fs::remove_file(&store).expect("out of the way");
    std::fs::rename(&aside, &store).expect("back");
    settle(&mut w);
    assert!(w.mark("b", &third, "a").is_some());
    w.restart("a");
    w.run(2);
    for id in [id, first, second, third] {
        assert!(w.life("a", &id).is_some());
    }
    assert!(w.st("a").ext_synced());
}

/// The index file a step writes, but for a fixed head.
fn written(shelf: &mut Store) -> u64 {
    shelf.touch();
    let step = shelf.step().expect("serialises").build();
    shelf.stepped(true);
    len64(step.index.body.len()) + 32 * len64(step.index.records.len())
}

fn hexes(n: u64) -> String {
    format!("{n:064x}")
}

/// Opens a request or a message with all it can come to hold, everything at its
/// longest. What the root has not paid for may find no room.
pub(super) fn laden(shelf: &mut Store, n: u64, payer: &str, seats: &[String], versions: u64) -> Result<(), &'static str> {
    let message = n % 5 == 4;
    let (id, sig, key, at) = (hexes(n), "f".repeat(128), "f".repeat(16), 9_999_999_999);
    let small = seats_cost(message, seats.len(), seats.iter().map(json_len).max().expect("a seat"));
    let (salt, text) = (hexes(0), Some(ExtText("\"".repeat(200))));
    let copy = |by: &str| {
        ExtRecord::Message(Message {
            id: id.clone(), key: key.clone(), epoch: u32::MAX, about: Some(hexes(1)), salt: salt.clone(), text: text.clone(), json: None,
            files: vec![], by: by.into(), at, sig: sig.clone(),
        })
    };
    let root = if message {
        copy(payer)
    } else {
        ExtRecord::Request(Request {
            id: id.clone(), key: key.clone(), gen: u32::MAX, idem: ExtText("\"".repeat(128)), about: Some(hexes(1)), salt: salt.clone(),
            text: text.clone(), json: None, files: vec![], key_sig: sig.clone(),
        })
    };
    let root = shelf.open_paid(root, payer, &key, small, false)?;
    let released: Vec<String> = if message { vec![id.clone()] } else { (0..versions).map(hexes).collect() };
    let mut held = Vec::new();
    let mut charged = Vec::new();
    for (i, by) in seats.iter().enumerate() {
        if message {
            charged.push(copy(by));
        } else {
            held.push(ExtRecord::Intake(Intake { request: id.clone(), via: by.clone(), at, epoch: u32::MAX, sig: sig.clone() }));
        }
        let closed = Some(Closed { kind: ClosedKind::Withdrawn, at });
        let mut mark = Mark {
            request: id.clone(), by: by.clone(), n: u64::MAX, stored: false, ack: false, closed, released: released.iter().take(1).cloned().collect(), sig: sig.clone(),
        };
        held.push(ExtRecord::Mark(mark.clone()));
        mark.released.clone_from(&released);
        charged.push(ExtRecord::Mark(mark));
        if i == 0 && !message {
            charged.push(ExtRecord::Cancel(Cancel { request: id.clone(), key: key.clone(), gen: u32::MAX, key_sig: sig.clone(), via: by.clone(), at, sig: sig.clone() }));
        }
    }
    let mut put_up = Vec::new();
    for (i, version) in released.iter().enumerate() {
        let by = seats[i % seats.len()].clone();
        if !message {
            let c = Content {
                version: version.clone(), request: id.clone(), role: Role::Approach, salt: salt.clone(), text: text.clone(), json: None, files: vec![],
                by: by.clone(), at, sig: sig.clone(),
            };
            if shelf.put(ExtRecord::Content(c), false).is_err() {
                continue;
            }
            put_up.push(version.clone());
        }
        charged.push(ExtRecord::Confirm(Confirm {
            target: id.clone(), version: if message { String::new() } else { version.clone() }, key: key.clone(), gen: u32::MAX, key_sig: sig.clone(),
            via: by, at, sig: sig.clone(),
        }));
    }
    for rec in held {
        shelf.put(rec, false).expect("its root has paid for it");
    }
    for rec in charged {
        let _full = shelf.put(rec, false);
    }
    shelf.edit(&root, |l| *l = Life::longest(if message { released } else { put_up }));
    shelf.set_inert(&root, |r, _| matches!(r, ExtRecord::Intake(_) | ExtRecord::Message(_) | ExtRecord::Content(_)));
    Ok(())
}

pub(super) fn seats_of(n: usize, letter: &str) -> Vec<String> {
    (0..n).map(|i| format!("{i:02}{}", letter.repeat(62))).collect()
}

/// What the store counts for a root covers what it writes of it.
#[test]
fn a_request_counts_all_it_writes() {
    for (n, seats, versions) in [(0, 1, 0), (0, 3, 1), (0, 3, 3), (0, 3, 64), (0, 40, 1), (4, 1, 1), (4, 3, 1), (4, 40, 1)] {
        for letter in ["n", "ü", "\""] {
            let mut shelf = Store::new("r");
            let empty = written(&mut shelf);
            laden(&mut shelf, n, &letter.repeat(64), &seats_of(seats, letter), versions).expect("room");
            let (counts, writes) = (shelf.total().index, written(&mut shelf) - empty);
            assert!(writes <= counts, "{n} {seats} {versions} {letter}: writes {writes}, counts {counts}");
        }
    }
}

/// A store filled to its bound, with all tombstones and everything at its
/// longest, can still be written.
#[test]
fn a_full_store_can_be_written() {
    full_and_written(&[3, 40]);
}

#[test]
#[ignore = "slow, the sizes between"]
fn a_full_store_can_be_written_at_other_sizes() {
    full_and_written(&[5, 10]);
}

fn full_and_written(sizes: &[usize]) {
    for &seats in sizes {
        let mut w = World::new(&ABC);
        let names = seats_of(seats, "\"");
        let now = w.now;
        let shelf = &mut w.open("a").shelf;
        let payer = |n: u64| format!("{:03}{}", n % 300, "\"".repeat(61));
        for n in 0..len64(TOMBS_MAX) {
            let id = hexes((1 << 40) + n);
            let r = Request {
                id: id.clone(), key: String::new(), gen: 1, idem: ExtText("i".into()), about: None, salt: String::new(), text: None, json: None,
                files: vec![], key_sig: String::new(),
            };
            let root = shelf.open_paid(ExtRecord::Request(r), "t", "k", 0, false).expect("room");
            let tomb = Tomb {
                id, owner: payer(n), group: "f".repeat(16), retry: hexes(n), kind: ClosedKind::Withdrawn, closed_at: now, deleted_at: now,
            };
            shelf.bury(&root, tomb);
        }
        let (mut n, mut refused) = (0, 0);
        while refused < 300 {
            refused = if laden(shelf, n, &payer(n), &names, [1, 1, 0, 3][usize::try_from(n % 4).expect("small")]).is_ok() { 0 } else { refused + 1 };
            n += 1;
        }
        shelf.meta.given_up = (0..1_024).map(hexes).collect();
        shelf.meta.unheard = names.iter().cloned().collect();
        shelf.meta.signed = (0..ROOTS_MAX).map(|n| (hexes(n), u64::MAX)).collect();
        let (roots, counts) = (shelf.roots().count(), shelf.total().index);
        assert!(counts <= INDEX_MAX && counts > INDEX_MAX / 100 * 98, "{counts}");
        assert_eq!(shelf.tombs().count(), TOMBS_MAX);
        let writes = written(shelf);
        println!("seats {seats}: roots {roots} counts {counts} writes {writes} of {INDEX_CAP}");
        assert!(writes + 1_024 <= INDEX_CAP, "seats {seats}: {writes}");
        let st = w.st("a");
        assert!(st.with_ext(|st, o: &mut Open| {
            o.shelf.touch();
            st.ext_write(o, now)
        }).expect("open"));
    }
}

/// An index that is refused leaves the last one standing. Until what fills it
/// has aged out, nobody hears that this seat stored anything since.
#[test]
fn a_refused_index_is_answered_to_nobody() {
    let mut w = World::new(&ABC);
    let old = w.submit("b", "old", "text");
    w.run(5);
    let cancel = w.cancel(&old, "b");
    w.st("b").ext_put_local(vec![cancel]).expect("taken in");
    w.run(5);
    assert!(w.closed("a", &old).is_some());
    let i = w.at("a");
    let file = w.seats[i].dir.join("consulate/index.state");
    let before = std::fs::read(&file).expect("an index");
    let huge = usize::try_from(INDEX_CAP).expect("fits");
    w.open("a").shelf.edit(&hash_of(&old), |l| l.waited = Some(super::super::consulate::Waited { block: "f".repeat(huge), secs: 0 }));
    let id = w.submit("b", "new", "text");
    let new = [ExtRecord::Request(w.request("new", "text")), w.intake(&id, "b", w.now, 0)];
    w.send("b", "a", &new);
    w.run(5);
    assert!(w.open("a").write_failed && w.life("a", &id).is_some(), "here, and not on the disk");
    let asked = want_frame(BOOK, &BTreeSet::from([hash_of(&id)]), &BTreeSet::new()).expect("fits");
    w.st("a").cmd_net_ext_frame("b", &asked).expect("acks");
    w.log.clear();
    w.run(30);
    assert_eq!(w.mark("b", &id, "a"), None, "it does not say that it stored it");
    assert_eq!(w.frames_of("a").0, 0);
    let now = w.now;
    assert!(!w.st("a").ext_ready_for_client(now), "no client is answered");
    let third = w.request("third", "text");
    let mine = w.intake(&third.id, "a", now, 0);
    assert_eq!(w.st("a").ext_put_local(vec![ExtRecord::Request(third), mine]), Err(Why::NotWritten));
    assert!(std::fs::read(&file).expect("an index") == before, "the older one stands");
    w.skip(RETENTION + 60);
    w.run(60);
    assert!(w.life("a", &old).is_none() && !w.open("a").write_failed);
    assert!(w.mark("b", &id, "a").is_some(), "now it is stored");
    let now = w.now;
    assert!(w.st("a").ext_ready_for_client(now));
    w.restart("a");
    w.run(2);
    assert!(w.life("a", &id).is_some());
}

/// What fits, and what it counts for: v0.2.0's numbers, taken on its code. A
/// seat that counts otherwise refuses what the others hold.
#[test]
fn as_many_requests_and_messages_fit_as_in_v0_2_0() {
    let seats = seats_of(3, "n");
    let mut got = Vec::new();
    // `laden` makes every fifth a message
    for kind in [0, 4] {
        let mut w = World::new(&ABC);
        let shelf = &mut w.open("a").shelf;
        let mut fits = Vec::new();
        for (at, payer) in (0u64..).zip(["a", "b", "c"]) {
            let most = (0..).find(|i| laden(shelf, (at * 1_000_000 + i) * 5 + kind, payer, &seats, 1) == Err("index"));
            fits.push(most.expect("a limit"));
        }
        let all = shelf.total();
        got.push((fits, all.roots, all.disk, all.index));
    }
    let frozen = [(vec![2_182, 946, 473], 3_601, 6_612_489, 22_902_006), (vec![2_587, 921, 460], 3_968, 12_730_004, 23_694_532)];
    assert_eq!(got, frozen);
}

#[test]
fn a_small_index_keeps_its_summary_back_without_blocking_status() {
    let mut w = World::cold(&ABC);
    let st = w.st("a");
    st.ext_open_store::<Consulate>();
    let handle = st.active.as_ref().expect("active").handle.clone();
    let sent = crate::tests::support::while_writer_held(&handle, || {
        let sent = st.with_ext(|st, o: &mut Open| {
            o.summary_due = 0;
            st.ext_next_summary(o, T0)
        }).expect("open");
        assert!(matches!(st.handle(molt_core::Command::Status), Ok(Reply::Status(_))));
        sent
    });
    assert!(!sent);
    st.with_ext(|st, o: &mut Open| {
        assert!(o.tx.is_empty() && o.summary_step.is_some());
        State::ext_written(o, true);
        assert!(st.ext_next_summary(o, T0 + 1));
    }).expect("open");
}
