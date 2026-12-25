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
