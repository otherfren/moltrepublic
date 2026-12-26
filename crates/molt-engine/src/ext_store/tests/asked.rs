// SPDX-License-Identifier: GPL-3.0-or-later

//! What counts as asked. Seat `a` is alone; the lists of `b` and `c` are made
//! up, and nobody gives what they name.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

use super::*;

fn is_want(f: &[u8]) -> bool {
    matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Want(_)))
}

fn alone() -> World {
    let mut w = World::new(&ABC);
    w.up("b", false);
    w.up("c", false);
    w
}

impl World {
    /// `secs` in which both list `rows` every five minutes.
    fn listing(&mut self, secs: u64, rows: usize) {
        let rows: BTreeMap<Hash, RowDigest> = (0..rows).map(|n| (hash_of(&format!("{n:064x}")), [1; 16])).collect();
        for s in 0..secs {
            if s % 300 == 0 {
                let frames = summary_frames(BOOK, self.now, &rows).expect("fits");
                for (from, f) in ["b", "c"].iter().flat_map(|from| frames.iter().map(move |f| (from, f))) {
                    self.st("a").cmd_net_ext_frame(from, f).expect("acks");
                }
            }
            self.run(1);
        }
    }

    fn compared(&mut self) -> Option<bool> {
        let st = self.st("a");
        st.ext_compared(st.ext.open.as_ref().expect("open"))
    }
}

/// The frames went with the old transport, and the new one counts from zero.
#[test]
fn a_question_that_went_with_its_transport_was_not_asked() {
    let mut w = alone();
    w.st("a").ext.fate = Some(|f| if is_want(f) { Fate::Dropped } else { Fate::Taken });
    w.listing(4 * 3_600, 3);
    assert_eq!(w.compared(), Some(false));
    w.st("a").ext.fate = None;
    w.listing(4 * 3_600, 3);
    assert_eq!(w.compared(), Some(true), "it ends once it was asked");
}

#[test]
fn a_first_catch_up_waits_for_a_relay_that_takes_its_questions() {
    let mut w = alone();
    w.lose_store("a");
    w.st("a").ext.fate = Some(|f| if is_want(f) { Fate::Refused } else { Fate::Taken });
    w.listing(4 * 3_600, 3);
    assert!(!w.st("a").ext_synced());
    w.st("a").ext.fate = None;
    w.listing(1_800, 3);
    assert!(w.st("a").ext_synced());
}

/// Whatever else the relays refuse, what they took was asked.
#[test]
fn a_failed_frame_voids_no_other_question() {
    let mut w = alone();
    w.st("a").ext.fate = Some(|f| if is_want(f) { Fate::Taken } else { Fate::Refused });
    w.listing(4 * 3_600, 3);
    assert_eq!(w.compared(), Some(true));

    // of two questions one never gets out
    let mut w = alone();
    let row = |n: usize| hash_of(&format!("{n:064x}"));
    let first = (0..40).map(row).min().expect("some");
    assert_eq!(first, FIRST, "the first question has it");
    w.st("a").ext.fate = Some(|f| match ExtFrame::from_frame(f) {
        Ok(ExtFrame::Want(w)) if w.ids.contains(&FIRST) => Fate::Refused,
        _ => Fate::Taken,
    });
    w.listing(6 * 3_600, 40);
    assert_eq!(w.compared(), Some(false));
    for from in ["b", "c"] {
        let asks = w.open("a").sync.asks(from);
        assert_eq!((asks.len(), asks[&FIRST]), (40, 0));
        // the lost question takes 32 at most along
        assert!(asks.values().filter(|n| **n >= 6).count() >= 8, "{from}: {asks:?}");
    }
    w.st("a").ext.fate = None;
    w.listing(4 * 3_600, 40);
    assert_eq!(w.compared(), Some(true));
}

const FIRST: Hash = [0; 32];

#[test]
fn a_question_asked_while_the_disk_takes_nothing_was_not_asked() {
    let mut w = alone();
    let i = w.at("a");
    let tmp = w.seats[i].dir.join("tmp");
    let disk = |mode| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).expect("mode");
    disk(0o500);
    // the next summary's number finds no disk
    w.listing(1_000, 0);
    assert!(w.open("a").write_failed);
    w.listing(4 * 3_600, 3);
    disk(0o700);
    w.run(5);
    assert!(!w.open("a").write_failed);
    assert_eq!(w.compared(), Some(false));
    w.listing(4 * 3_600, 3);
    assert_eq!(w.compared(), Some(true));
}

impl World {
    /// The next write finds no disk for `secs`.
    fn without_disk(&mut self, secs: u64, during: impl FnOnce(&mut Self)) {
        let i = self.at("a");
        let tmp = self.seats[i].dir.join("tmp");
        let disk = |mode| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).expect("mode");
        disk(0o500);
        self.open("a").shelf.touch();
        self.run(3);
        assert!(self.open("a").write_failed);
        during(self);
        self.run(secs);
        disk(0o700);
        self.run(5);
        assert!(!self.open("a").write_failed);
    }
}

/// Its answer may have come in between.
#[test]
fn a_question_under_way_as_the_disk_fails_was_not_asked() {
    let mut w = alone();
    w.st("a").ext.fate = Some(|f| if is_want(f) { Fate::Later } else { Fate::Taken });
    let mut heard = 0;
    for _ in 0..60 {
        w.listing(60, 3);
        let later = std::mem::take(&mut w.st("a").ext.later);
        w.without_disk(5, |_| {});
        for taken in later {
            heard += 1;
            let _ = taken.send(());
        }
        w.run(2);
        for from in ["b", "c"] {
            assert!(w.open("a").sync.asks(from).values().all(|n| *n == 0), "after {heard}");
        }
    }
    assert!(heard > 6, "{heard}");
    assert_eq!(w.compared(), Some(false));
    w.st("a").ext.fate = None;
    // no question is without word for good
    w.st("a").ext.later.clear();
    w.listing(4 * 3_600, 3);
    assert_eq!(w.compared(), Some(true));
}

/// It was made before, and had to wait for room.
#[test]
fn a_question_made_before_the_disk_failed_does_not_go_out() {
    let mut w = alone();
    w.st("a").ext.fate = Some(|f| if is_want(f) { Fate::Busy } else { Fate::Taken });
    w.listing(30, 3);
    assert!(w.open("a").question.is_some());
    w.without_disk(30, |w| {
        w.st("a").ext.fate = None;
        w.log.clear();
        w.run(30);
        assert_eq!(w.wants_of("a"), 0);
    });
    w.listing(60, 3);
    assert!(w.wants_of("a") > 0);
}

/// `a`'s clock runs a month ahead for a minute, then it is set right.
#[test]
fn a_clock_set_back_stops_no_questions() {
    let mut w = alone();
    let rows: BTreeMap<Hash, RowDigest> = (0..200).map(|n| (hash_of(&format!("{n:064x}")), [1; 16])).collect();
    let mut ended = None;
    for s in 0..6 * 3_600_u64 {
        w.now += 1;
        let (now, wrong) = (w.now, (60..120).contains(&s));
        let shown = if wrong { now + 30 * 86_400 } else { now };
        if s % 300 == 0 {
            for from in ["b", "c"] {
                for f in summary_frames(BOOK, now, &rows).expect("fits") {
                    w.st("a").cmd_net_ext_frame(from, &f).expect("acks");
                }
            }
        }
        let st = w.st("a");
        (st.presence.clock_override, st.ext.mono) = (Some(shown), Some(now));
        for from in ["b", "c"] {
            heard(st, from, shown, shown);
        }
        st.ext_tick(shown);
        st.ext_send(shown);
        st.ext.sent = Some(Vec::new());
        if s > 120 && w.compared() == Some(true) {
            ended = Some(s);
            break;
        }
    }
    assert!(ended.is_some(), "never");
}

/// Two of three write on, and every third frame to `a` is lost.
#[test]
fn a_store_catches_up_while_others_write() {
    let mut w = World::new(&ABC);
    w.commit(json!({ "op": "settings", "rev": 1, "retention_secs": 259_200,
        "limits": { "open": 100, "bytes": 1_024, "per_min": 5, "per_hour": 50, "polls_per_min": 60 } }));
    for n in 0..5 {
        w.submit("b", &format!("before {n}"), "text");
    }
    w.run(60);
    w.lose_store("a");
    let (mut n, mut ended) = (0_u32, None);
    for s in 0..9_000 {
        if s % 100 == 0 {
            w.submit(if s % 200 == 0 { "b" } else { "c" }, &format!("on {s}"), "text");
        }
        w.beat_with(|_, to, _| {
            n += 1;
            to != "a" || n % 3 != 0
        });
        if w.st("a").ext_synced() {
            ended = Some(s);
            break;
        }
    }
    assert!(ended.is_some(), "never");
    let held = w.open("a").shelf.roots().count();
    assert!(held >= 5, "{held}");
}
