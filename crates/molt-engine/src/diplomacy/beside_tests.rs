// SPDX-License-Identifier: GPL-3.0-or-later

//! What is known of a partner beside its statements, and records a seat on
//! v0.2.1 cannot read.

use molt_core::check::file_text_id;
use molt_core::diplomacy::{Folder, Said, Statement};
use molt_core::ext_store::{
    beside_root, files_digest, sha256_hex, Book, DipRecord, ExtFile, ExtText, Inbound, MemberSecret, PartnerAbilities, PartnerLogo, EXT_FILES_CAP, LOGO_MIME, LOGO_NAME,
};
use molt_core::{Command, Reply};
use molt_storage::identity_sign;
use serde_json::{json, Value};

use super::book::{abilities, logo, Diplomacy, ABLE_AHEAD_SECS};
use super::contact_tests::Dao;
use super::drive_tests::runtime;
use super::review_tests::{hand, Ghost};
use crate::ext_store::shelf::{hash_of, Shelf};
use crate::ext_store::{NotPut, Verdict};
use crate::{Caller, State};

/// Every seat of `a` says that it reads records with files, or says it no more.
pub(super) fn declare(a: &mut Dao, yes: bool) {
    let now = a.d.now;
    let caps: Vec<String> = yes.then(|| EXT_FILES_CAP.to_string()).into_iter().collect();
    let names: Vec<String> = a.seat().roster();
    a.d.all(|st| {
        let me = st.member();
        for (n, at) in names.iter().filter(|n| **n != me).zip(1..) {
            st.cmd_net_mirror_decl(n, true, 0, now + at, caps.clone(), 0, "").expect("heard");
        }
    });
}

fn can(a: &Dao, seat: usize, p: &Ghost, card: u32, at: u64, names: &[&str]) -> DipRecord {
    let st = &a.d.seats[seat].0;
    let names = names.iter().map(|n| (*n).to_string()).collect();
    let mut r = PartnerAbilities { peer: p.peer.clone(), card, at: u32::try_from(at).expect("fits"), names, via: st.member(), sig: String::new() };
    r.sig = identity_sign(a.d.b.key(&st.member()), &r.signed_bytes(&st.republic_id()));
    DipRecord::Abilities(r)
}

fn image(a: &Dao, seat: usize, p: &Ghost, card: &Statement, sha256: &str) -> DipRecord {
    let st = &a.d.seats[seat].0;
    let file = ExtFile { name: ExtText(LOGO_NAME.into()), mime: ExtText(LOGO_MIME.into()), size: 900, sha256: sha256.into() };
    let mut r = PartnerLogo { peer: p.peer.clone(), card: card.digest(), file, via: st.member(), sig: String::new() };
    r.sig = identity_sign(a.d.b.key(&st.member()), &r.signed_bytes(&st.republic_id()));
    DipRecord::Logo(r)
}

/// The abilities of `peer` as seat `i` has them.
fn known(a: &Dao, i: usize, peer: &str) -> Option<(u32, u32, Vec<String>)> {
    let o = a.d.seats[i].0.dip.ext.open.as_ref().expect("open");
    abilities(o.shelf.root(&hash_of(&beside_root(peer)))?).map(|r| (r.card, r.at, r.names.clone()))
}

fn logo_of(a: &Dao, i: usize, peer: &str) -> Option<String> {
    let o = a.d.seats[i].0.dip.ext.open.as_ref().expect("open");
    logo(o.shelf.root(&hash_of(&beside_root(peer)))?).map(|r| r.file.sha256.clone())
}

fn judge(st: &mut State, rec: &DipRecord) -> Verdict {
    let now = st.presence_now();
    let mut o = st.dip.ext.open.take().expect("open");
    let said = <Diplomacy as crate::ext_store::Rules>::place(st, &mut o, rec, now, false);
    st.dip.ext.open = Some(o);
    said
}

/// The index as it lies on the disk of seat `i`.
fn index(a: &Dao, i: usize) -> molt_storage::ext_files::ExtIndex {
    let active = a.d.seats[i].0.active.as_ref().expect("open");
    active.handle.load_ext_blocking(Book::Diplomacy).expect("read").index.expect("written")
}

fn ids(body: &Value, list: &str) -> Vec<String> {
    body[list].as_array().into_iter().flatten().map(|r| r["id"].as_str().expect("id").to_string()).collect()
}

#[test]
fn a_partner_says_itself_which_of_its_abilities_are_newest() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    let now = a.d.now;
    let first = can(&a, 0, &p, 1, now, &[EXT_FILES_CAP]);
    assert_eq!(a.seat().ext_put::<Diplomacy>(vec![first.clone()]), Err(NotPut::FilesUnready), "a seat could not read it");
    declare(&mut a, true);
    a.seat().ext_put::<Diplomacy>(vec![first]).expect("taken");
    a.pass(30);
    let full = (1, u32::try_from(now).expect("fits"), vec![EXT_FILES_CAP.to_string()]);
    assert_eq!((0..3).map(|i| known(&a, i, &p.peer)).collect::<Vec<_>>(), vec![Some(full.clone()); 3], "one record, all seats");

    // whatever comes later but is older changes nothing
    let me = a.d.seats[1].0.member();
    let older = can(&a, 1, &p, 1, now - 1, &[]);
    hand(a.seat(), &me, &older);
    assert_eq!(known(&a, 0, &p.peer), Some(full.clone()));
    // a card nobody has, and a clock far ahead
    let next = can(&a, 1, &p, 2, now, &[]);
    assert_eq!(judge(a.seat(), &next), Verdict::Wait);
    let clock = a.seat().presence_now();
    let ahead = can(&a, 1, &p, 1, clock + ABLE_AHEAD_SECS + 1, &[]);
    assert_eq!(judge(a.seat(), &ahead), Verdict::No("time"));
    hand(a.seat(), &me, &ahead);
    assert_eq!(known(&a, 0, &p.peer), Some(full));
    // what it says next gets through
    let newer = can(&a, 1, &p, 1, now + 1, &[]);
    hand(a.seat(), &me, &newer);
    assert_eq!(known(&a, 0, &p.peer).map(|k| k.2), Some(Vec::new()));

    a.decide(json!({ "op": "separate", "peer": p.peer, "history": "keep" }));
    a.pass(300);
    assert_eq!((0..3).filter_map(|i| known(&a, i, &p.peer)).count(), 0, "it goes with the contact");
    assert_eq!(judge(a.seat(), &newer), Verdict::Wait, "and nobody brings it back");
}

#[test]
fn a_logo_stands_as_long_as_the_newest_card_names_it() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let (one, two) = (sha256_hex(b"one"), sha256_hex(b"two"));
    let with = |rev: u32, logo: Option<&String>, till: u64| {
        let s = p.card(rev, "P", till);
        let Said::Card(mut c) = s.said().clone() else { panic!("no card") };
        c.logo = logo.cloned();
        Statement::new(&p.pk, None, None, Said::Card(c)).expect("card")
    };
    let till = a.d.now + 300 * 86_400;
    let (c2, c3) = (with(2, Some(&one), till), with(3, Some(&two), till));
    let (l1, l2) = (image(&a, 1, &p, &c2, &one), image(&a, 1, &p, &c3, &two));
    assert_eq!(judge(a.seat(), &l1), Verdict::Wait, "no card names it");
    for (card, rec, sha) in [(&c2, &l1, &one), (&c3, &l2, &two)] {
        p.mail(a.seat(), card, None);
        a.pass(60);
        assert_eq!(logo_of(&a, 0, &p.peer), None, "the one before went with its card");
        assert_eq!(judge(a.seat(), rec), Verdict::Took);
        assert_eq!(logo_of(&a, 0, &p.peer).as_ref(), Some(sha));
    }
    assert_eq!(judge(a.seat(), &l1), Verdict::Wait);
    let o = a.seat().dip.ext.open.as_mut().expect("open");
    assert_eq!(o.shelf.root(&hash_of(&beside_root(&p.peer))).map(|e| e.group.clone()), Some(p.peer.clone()), "it takes the partner's room");
}

/// v0.2.1 starts an empty store at the first record it cannot read.
#[test]
fn records_an_older_build_cannot_read_lie_beside_the_others() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let now = a.d.now;
    let able = can(&a, 0, &p, 1, now, &[EXT_FILES_CAP]);
    a.seat().ext_put::<Diplomacy>(vec![able]).expect("taken");
    p.mail(a.seat(), &p.message(&"0a".repeat(32), "plain"), Some("plain"));
    // one with a file, as the listening seat stores it
    let file = ExtFile { name: ExtText("a.txt".into()), mime: ExtText("text/plain".into()), size: 5, sha256: sha256_hex(b"hello") };
    let content = molt_core::ext_store::content_digest(Some(&ExtText("see".into())), None, std::slice::from_ref(&file));
    let conn = molt_core::diplomacy::connection(&p.nonce, &p.ours);
    let said = Said::Message { id: "0b".repeat(32), reply_to: None, content: files_digest(&content, &[7; 32]) };
    let s = Statement::new(&p.pk, Some(&p.key), Some(&conn), said).expect("message");
    let stmt = hex::encode(s.to_bytes());
    let sig = identity_sign(&p.sk, &s.to_bytes());
    let mut i = Inbound::bare(stmt, sig);
    (i.text, i.files, i.key) = (Some(ExtText("see".into())), vec![file], Some(MemberSecret("07".repeat(32))));
    assert_eq!(judge(a.seat(), &DipRecord::Inbound(i)), Verdict::Wait, "no seat says it arrived");
    a.pass(60);

    let was = index(&a, 0);
    let mut body: Value = serde_json::from_slice(&was.body).expect("json");
    assert_eq!(ids(&body, "later"), [beside_root(&p.peer)]);
    assert!(!ids(&body, "roots").is_empty() && !ids(&body, "roots").contains(&beside_root(&p.peer)));
    let rid = a.seat().republic_id();
    type Store = Shelf<DipRecord, super::book::Life, super::book::End>;
    let all = Store::load(&rid, &was, &[]).expect("reads");
    let here = a.seat().dip.ext.open.as_ref().expect("open");
    assert_eq!((all.rows(), all.recount()), (here.shelf.rows(), here.shelf.recount()), "the same store");

    // back from the older build, whose index has no such list
    body.as_object_mut().expect("an object").remove("later");
    let less = molt_storage::ext_files::ExtIndex { body: serde_json::to_vec(&body).expect("json"), ..was };
    let less = Store::load(&rid, &less, &[]).expect("reads");
    assert_eq!(less.rows().len() + 1, all.rows().len(), "only that is gone");
}

/// A seat that never reads them asks for all a list names.
#[test]
fn old_records_are_named_once_a_day_while_a_seat_cannot_read_them() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let p = Ghost::new(&mut a, 1, "P");
    declare(&mut a, true);
    let rec = can(&a, 0, &p, 1, a.d.now, &[]);
    a.seat().ext_put::<Diplomacy>(vec![rec]).expect("taken");
    a.pass(60);
    let root = hash_of(&beside_root(&p.peer));
    let named = |a: &mut Dao, hours: u64| {
        a.d.all(|st| drop(st.dip.ext.sent.replace(Vec::new())));
        let mut n = Vec::new();
        for _ in 0..hours * 4 {
            a.d.now += 900;
            let now = a.d.now;
            let other = a.d.seats[1].0.member();
            let st = a.seat();
            crate::chain::membership_tests::heard(st, &other, now, now);
            st.dip_tick(now);
            (0..8).for_each(|_| st.ext_send(now));
            for f in st.dip.ext.sent.replace(Vec::new()).unwrap_or_default() {
                if let Ok(molt_net::ext_frames::ExtFrame::Summary(page)) = molt_net::ext_frames::ExtFrame::from_frame(&f) {
                    n.push(page.rows.iter().any(|(id, _)| *id == root));
                }
            }
        }
        n
    };
    assert!(named(&mut a, 30).iter().all(|n| *n), "every seat reads them");
    declare(&mut a, false);
    let n = named(&mut a, 48);
    let full = n.iter().filter(|n| **n).count();
    assert!(n.len() > 100 && (1..=3).contains(&full), "{full} of {}", n.len());
}

/// Two DAOs that told each other that their builds take files.
fn with_files() -> (Dao, Dao) {
    let (mut a, mut b) = super::contact_tests::connected();
    declare(&mut a, true);
    declare(&mut b, true);
    for _ in 0..3 {
        a.pass(20);
        b.pass(20);
        b.hear_aside(&mut a);
        a.hear_aside(&mut b);
    }
    (a, b)
}

/// Every seat of `d` gets the files among `all` that it misses, as from another
/// seat.
fn lend(d: &mut Dao, all: &[Vec<u8>]) {
    for (st, _) in &mut d.d.seats {
        let o = st.dip.ext.open.as_mut().expect("open");
        let book = o.files.as_mut().expect("files");
        for w in book.wanted() {
            let Some(b) = all.iter().find(|b| sha256_hex(b) == w.id.sha256) else { continue };
            let mut part = book.blobs.resume(&w.name, &w.id.sha256, w.id.size).expect("nobody writes it");
            for (i, piece) in (0..).zip(b.chunks(44_000)) {
                part.put(i, piece).expect("put");
            }
            part.finish().expect("whole");
            let roots = book.landed(&w.id, 1, true, 0);
            o.touched.extend(roots);
        }
    }
    d.pass(30);
}

/// The steps of a member's file, as its task asks for them.
fn attach(st: &mut State, ticket: u64, blob: molt_storage::ext_blobs::StagedBlob) {
    use crate::consulate::files::{Beside, Slot};
    let slot = Slot::default();
    slot.put(Beside::Whole(blob));
    st.beside = Some(slot.clone());
    st.cmd_net_external_file(Book::Diplomacy, ticket, false).expect("a place");
    let Some(Beside::Place(blob, scope)) = slot.take() else { panic!("no place") };
    blob.keep(&scope).expect("kept");
    st.cmd_net_external_file(Book::Diplomacy, ticket, true).expect("in");
}

/// Decided by `a`: a message with these files, all here at each of its seats.
fn send_files(a: &mut Dao, all: &[Vec<u8>]) -> String {
    let to = super::message_tests::peer(a);
    let mut files = Vec::new();
    for (i, b) in all.iter().enumerate() {
        let size = u64::try_from(b.len()).expect("fits");
        let (ticket, blobs) = a.seat().ext_file_begin::<Diplomacy>(&to, true, size).expect("room");
        let mut w = blobs.stage(size).expect("stage");
        w.push(b).expect("push");
        attach(a.seat(), ticket, w.finish().expect("whole"));
        let mime = if size < 10 { "text/plain" } else { "application/octet-stream" };
        files.push(ExtFile { name: ExtText(format!("{i}.bin")), mime: ExtText(mime.into()), size, sha256: sha256_hex(b) });
    }
    a.seat().dip_message_with(to, Some(ExtText("see".into())), None, files, None).expect("put up");
    let card = a.seat().proposals.values().find(|p| p.payload["op"] == "message").expect("a card").payload.clone();
    a.pass(10);
    lend(a, all);
    a.decide(card.clone());
    a.pass(120);
    card["id"].as_str().expect("id").to_string()
}

fn some_files() -> Vec<Vec<u8>> {
    let long = (0..500_000u32).map(|i| i.to_le_bytes()[usize::from(i % 7 == 0)]).collect();
    vec![long, b"short".to_vec()]
}

/// The first of these: pieces of a file.
fn is_pieces(p: &super::post::Parcel) -> bool {
    use molt_daokey::seal::Enclosure;
    p.envelopes.first().is_some_and(|e| matches!(Enclosure::decode(e), Ok(Enclosure::Pieces { .. })))
}

fn files_whole(d: &Dao) -> Vec<usize> {
    let of = |st: &State| st.dip.ext.open.as_ref().map_or(0, |o| crate::ext_store::files::whole_files(o));
    d.d.seats.iter().map(|(st, _)| of(st)).collect()
}

#[test]
fn a_message_with_files_is_acknowledged_by_who_holds_them() {
    use molt_core::diplomacy::MessageState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    let id = send_files(&mut a, &all);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Sending);
    b.hear(&mut a);
    let row = |d: &Dao| super::message_tests::rows_of(d, 0, Folder::Inbox).remove(0);
    let sizes: Vec<u64> = row(&b).files.iter().map(|f| f.size).collect();
    assert_eq!(sizes, [500_000, 5], "the letter is ahead of its files");
    b.pass(200);
    a.hear(&mut b);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Sending, "nobody signs for files it lacks");

    assert_eq!(a.aside.iter().filter(|p| is_pieces(p)).map(|p| p.envelopes.len()).collect::<Vec<_>>(), [3], "twelve pieces and one, seven at most in each");
    b.hear_aside(&mut a);
    let here = files_whole(&b);
    assert_eq!(here.iter().filter(|n| **n == 2).count(), 2, "at both listening seats: {here:?}");
    lend(&mut b, &all);
    b.pass(200);
    a.hear(&mut b);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Delivered);
    let files = row(&b).files;
    assert!(files.iter().all(|f| f.state == molt_core::ext_store::FileState::Here), "{files:?}");
}

#[test]
fn a_partner_is_asked_for_what_stays_away_and_sends_only_that() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    // the first enclosure comes, the others are lost
    let mut load = a.aside.remove(a.aside.iter().position(is_pieces).expect("sent"));
    load.envelopes.truncate(1);
    a.aside.clear();
    b.take_aside(&load);
    b.pass(300);
    assert!(!b.aside.iter().any(is_want), "not at once");
    b.pass(700);
    let asked = b.aside.iter().filter(|p| is_want(p)).count();
    assert!((1..=2).contains(&asked), "each listening seat for itself: {asked}");
    a.hear_aside(&mut b);
    let again: Vec<_> = a.aside.iter().filter(|p| is_pieces(p)).collect();
    assert_eq!(again.len(), 1, "one seat answers");
    assert_eq!(again[0].envelopes.len(), 2, "five pieces and one");
    // asked again and again it gives no more than so much a day
    let want = b_want(&b, &a);
    for _ in 0..40 {
        a.pass(600);
        a.take_aside(&want);
    }
    let sent = a.aside.iter().filter(|p| is_pieces(p)).count();
    assert!((3..=12).contains(&sent), "{sent}");
    b.hear_aside(&mut a);
    assert_eq!(files_whole(&b).iter().filter(|n| **n == 2).count(), 2);
}

fn is_want(p: &super::post::Parcel) -> bool {
    use molt_daokey::seal::Enclosure;
    p.envelopes.first().is_some_and(|e| matches!(Enclosure::decode(e), Ok(Enclosure::Want { .. })))
}

/// A question of `b` for the whole first file.
fn b_want(b: &Dao, a: &Dao) -> super::post::Parcel {
    use molt_daokey::seal::{Enclosure, Range};
    let o = b.d.seats[0].0.dip.ext.open.as_ref().expect("open");
    let root = *o.files.as_ref().expect("files").awaited().iter().next().expect("awaited");
    let like = a.d.seats[0].0.dip.ext.open.as_ref().expect("open");
    let nonce = a.d.seats[0].0.dip_mailboxes(like, a.d.now).into_values().next().expect("a mailbox").nonce;
    let e = Enclosure::Want { message: root, ranges: vec![Range { file: 0, first: 0, end: 12 }] };
    super::post::Parcel {
        peer: String::new(), relays: Vec::new(), nonce, inbox: molt_daokey::seal::InboxPublic::new(1, [4; 32]).expect("a key"),
        envelopes: vec![e.encode().expect("fits")], root: String::new(), k: 0,
    }
}

#[test]
fn a_partner_whose_build_takes_no_files_is_sent_none() {
    use molt_core::diplomacy::DiplomacyRefusal;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = super::contact_tests::connected();
    declare(&mut a, true);
    let try_it = |a: &mut Dao| {
        let to = super::message_tests::peer(a);
        let file = ExtFile { name: ExtText("a".into()), mime: ExtText("b/c".into()), size: 5, sha256: sha256_hex(b"short") };
        super::contact_tests::refusal(a.seat().dip_message_with(to, None, None, vec![file], None))
    };
    a.pass(20);
    b.pass(20);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::PartnerTakesNoFiles, "it said nothing");
    a.hear_aside(&mut b);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::PartnerTakesNoFiles, "it said no");
    declare(&mut b, true);
    b.pass(20);
    a.hear_aside(&mut b);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::FileMissing, "now only the file is missing");
    // what it said is old
    a.pass_by(31 * 86_400, 86_400, 2);
    assert_eq!(try_it(&mut a), DiplomacyRefusal::PartnerTakesNoFiles);
}

fn picture(edge: u32, format: image::ImageFormat) -> Vec<u8> {
    crate::image_fit::tests::noisy(edge, edge, format)
}

#[test]
fn a_logo_goes_with_the_card_and_comes_in_checked() {
    use base64::Engine as _;
    use super::beside::is_logo;
    let rt = runtime();
    let _guard = rt.enter();
    let good = picture(64, image::ImageFormat::Png);
    assert!(is_logo(&good) && is_logo(&picture(64, image::ImageFormat::Jpeg)));
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg'/>".to_vec();
    let wide = picture(300, image::ImageFormat::Png);
    assert!(wide.len() > 200_000);
    // few bytes that open to many
    let bomb = {
        let mut out = std::io::Cursor::new(Vec::new());
        image::GrayImage::new(6_000, 6_000).write_to(&mut out, image::ImageFormat::Png).expect("encodes");
        out.into_inner()
    };
    assert!(bomb.len() < 200_000);
    for bad in [&svg, &wide, &bomb, &good[..good.len() / 2].to_vec(), &Vec::new()] {
        assert!(!is_logo(bad), "{} bytes", bad.len());
    }

    let (mut a, mut b) = with_files();
    let show = |a: &mut Dao, bytes: &[u8]| {
        let id = a.next();
        let change = molt_core::ChainChange::Applied {
            proposal_id: id, surface: molt_core::Surface::Organization,
            payload: json!({ "op": "set_image", "value": "x.png", "bytes_b64": base64::engine::general_purpose::STANDARD.encode(bytes) }),
        };
        let signers = a.d.signers();
        let block = a.d.b.commit(change, &signers);
        a.d.all(|st| st.receive_block(block.clone()));
        a.d.all(crate::wallet_run::tests::finalize);
        a.pass(600);
    };
    show(&mut a, &wide);
    let say = |a: &mut Dao, desc: &str, logo: Option<bool>| {
        a.seat().cmd_diplomacy_profile("Ada".into(), desc.into(), logo).map(|_| {
            let put = a.seat().proposals.values().filter(|p| p.payload["op"] == "profile").max_by_key(|p| p.payload["rev"].as_u64()).expect("a card").payload.clone();
            a.decide(put.clone());
            put["logo"].clone()
        })
    };
    assert_eq!(say(&mut a, "", Some(true)).expect("put up"), json!(true));
    assert_eq!(say(&mut a, "bakes", None).expect("put up"), json!(true), "left as it is");
    assert!(say(&mut a, "bakes", Some(true)).is_err(), "no change");
    a.pass(600);
    assert_eq!(a.seat().dip_logo_hash(), None);
    assert!(a.seat().dip_logo_unfit());
    show(&mut a, &good);
    assert_eq!(a.seat().dip_logo_hash(), Some(sha256_hex(&good)));
    b.hear(&mut a);
    b.hear_aside(&mut a);
    let peer = super::message_tests::peer(&mut b);
    let held: Vec<_> = b.d.seats.iter().filter_map(|(st, _)| st.dip_logo_of(&peer)).collect();
    assert!(!held.is_empty() && held.iter().all(|l| *l == good), "{} seats", held.len());
}

/// More than a partner's share is kept as a message and never as files.
#[test]
fn a_partner_cannot_fill_the_disk() {
    use molt_core::diplomacy::MessageState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    b.d.all(|st| st.session.settings.external_files_bytes = 1_000_000);
    let id = send_files(&mut a, &some_files());
    b.hear(&mut a);
    b.hear_aside(&mut a);
    b.pass(1_500);
    assert_eq!(files_whole(&b), [0, 0, 0]);
    let files = super::message_tests::rows_of(&b, 0, Folder::Inbox).remove(0).files;
    assert!(files.iter().all(|f| f.state == molt_core::ext_store::FileState::NoRoom), "{files:?}");
    assert!(!b.aside.iter().any(is_want), "it would not fit either");
    a.hear(&mut b);
    assert_eq!(super::message_tests::state(&a, &id), MessageState::Sending);
}

/// Whoever sends other bytes under a file's key is not listened to for ever.
#[test]
fn pieces_of_another_file_are_given_up() {
    use base64::Engine as _;
    use molt_daokey::seal::Enclosure;
    use molt_net::file_plane::{ext_file_key, ext_files_key, seal_piece};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = [b"short".to_vec()];
    let id = send_files(&mut a, &all);
    b.hear(&mut a);
    let good = a.aside.remove(a.aside.iter().position(is_pieces).expect("sent"));
    let salt = super::book::content(a.seat().dip.ext.open.as_ref().expect("open").shelf.root(&hash_of(&id)).expect("held")).expect("its parts").salt.clone();
    let key = ext_file_key(&ext_files_key(&hash_of(&salt)), &hash_of(&sha256_hex(&all[0])));
    let Ok(Enclosure::Pieces { message, .. }) = Enclosure::decode(&good.envelopes[0]) else { panic!("pieces") };
    let with = |file: u8, sealed: Vec<Vec<u8>>| super::post::Parcel {
        peer: String::new(), relays: Vec::new(), nonce: good.nonce.clone(), inbox: good.inbox.clone(),
        envelopes: vec![Enclosure::Pieces { message, file, sealed }.encode().expect("fits")], root: String::new(), k: 0,
    };
    let sealed = |key: &[u8; 32], i: u32, of: u32, b: &[u8]| {
        base64::engine::general_purpose::STANDARD.decode(seal_piece(key, i, of, b).expect("seals")).expect("base64")
    };
    // no file there, no key, no such piece, another count, too long
    for bad in [
        with(1, vec![sealed(&key, 0, 1, b"short")]),
        with(0, vec![sealed(&[7; 32], 0, 1, b"short")]),
        with(0, vec![vec![9; 60]]),
        with(0, vec![sealed(&key, 1, 2, b"short")]),
        with(0, vec![sealed(&key, 0, 1, &[1; 40])]),
    ] {
        b.take_aside(&bad);
        b.pass(20);
    }
    assert_eq!(files_whole(&b), [0, 0, 0]);
    for _ in 0..3 {
        b.take_aside(&with(0, vec![sealed(&key, 0, 1, b"other")]));
        b.pass(20);
    }
    b.take_aside(&good);
    b.pass(1_500);
    assert_eq!(files_whole(&b), [0, 0, 0], "too often");
    assert!(!b.aside.iter().any(is_want), "nor asked again");
}

fn save(d: &mut Dao, caller: Caller, id: &str, sha256: &str, dest: &std::path::Path) -> Result<Vec<u8>, String> {
    let cmd = Command::ExternalFileSave {
        store: Book::Diplomacy,
        id: id.into(),
        version: None,
        sha256: sha256.into(),
        dest: Some(dest.to_string_lossy().into_owned()),
    };
    let st = d.seat();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    (st.deferred_reply, st.caller) = (Some(tx), caller);
    let r = st.handle(cmd);
    st.caller = Caller::Internal;
    let r = if st.deferred_reply.take().is_some() { r } else { rx.try_recv().expect("an answer") };
    let Reply::ExternalFileSaved { path, .. } = r.map_err(|e| e.to_string())? else { panic!("not saved") };
    Ok(std::fs::read(path).expect("written"))
}

/// Names go with the message; each file opens after its own check or release.
#[test]
fn a_partners_file_opens_after_its_message_and_itself() {
    use super::check_tests::{ask, judge, next, set_up};
    use molt_core::check::{CheckResult, CheckState};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let (tmp, all) = (tempfile::tempdir().expect("tmp"), some_files());
    let at = tmp.path().join("out");
    let sent = send_files(&mut a, &all);
    let sha = [sha256_hex(&all[0]), sha256_hex(&all[1])];
    assert_eq!(save(&mut a, Caller::Seat, &sent, &sha[1], &at).expect("our own"), all[1]);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    let row = |b: &mut Dao| {
        let q = Command::DiplomacyList { folder: Folder::Inbox, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 };
        let Reply::DiplomacyList(v) = ask(b, Caller::Seat, q).expect("a list") else { panic!("no list") };
        v.rows.into_iter().find(|r| !r.files.is_empty()).expect("listed")
    };
    let id = row(&mut b).id;
    assert!(row(&mut b).files.iter().all(|f| f.name.is_none() && f.mime.is_none()));
    let shut = "check: file not passed: the checker's OK or check_release";
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[1], &at).expect_err("unchecked"), shut);
    assert_eq!(save(&mut b, Caller::Window, &id, &sha[1], &at).expect("the member's"), all[1]);
    let mut said = Vec::new();
    while let Some(i) = next(&mut b) {
        if i.id != file_text_id(Book::Diplomacy, &sha[1]) {
            assert_eq!(save(&mut b, Caller::Seat, &id, &sha[1], &at).expect_err("not yet"), shut);
        }
        judge(&mut b, &i, CheckResult::Ok);
        said.extend(i.text.map(|t| t.0));
    }
    assert!(said.ends_with(&["see\n\nfiles:\n0.bin (application/octet-stream)\n1.bin (text/plain)".into(), "short".into()]), "{said:?}");
    let files = row(&mut b).files;
    assert_eq!(files.iter().map(|f| f.check).collect::<Vec<_>>(), [Some(CheckState::NotCheckable), Some(CheckState::Ok)]);
    assert_eq!(files[0].name.as_ref().expect("shown").0, "0.bin");
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[1], &at).expect("open"), all[1]);
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[0], &at).expect_err("nobody read it"), shut);
    let release = Command::CheckRelease { store: Book::Diplomacy, id: files[0].check_id.clone().expect("its name"), beside: None };
    ask(&mut b, Caller::Seat, release).expect("released");
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha[0], &at).expect("open"), all[0]);
}

/// What members wrote about a message goes with a file of it the checker
/// rejected, until that is released; one nobody can check closes nothing.
#[test]
fn a_rejected_file_closes_what_members_wrote_about_its_message() {
    use super::check_tests::{ask, body, discuss, judge, newest, next, patch, read_by_agents, set_up, AGENTS};
    use super::message_tests::{peer, put_up};
    use molt_core::check::{CheckResult, CheckState};
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    let name = file_text_id(Book::Diplomacy, &sha256_hex(&all[1]));
    let mut last = None;
    while let Some(i) = next(&mut b) {
        if i.id == name {
            last = Some(i);
            break;
        }
        judge(&mut b, &i, CheckResult::Ok);
    }
    let last = last.expect("the file");
    let listed = |b: &mut Dao, who, folder| {
        let q = Command::DiplomacyList { folder, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 };
        let Reply::DiplomacyList(v) = ask(b, who, q).expect("a list") else { panic!("no list") };
        v.rows
    };
    let id = listed(&mut b, Caller::Seat, Folder::Inbox).into_iter().find(|r| !r.files.is_empty()).expect("listed").id;
    let draft = put_up(&mut b, "of-the-draft", Some(&id))["id"].as_str().expect("id").to_string();
    let reply = newest(&mut b);
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to, 2_000).expect("put up");
    let limit = newest(&mut b);
    discuss(&mut b, 20, patch(reply), "of-the-reply");
    discuss(&mut b, 21, patch(limit), "of-the-limit");
    let seen = |b: &mut Dao| {
        let drafts = AGENTS.map(|who| body(ask(b, who, Command::DiplomacyRead { id: draft.clone() })).contains("of-the-draft"));
        assert!(drafts.iter().all(|d| *d == drafts[0]), "{drafts:?}");
        [drafts[0], read_by_agents(b, "of-the-reply"), read_by_agents(b, "of-the-limit")]
    };
    let own = |b: &mut Dao| listed(b, Caller::Seat, Folder::Inbox).into_iter().find(|r| r.id == id).expect("listed");
    assert_eq!(seen(&mut b), [true; 3], "one waits, one cannot be checked");
    judge(&mut b, &last, CheckResult::Rejected);
    assert_eq!(seen(&mut b), [false; 3]);
    let vote = b.seat().proposals[&reply].payload.clone();
    assert!(!b.seat().partner_vote_passed(&vote));
    let row = own(&mut b);
    assert!(!row.precheck.withheld && row.external.is_some_and(|e| e.text.is_some()), "its own words passed");
    assert_eq!(row.files[1].check, Some(CheckState::Rejected));
    ask(&mut b, Caller::Window, Command::CheckAgain { store: Book::Diplomacy, id: name.clone(), beside: None }).expect("again");
    assert_eq!(seen(&mut b), [false; 3], "until it passes");
    let i = next(&mut b).expect("it is out again");
    judge(&mut b, &i, CheckResult::Rejected);
    ask(&mut b, Caller::Seat, Command::CheckRelease { store: Book::Diplomacy, id: name, beside: None }).expect("released");
    assert_eq!(seen(&mut b), [true; 3]);
}

/// The partner's history is deleted with the file: what was said of it stays
/// closed.
#[test]
fn a_rejected_file_of_a_partner_that_went_stays_quoted() {
    use super::check_tests::{discuss, judge, newest, next, patch, read_by_agents, set_up};
    use super::message_tests::peer;
    use molt_core::check::CheckResult;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    let name = file_text_id(Book::Diplomacy, &sha256_hex(&all[1]));
    while let Some(i) = next(&mut b) {
        let word = if i.id == name { CheckResult::Rejected } else { CheckResult::Ok };
        judge(&mut b, &i, word);
    }
    let to = peer(&mut b);
    b.seat().cmd_diplomacy_limit(to.clone(), 2_000).expect("put up");
    let limit = newest(&mut b);
    discuss(&mut b, 21, patch(limit), "of-the-limit");
    assert!(!read_by_agents(&mut b, "of-the-limit"));
    b.decide(json!({ "op": "separate", "peer": to, "history": "delete" }));
    b.pass(600);
    b.seat().check_tick();
    b.pass(600);
    let held = b.seat().dip.ext.open.as_ref().map(|o| o.shelf.index().all_texts().count());
    assert_eq!(held, Some(0), "gone");
    assert!(!read_by_agents(&mut b, "of-the-limit"));
}

/// `b` got a message with a text file and another; the checker's items of it,
/// the file last.
fn received() -> (Dao, Vec<Vec<u8>>, molt_core::check::CheckItem, String) {
    use super::check_tests::{ask, judge, next, set_up};
    let (mut a, mut b) = with_files();
    let all = some_files();
    send_files(&mut a, &all);
    b.hear(&mut a);
    b.hear_aside(&mut a);
    lend(&mut b, &all);
    set_up(&mut b);
    super::message_tests::arm(&mut b, 0, &["external"]);
    let name = file_text_id(Book::Diplomacy, &sha256_hex(&all[1]));
    let file = loop {
        let i = next(&mut b).expect("the file comes");
        if i.id == name {
            break i;
        }
        judge(&mut b, &i, molt_core::check::CheckResult::Ok);
    };
    let q = Command::DiplomacyList { folder: Folder::Inbox, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 };
    let Reply::DiplomacyList(v) = ask(&mut b, Caller::Seat, q).expect("a list") else { panic!("no list") };
    let id = v.rows.into_iter().find(|r| !r.files.is_empty()).expect("listed").id;
    (b, all, file, id)
}

fn read(b: &mut Dao, id: &str) -> molt_core::diplomacy::MessageView {
    let Reply::DiplomacyMessage(m) = super::check_tests::ask(b, Caller::Seat, Command::DiplomacyRead { id: id.into() }).expect("read") else { panic!("none") };
    *m
}

/// The contact ended before the checker saw the file; what is kept of it can
/// still be opened.
#[test]
fn a_partners_file_whose_check_ended_is_released() {
    use molt_core::check::CheckState;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut b, all, file, id) = received();
    b.seat().check.reset_workspace();
    // it passed, the file did not
    let text = (Book::Diplomacy, hash_of(&id));
    b.seat().check.file.edit_text(&text, |t| {
        t.judged = Some(crate::check::kept::Judged { digest: String::new(), word: crate::check::kept::Word::Ok, at: 0 });
    });
    assert_eq!(read(&mut b, &id).files[1].check, Some(CheckState::Waiting));
    let to = super::message_tests::peer(&mut b);
    b.decide(json!({ "op": "separate", "peer": to, "history": "keep" }));
    b.pass(600);
    assert_eq!(read(&mut b, &id).files[1].check, Some(CheckState::NotChecked));
    let release = Command::CheckRelease { store: Book::Diplomacy, id: file.id, beside: None };
    super::check_tests::ask(&mut b, Caller::Seat, release).expect("released");
    assert_eq!(read(&mut b, &id).files[1].check, Some(CheckState::Released));
    let tmp = tempfile::tempdir().expect("tmp");
    assert_eq!(save(&mut b, Caller::Seat, &id, &sha256_hex(&all[1]), &tmp.path().join("out")).expect("open"), all[1]);
}

/// A message that was read is news again once a file of it opens, by OK or by
/// a release, until an agent looks at it.
#[test]
fn a_file_that_opens_later_wakes_for_a_message_already_read() {
    use super::check_tests::{ask, body, judge};
    use super::message_tests::woke;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut b, _, file, id) = received();
    let news = |b: &mut Dao| body(ask(b, Caller::Seat, Command::ReadActions)).contains(&id);
    b.pass(10);
    assert_eq!(woke(&mut b, 0), ["external"]);
    let other = read(&mut b, &id).files[0].check_id.clone().expect("its name");
    assert!(!news(&mut b) && woke(&mut b, 0).is_empty());
    judge(&mut b, &file, molt_core::check::CheckResult::Ok);
    b.pass(10);
    assert_eq!(woke(&mut b, 0), ["external"]);
    assert!(news(&mut b), "until it was read");
    ask(&mut b, Caller::Window, Command::DiplomacyRead { id: id.clone() }).expect("read");
    assert!(news(&mut b), "the member read it, no agent did");
    read(&mut b, &id);
    assert!(!news(&mut b));
    ask(&mut b, Caller::Window, Command::CheckRelease { store: Book::Diplomacy, id: other, beside: None }).expect("released");
    b.pass(10);
    assert_eq!(woke(&mut b, 0), ["external"], "one nobody could check");
    assert!(news(&mut b));
    read(&mut b, &id);
    b.pass(10);
    assert!(!news(&mut b) && woke(&mut b, 0).is_empty());
}
