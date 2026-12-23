//! What a full store costs. Run in release.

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
    w.open("a").wait_below = 0;
    let settle = |w: &mut World| {
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(5));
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
    let i = w.at("a");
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
