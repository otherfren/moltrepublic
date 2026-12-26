// SPDX-License-Identifier: GPL-3.0-or-later

//! A message with files between the seats of one DAO.

use molt_core::chain::CONSULATE_FEATURE;
use molt_core::diplomacy::{DiplomacyRefusal, Folder, DIPLOMACY_FEATURE};
use molt_core::ext_store::{sha256_hex, DipContent, DipRecord, ExtFile, ExtText, FileState, EXT_FILES_CAP};
use molt_storage::identity_sign;
use serde_json::json;

use super::book::Diplomacy;
use super::contact_tests::Dao;
use super::drive_tests::{runtime, Desk};
use super::review_tests::{hand, rows, Ghost};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::consulate::Consulate;
use crate::ext_store::NotPut;

/// A seat votes on a message, sends it and signs for it only with its files.
#[test]
fn a_message_waits_for_its_files_at_every_seat() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let (rid, now) = (a.seat().republic_id(), a.d.now);
    let b = b"a price list";
    let size = u64::try_from(b.len()).expect("fits");
    let file = ExtFile { name: ExtText("list.txt".into()), mime: ExtText("text/plain".into()), size, sha256: sha256_hex(b) };
    let mut c = DipContent {
        id: "ee".repeat(32), peer: p.peer.clone(), reply_to: None, salt: "11".repeat(32), text: Some(ExtText("Hello".into())), json: None,
        files: vec![file], by: a.seat().member(), at: now, sig: String::new(),
    };
    let me = c.by.clone();
    c.sig = identity_sign(a.d.b.key(&me), &c.signed_bytes(&rid));
    let rec = DipRecord::Content(c.clone());
    assert_eq!(a.seat().ext_put::<Diplomacy>(vec![rec.clone()]), Err(NotPut::FilesUnready));
    let names: Vec<String> = a.seat().roster();
    for (n, at) in names.iter().filter(|n| **n != me).zip(1..) {
        a.seat().cmd_net_mirror_decl(n, true, 0, now + at, vec![EXT_FILES_CAP.into()], 0, "").expect("heard");
    }
    assert_eq!(a.seat().ext_put::<Diplomacy>(vec![rec.clone()]), Err(NotPut::FileMissing));
    let (ticket, blobs) = a.seat().ext_file_begin::<Diplomacy>(&p.peer, true, size).expect("room");
    let mut w = blobs.stage(size).expect("stage");
    w.push(b).expect("push");
    let blob = w.finish().expect("whole");
    a.seat().ext_file_staged::<Diplomacy>(ticket, Some(blob)).expect("in");
    a.seat().ext_put::<Diplomacy>(vec![rec.clone()]).expect("taken");
    hand(&mut a.d.seats[1].0, &me, &rec);
    a.pass(3);

    let vote = json!({ "op": "message", "id": c.id, "peer": p.peer, "reply_to": null, "version": c.derived_version(&rid), "epoch": 0 });
    assert_eq!(a.seat().dip_text_missing(&vote), None);
    let other = &mut a.d.seats[1].0;
    assert_eq!(other.dip_text_missing(&vote), Some(DiplomacyRefusal::FilesAwaited));
    let states = |st: &mut crate::State| {
        let Ok(molt_core::Reply::DiplomacyMessage(m)) = st.cmd_diplomacy_read(&"ee".repeat(32)) else { panic!("no message") };
        m.files.iter().map(|f| (f.state, f.held)).collect::<Vec<_>>()
    };
    other.propose_payload(molt_core::Surface::Diplomacy, vote.clone()).ok();
    assert!(rows(other, Folder::Outbox).iter().all(|r| r.files.iter().all(|f| f.state != FileState::Here)));

    let book = other.dip.ext.open.as_mut().expect("open").files.as_mut().expect("files");
    let want = book.wanted().remove(0);
    let mut part = book.blobs.resume(&want.name, &want.id.sha256, size).expect("begin");
    part.put(0, b).expect("put");
    part.finish().expect("whole");
    assert_eq!(book.landed(&want.id, 1, true, 0).into_iter().collect::<Vec<_>>(), [hash_of(&c.id)]);
    assert_eq!(other.dip_text_missing(&vote), None);
    a.seat().propose_payload(molt_core::Surface::Diplomacy, vote).expect("put up");
    assert_eq!(states(a.seat()), [(FileState::Here, size)]);
}

/// The room is the seat's, not each store's.
#[test]
fn both_stores_share_the_room() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::of(Desk::of(&["a", "b", "c"], 2, &[DIPLOMACY_FEATURE, CONSULATE_FEATURE]), "Ada");
    let (now, me) = (a.d.now, a.seat().member());
    a.pass(3);
    a.seat().ext_tick(now + 3);
    let st = a.seat();
    for (n, at) in st.roster().iter().filter(|n| **n != me).zip(1..) {
        st.cmd_net_mirror_decl(n, true, 0, now + at, vec![EXT_FILES_CAP.into()], 0, "").expect("heard");
    }
    st.session.settings.external_files_bytes = 100_000;
    for (group, size) in [("p", 20_000), ("q", 20_000), ("r", 20_000), ("s", 15_000)] {
        st.ext_file_begin::<Diplomacy>(group, true, size).expect("room");
    }
    assert_eq!(st.ext_file_begin::<Consulate>("k", false, 15_001).err(), Some(NotPut::Full("files")));
    st.ext_file_begin::<Consulate>("k", false, 15_000).expect("the rest");
}
