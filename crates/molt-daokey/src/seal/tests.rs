// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeSet;

use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha20Rng;

use super::*;

const TAG: [u8; 32] = [7; 32];
const NOW: u64 = 1_800_000_000;

fn rng(seed: u8) -> ChaCha20Rng {
    ChaCha20Rng::from_seed([seed; 32])
}

fn inbox(epoch: u32) -> InboxSecret {
    InboxSecret::new(epoch, &[u8::try_from(epoch).expect("small") + 1; 32])
}

fn bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).expect("small")).collect()
}

fn sealed(envelope: &[u8]) -> Vec<Vec<u8>> {
    seal(inbox(1).public(), &TAG, envelope, &mut rng(1)).expect("seal")
}

fn parts(envelope: &[u8]) -> Vec<Part> {
    sealed(envelope).iter().map(|e| open(&[inbox(1)], &TAG, e).expect("open")).collect()
}

/// Seals any plaintext at all.
fn event_of(plain: &[u8]) -> Vec<u8> {
    let to = inbox(1);
    let ct = seal_raw(to.public().key(), &to.public().info(), &TAG, plain, &Zeroizing::new([5; 32])).expect("seal");
    [&[VERSION], ct.as_slice()].concat()
}

#[test]
fn every_event_fits_64_kib() {
    for e in sealed(&bytes(MAX_ENVELOPE)) {
        // base64, and 512 bytes for the event's own JSON
        assert!(e.len().div_ceil(3) * 4 + 512 < 60 * 1024, "{}", e.len());
    }
}

#[test]
fn sizes_fall_into_three_buckets() {
    let small = PLAIN_LEN[0] - PART_HEAD;
    let middle = PLAIN_LEN[1] - PART_HEAD;
    for (len, count, size) in [
        (1, 1, 0),
        (small, 1, 0),
        (small + 1, 1, 1),
        (middle, 1, 1),
        (middle + 1, 1, 2),
        (PART_MAX, 1, 2),
        (PART_MAX + 1, 2, 2),
        (MAX_ENVELOPE, 8, 2),
    ] {
        let e = bytes(len);
        let events = sealed(&e);
        assert_eq!(events.len(), count, "{len}");
        assert!(events.iter().all(|s| s.len() == EVENT_LEN[size]), "{len}");
        let mut a = Assembly::default();
        let mut whole = None;
        for p in parts(&e) {
            assert_eq!(whole, None);
            whole = a.add(p, NOW).expect("part");
        }
        assert_eq!(whole, Some(e.into()), "{len}");
        assert_eq!(a.held(), 0);
    }
    for len in [0, MAX_ENVELOPE + 1] {
        assert!(seal(inbox(1).public(), &TAG, &bytes(len), &mut rng(1)).is_err(), "{len}");
    }
}

#[test]
fn another_tag_does_not_open() {
    let e = &sealed(b"hello")[0];
    assert!(open(&[inbox(1)], &TAG, e).is_ok());
    assert_eq!(open(&[inbox(1)], &[8; 32], e), Err(DaoKeyError::Unopened));
    // nor another epoch of the same secret
    assert_eq!(open(&[InboxSecret::new(2, &[2; 32])], &TAG, e), Err(DaoKeyError::Unopened));
}

#[test]
fn three_secrets_are_tried_and_no_more() {
    let e = &sealed(b"hello")[0];
    let held = |epochs: &[u32]| epochs.iter().map(|n| inbox(*n)).collect::<Vec<_>>();
    assert!(open(&held(&[3, 2, 1]), &TAG, e).is_ok());
    assert_eq!(open(&held(&[4, 3, 2, 1]), &TAG, e), Err(DaoKeyError::Unopened));
    assert_eq!(open(&[], &TAG, e), Err(DaoKeyError::Unopened));
}

#[test]
fn no_two_sealings_are_alike() {
    let mut rng = rng(1);
    let e = bytes(PART_MAX * 2);
    let mut seen = BTreeSet::new();
    for _ in 0..2 {
        for event in seal(inbox(1).public(), &TAG, &e, &mut rng).expect("seal") {
            assert!(seen.insert(event[1..33].to_vec()), "an ephemeral key came twice");
        }
    }
    assert_eq!(seen.len(), 4);
}

#[test]
fn the_event_is_pinned() {
    let hash = |b: &[u8]| hex::encode(Sha256::digest(b));
    let e = Envelope { statement: b"s".to_vec(), signature: [1; 64], text: b"t".to_vec(), json: b"{}".to_vec(), second: None };
    assert_eq!(hash(&sealed(&e.encode().expect("envelope"))[0]), "cafcc997a64f1b8d1b640003a8d76ef1ca060cbf9de95b314d03fe6c4ae666a0");
    assert_eq!(hex::encode(Mailbox::new(&[3; 32]).tag(NOW)), "57fa9993d44ae0b8ed5d700383f43e04787307f9360681da1a2a29936a6c6c13");
}

#[test]
fn only_the_one_plaintext_of_a_part_is_taken() {
    let whole = |p: &Part| p.encode().expect("part").to_vec();
    let two = parts(&bytes(PART_MAX + 9));
    let good = whole(&two[1]);
    assert_eq!(event_of(&good).len(), EVENT_LEN[2]);
    assert!(open(&[inbox(1)], &TAG, &event_of(&good)).is_ok());
    let refused = |plain: &[u8], what: &str| {
        assert_eq!(open(&[inbox(1)], &TAG, &event_of(plain)), Err(DaoKeyError::Layout("part")), "{what}");
    };
    let with = |at: usize, v: &[u8]| {
        let mut p = good.clone();
        p[at..at + v.len()].copy_from_slice(v);
        p
    };
    refused(&with(32, &[2]), "index = total");
    refused(&with(32, &[255]), "index 255");
    refused(&with(33, &[0]), "no parts");
    refused(&with(33, &[9]), "nine parts");
    refused(&with(33, &[3]), "a short part before the last");
    refused(&with(34, &0u32.to_le_bytes()), "an empty part");
    refused(&with(34, &u32::MAX.to_le_bytes()), "a huge length");
    refused(&with(good.len() - 1, &[1]), "padding");
    let mut one = parts(b"hello").remove(0);
    let mut wide = whole(&one);
    wide.resize(PLAIN_LEN[1], 0);
    refused(&wide, "a larger bucket than needed");
    one.total = 2;
    one.index = 1;
    let mut narrow = whole(&one);
    narrow.truncate(PLAIN_LEN[0]);
    refused(&narrow, "a small one of several");
}

#[test]
fn a_wrong_size_or_version_costs_no_decryption() {
    let e = sealed(b"hello").remove(0);
    for len in [0, 1, 32, e.len() - 1, e.len() + 1, EVENT_LEN[2] + 1] {
        let mut b = e.clone();
        b.resize(len, 0);
        assert_eq!(open(&[inbox(1)], &TAG, &b), Err(DaoKeyError::Layout("event size")), "{len}");
    }
    let mut b = e.clone();
    b[0] = 2;
    assert_eq!(open(&[inbox(1)], &TAG, &b), Err(DaoKeyError::Layout("version")));
    for at in (1..e.len()).step_by(97) {
        let mut b = e.clone();
        b[at] ^= 1;
        assert_eq!(open(&[inbox(1)], &TAG, &b), Err(DaoKeyError::Unopened), "{at}");
    }
}

#[test]
fn an_inbox_key_is_canonical_and_of_no_low_order() {
    assert!(InboxPublic::new(1, *inbox(1).public().key()).is_ok());
    let mut one = [0; 32];
    one[0] = 1;
    for bad in [[0; 32], one, [0xff; 32]] {
        assert_eq!(InboxPublic::new(1, bad), Err(DaoKeyError::Layout("box key")));
    }
}

#[test]
fn envelopes_decode_strictly() {
    let mut e = Envelope { statement: bytes(40), signature: [9; 64], text: bytes(5), json: vec![], second: None };
    for second in [None, Some([4; 64])] {
        e.second = second;
        let b = e.encode().expect("envelope");
        assert_eq!(Envelope::decode(&b), Ok(e.clone()));
        for cut in 0..b.len() {
            // a cut before the second signature is the envelope without it
            let whole = second.is_some() && cut == b.len() - 68;
            assert_eq!(Envelope::decode(&b[..cut]).is_ok(), whole, "{cut}");
        }
        assert!(Envelope::decode(&[&*b, &[0]].concat()).is_err());
        for at in [0, 44, 112] {
            let mut huge = b.to_vec();
            huge[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert!(Envelope::decode(&huge).is_err(), "{at}");
        }
    }
    e.text = bytes(MAX_ENVELOPE);
    assert!(e.encode().is_err());
    assert!(Envelope::decode(&vec![0; MAX_ENVELOPE + 1]).is_err());
}

#[test]
fn parts_come_in_any_order_twice_and_from_two_sendings() {
    let e = bytes(PART_MAX * 2 + 1);
    let p = parts(&e);
    let mut a = Assembly::default();
    for i in [2, 0, 2, 0] {
        assert_eq!(a.add(p[i].clone(), NOW), Ok(None));
    }
    assert_eq!(a.held(), PART_MAX + 1);
    // the retry six hours later is sealed anew but is the same envelope
    let again = seal(inbox(1).public(), &[9; 32], &e, &mut rng(2)).expect("seal");
    let late = open(&[inbox(1)], &[9; 32], &again[1]).expect("open");
    assert_eq!(a.add(late, NOW + 6 * 3_600), Ok(Some(e.into())));
    assert_eq!(a.held(), 0);
}

#[test]
fn a_flood_of_first_parts_stays_bounded_and_the_newest_survives() {
    let mut a = Assembly::default();
    // envelopes that lack only their last part, then ones of one last byte
    for i in 0..30u8 {
        for index in 0..7 {
            let part = Part { hash: [i; 32], index, total: 8, bytes: vec![1; PART_MAX].into() };
            assert_eq!(a.add(part, NOW), Ok(None));
            assert!(a.held() <= MAX_HELD);
        }
    }
    assert!(a.held() > MAX_HELD - MAX_ENVELOPE);
    for i in 100..200u8 {
        assert_eq!(a.add(Part { hash: [i; 32], index: 7, total: 8, bytes: vec![1].into() }, NOW), Ok(None));
        assert!(a.open.len() <= MAX_OPEN);
    }
    assert_eq!(a.held(), MAX_OPEN);
    let honest = bytes(PART_MAX * 2);
    let p = parts(&honest);
    assert_eq!(a.add(p[0].clone(), NOW), Ok(None));
    assert_eq!(a.add(p[1].clone(), NOW), Ok(Some(honest.into())));
}

#[test]
fn interleaved_envelopes_all_complete() {
    for (count, size) in [(5u8, PART_MAX * 2), (16, MAX_ENVELOPE), (64, PART_MAX + 1)] {
        let mut a = Assembly::default();
        let all: Vec<_> = (0..count)
            .map(|i| {
                let mut e = bytes(size);
                e[0] = i;
                SecretBytes::from(e)
            })
            .collect();
        let sent: Vec<_> = all.iter().map(|e| parts(e)).collect();
        let mut done = Vec::new();
        for i in 0..sent[0].len() {
            for p in &sent {
                done.extend(a.add(p[i].clone(), NOW).expect("part"));
            }
        }
        assert!(done == all, "{} of {count}", done.len());
        assert_eq!(a.held(), 0);
    }
}

#[test]
fn an_unfinished_envelope_is_given_up_after_a_day() {
    let p = parts(&bytes(PART_MAX * 2));
    for later in [NOW + OPEN_SECS, NOW - OPEN_SECS] {
        let mut a = Assembly::default();
        assert_eq!(a.add(p[0].clone(), NOW), Ok(None));
        assert_eq!(a.add(p[1].clone(), later), Ok(None));
        assert_eq!(a.held(), PART_MAX);
    }
}

#[test]
fn a_false_part_costs_that_sending_only() {
    let e = bytes(PART_MAX * 2);
    let p = parts(&e);
    let mut a = Assembly::default();
    let mut lie = p[0].clone();
    lie.bytes.0[0] ^= 1;
    assert_eq!(a.add(lie, NOW), Ok(None));
    assert_eq!(a.add(p[1].clone(), NOW), Err(DaoKeyError::Layout("envelope hash")));
    assert_eq!(a.held(), 0);
    assert_eq!(a.add(p[1].clone(), NOW), Ok(None));
    assert_eq!(a.add(p[0].clone(), NOW), Ok(Some(e.into())));
}

#[test]
fn skewed_clocks_meet_at_the_day_change() {
    let m = Mailbox::new(&[3; 32]);
    let midnight = NOW / DAY * DAY;
    for now in [midnight - SKEW_SECS, midnight - 1, midnight, midnight + SKEW_SECS - 1, midnight + DAY / 2] {
        let heard = m.tags(now, now);
        for sender in [now - SKEW_SECS, now, now + SKEW_SECS] {
            assert!(heard.contains(&m.tag(sender)), "{now} {sender}");
        }
        assert!(heard.len() <= 2, "{now}");
    }
    // away from the edge only the day itself, so a relay sees no more
    assert_eq!(m.tags(midnight + DAY / 2, midnight + DAY / 2), [m.tag(midnight)]);
    // the new day joins exactly the skew before it begins
    let next = m.tag(midnight + DAY);
    let edge = midnight + DAY - SKEW_SECS;
    assert!(!m.tags(edge - 1, edge - 1).contains(&next));
    assert!(m.tags(edge, edge).contains(&next));
}

#[test]
fn catching_up_is_bounded() {
    let m = Mailbox::new(&[3; 32]);
    let noon = NOW / DAY * DAY + DAY / 2;
    assert_eq!(m.tags(noon - 2 * DAY, noon), [m.tag(noon - 2 * DAY), m.tag(noon - DAY), m.tag(noon)]);
    assert_eq!(m.tags(0, noon).len(), 15);
    assert_eq!(m.tags(u64::MAX, noon), [m.tag(noon)]);
    for now in [0, 1, u64::MAX] {
        assert!(!m.tags(0, now).is_empty());
    }
}

#[test]
fn mailboxes_and_days_share_no_tag() {
    let tags: BTreeSet<_> =
        [[1; 32], [2; 32]].iter().flat_map(|n| (0..20).map(|d| Mailbox::new(n).tag(NOW + d * DAY))).collect();
    assert_eq!(tags.len(), 40);
}

#[test]
fn only_the_nonce_proves_and_only_for_one_author_tag_and_event() {
    let m = Mailbox::new(&[3; 32]);
    let event = sealed(b"hello").remove(0);
    let author = [5; 32];
    let proof = m.prove(&TAG, &author, &event).expect("proof");
    // computed apart from this code
    let pinned = m.prove(&TAG, &author, &vec![1; EVENT_LEN[0]]).expect("proof");
    assert_eq!(hex::encode(pinned), "771c5307780898d706faee54793bc2728c24b5c096fb7a722fe29f211c32eed0");
    assert!(m.proves(&TAG, &author, &event, &proof));
    assert!(Mailbox::new(&[3; 32]).proves(&TAG, &author, &event, &proof), "the partner derives the same");
    assert!(!Mailbox::new(&[4; 32]).proves(&TAG, &author, &event, &proof), "another nonce");
    assert!(!m.proves(&TAG, &[6; 32], &event, &proof), "another author");
    assert!(!m.proves(&[8; 32], &author, &event, &proof), "another day");
    for at in [0, 1, event.len() - 1] {
        let mut b = event.clone();
        b[at] ^= 1;
        assert!(!m.proves(&TAG, &author, &b, &proof), "{at}");
    }
    for at in 0..32 {
        let mut p = proof;
        p[at] ^= 1;
        assert!(!m.proves(&TAG, &author, &event, &p), "{at}");
    }
    assert!(m.prove(&TAG, &author, &event[1..]).is_err());
}

#[test]
fn mail_prints_no_content() {
    let e = Envelope { statement: vec![201; 3], signature: [0; 64], text: vec![202; 4], json: vec![203; 5], second: None };
    let whole = e.encode().expect("envelope");
    let part = parts(&whole).remove(0);
    let shown = format!("{e:?} {part:?} {whole:?}");
    assert!(!["201", "202", "203"].iter().any(|b| shown.contains(b)), "{shown}");
}

fn letter() -> Enclosure {
    let envelope = Envelope { statement: bytes(90), signature: [3; 64], text: b"hello".to_vec(), json: Vec::new(), second: None };
    Enclosure::Letter { envelope, files: b"[]".to_vec(), key: [9; 32] }
}

fn enclosures() -> Vec<Enclosure> {
    let (message, conn) = ([4; 32], [5; 32]);
    let range = |file, first, end| Range { file, first, end };
    vec![
        letter(),
        Enclosure::Pieces { message, file: 7, sealed: vec![bytes(44_036), bytes(9)] },
        // as long as a signature: still no envelope
        Enclosure::Pieces { message, file: 0, sealed: vec![bytes(64)] },
        Enclosure::Want { message, ranges: vec![range(0, 0, 3), range(1, u32::MAX - 1, u32::MAX)] },
        Enclosure::Abilities { conn, card: 3, at: 8, names: "a\nb".into() },
        Enclosure::Abilities { conn, card: 3, at: 9, names: String::new() },
        Enclosure::Logo(bytes(MAX_LOGO)),
    ]
}

#[test]
fn an_enclosure_comes_back_as_it_was() {
    for e in enclosures() {
        let bytes = e.encode().expect("encodes");
        assert_eq!(Enclosure::decode(&bytes).expect("decodes"), e);
        assert!(Envelope::decode(&bytes).is_err(), "a build that knows only envelopes drops it: {e:?}");
        assert!(Enclosure::decode(&bytes[..bytes.len() - 1]).is_err(), "cut: {e:?}");
        assert!(Enclosure::decode(&[&bytes[..], &[0]].concat()).is_err(), "more: {e:?}");
    }
    let plain = Envelope { statement: bytes(90), signature: [3; 64], text: Vec::new(), json: Vec::new(), second: None };
    assert!(Enclosure::decode(&plain.encode().expect("encodes")).is_err());
}

#[test]
fn an_enclosure_keeps_its_bounds() {
    let message = [4; 32];
    let range = |first, end| Range { file: 0, first, end };
    let want = |ranges| Enclosure::Want { message, ranges };
    let Enclosure::Letter { mut envelope, files, key } = letter() else { panic!("a letter") };
    envelope.second = Some([1; 64]);
    for (what, e) in [
        ("no range", want(Vec::new())),
        ("an empty range", want(vec![range(3, 3)])),
        ("a range the other way round", want(vec![range(4, 3)])),
        ("too many ranges", want(vec![range(0, 1); MAX_RANGES + 1])),
        ("a logo too long", Enclosure::Logo(bytes(MAX_LOGO + 1))),
        ("no logo", Enclosure::Logo(Vec::new())),
        ("too many abilities", Enclosure::Abilities { conn: message, card: 1, at: 1, names: "x".repeat(MAX_ABILITIES + 1) }),
        ("a second signature", Enclosure::Letter { envelope, files, key }),
        ("no piece", Enclosure::Pieces { message, file: 0, sealed: vec![] }),
        ("an empty piece", Enclosure::Pieces { message, file: 0, sealed: vec![vec![]] }),
        ("too many pieces", Enclosure::Pieces { message, file: 0, sealed: vec![bytes(1); MAX_PIECES + 1] }),
        ("over an envelope's size", Enclosure::Pieces { message, file: 0, sealed: vec![bytes(MAX_ENVELOPE)] }),
    ] {
        assert!(e.encode().is_err(), "{what}");
    }
    assert!(want(vec![range(0, 1); MAX_RANGES]).encode().is_ok());
    // the same bounds for what somebody else made
    let whole = want(vec![range(0, 1)]).encode().expect("encodes");
    let mut empty = whole.to_vec();
    let end = empty.len();
    empty[end - 4..].copy_from_slice(&0u32.to_le_bytes());
    assert!(Enclosure::decode(&empty).is_err(), "an empty range");
}

#[test]
fn seven_pieces_fill_one_sending() {
    // 44,000 bytes of a file, its header, nonce and tag
    let sealed = vec![bytes(44_000 + 128); MAX_PIECES];
    let e = Enclosure::Pieces { message: [4; 32], file: 0, sealed }.encode().expect("encodes");
    let events = seal(inbox(1).public(), &TAG, &e, &mut rng(1)).expect("seal");
    assert_eq!(events.len(), usize::from(MAX_PARTS));
}
