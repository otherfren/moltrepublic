// SPDX-License-Identifier: GPL-3.0-or-later

//! The DAO key's control frames: one encoding each, bounded, and no input
//! that panics.

use std::collections::{BTreeMap, BTreeSet};

use molt_net::dip_frames::{
    DipFrame, DipFrameError, KeyBeat, KeyStart, Seen, SeenRow, SignAsk, SignKind, CLOSED_MAX, DIP_TAGS, PACKAGE_MAX,
    ROUND1_MAX, SEAL_MAX, SEATS_MAX, SMALL_MAX,
};

fn beat(seats: u16) -> KeyBeat {
    let row = SeenRow { round1: [3; 16], transcript: [4; 16], attested: true };
    KeyBeat {
        init: 7,
        gen: 2,
        challenge: Some([1; 32]),
        closed: (0..2).map(|i| [i; 32]).collect(),
        start: Some(KeyStart { starter: 1, salt: [2; 32], fresh: (1..=seats).map(|s| (s, [9; 32])).collect() }),
        seen: Some(Seen { run: [5; 32], rows: vec![row; usize::from(seats)] }),
    }
}

fn frames() -> Vec<DipFrame> {
    let bare = KeyBeat { challenge: None, closed: BTreeSet::new(), start: None, seen: None, ..beat(1) };
    let mut out = vec![
        DipFrame::Beat(beat(3)),
        DipFrame::Beat(bare),
        DipFrame::Round1([1; 32], vec![7; 300]),
        DipFrame::Round2([1; 32], BTreeMap::from([(1, vec![7; 80]), (3, vec![8; 81])])),
        DipFrame::Attest([1; 32], vec![7; 100]),
        DipFrame::Commit(vec![7; 100]),
        DipFrame::Package(vec![7; 400]),
        DipFrame::Share(vec![7; 100]),
    ];
    for kind in [SignKind::Card, SignKind::Message, SignKind::Receipt] {
        out.push(DipFrame::Ask(SignAsk { session: [1; 32], kind, gen: 4, reference: [2; 32], digest: [3; 32] }));
    }
    out
}

/// The bytes other builds read, written down from the layout alone.
#[test]
fn the_frames_are_pinned() {
    let join = |parts: &[&[u8]]| parts.concat();
    let row = join(&[&[3; 16], &[4; 16], &[1]]);
    let start = join(&[&[1, 0], &[2; 32], &[1, 0], &[1, 0], &[9; 32]]);
    let mut want = vec![
        join(&[
            b"\0molt-dkbeat-v1",
            &[7, 0, 0, 0, 0, 0, 0, 0],
            &[2, 0, 0, 0],
            &[1],
            &[1; 32],
            &[2],
            &[0; 32],
            &[1; 32],
            &[1],
            &start,
            &[1],
            &[5; 32],
            &[1, 0],
            &row,
        ]),
        join(&[b"\0molt-dkbeat-v1", &[7, 0, 0, 0, 0, 0, 0, 0], &[2, 0, 0, 0], &[0, 0, 0, 0]]),
        join(&[b"\0molt-dkr1-v1", &[1; 32], &[7; 300]]),
        join(&[b"\0molt-dkr2-v1", &[1; 32], &[2, 0], &[1, 0], &[80, 0], &[7; 80], &[3, 0], &[81, 0], &[8; 81]]),
        join(&[b"\0molt-dkatt-v1", &[1; 32], &[7; 100]]),
        join(&[b"\0molt-dscom-v1", &[7; 100]]),
        join(&[b"\0molt-dspkg-v1", &[7; 400]]),
        join(&[b"\0molt-dsshr-v1", &[7; 100]]),
    ];
    let mut got = frames();
    got.truncate(want.len());
    got[0] = DipFrame::Beat(beat(1));
    use SignKind::{Card, Confirm, Limit, Message, Receipt, Rekey, Separate};
    for (code, kind) in (1_u8..).zip([Card, Confirm, Message, Limit, Separate, Rekey, Receipt]) {
        want.push(join(&[b"\0molt-dsask-v1", &[1; 32], &[code], &[4, 0, 0, 0], &[2; 32], &[3; 32]]));
        got.push(DipFrame::Ask(SignAsk { session: [1; 32], kind, gen: 4, reference: [2; 32], digest: [3; 32] }));
    }
    for (frame, want) in got.iter().zip(&want) {
        assert_eq!(&frame.to_frame().expect("fits"), want, "{frame:?}");
    }
    // a statement kind of a later build
    let mut later = want.pop().expect("one");
    later[b"\0molt-dsask-v1".len() + 32] = 8;
    assert_eq!(DipFrame::from_frame(&later), Err(DipFrameError::Malformed));
    // and a later version of a frame
    assert_eq!(DipFrame::from_frame(b"\0molt-dkbeat-v2..."), Err(DipFrameError::NotThisFrame));
}

/// Every cut and every added byte is refused, except where a frame ends in
/// free bytes: those are judged by the layout inside.
#[test]
fn each_frame_has_one_encoding() {
    for frame in frames() {
        let bytes = frame.to_frame().expect("fits");
        assert_eq!(DipFrame::from_frame(&bytes), Ok(frame.clone()));
        let open = matches!(
            frame,
            DipFrame::Round1(..) | DipFrame::Attest(..) | DipFrame::Commit(_) | DipFrame::Package(_) | DipFrame::Share(_)
        );
        for len in 0..bytes.len() {
            if let Ok(back) = DipFrame::from_frame(&bytes[..len]) {
                assert!(open, "{frame:?} cut to {len}");
                assert_eq!(back.to_frame().expect("fits"), &bytes[..len]);
            }
        }
        if !open {
            assert_eq!(DipFrame::from_frame(&[bytes.as_slice(), &[0]].concat()), Err(DipFrameError::Malformed));
        }
        // whatever a changed byte still parses as is written the same way
        for at in 0..bytes.len() {
            for flip in [1, 0x80, 0xff] {
                let mut other = bytes.clone();
                other[at] ^= flip;
                if let Ok(back) = DipFrame::from_frame(&other) {
                    assert_eq!(back.to_frame().expect("fits"), other);
                }
            }
        }
    }
}

#[test]
fn the_bounds_hold_on_both_sides() {
    let long = |f: fn(Vec<u8>) -> DipFrame, max: usize| {
        let full = f(vec![1; max]).to_frame().expect("at the bound");
        assert!(DipFrame::from_frame(&full).is_ok());
        assert_eq!(f(vec![1; max + 1]).to_frame(), Err(DipFrameError::TooMuch));
        assert_eq!(f(Vec::new()).to_frame(), Err(DipFrameError::TooMuch));
        assert_eq!(DipFrame::from_frame(&[full.as_slice(), &[1]].concat()), Err(DipFrameError::Malformed));
    };
    long(|b| DipFrame::Round1([0; 32], b), ROUND1_MAX);
    long(|b| DipFrame::Attest([0; 32], b), SMALL_MAX);
    long(DipFrame::Commit, SMALL_MAX);
    long(DipFrame::Package, PACKAGE_MAX);
    long(DipFrame::Share, SMALL_MAX);
    long(|b| DipFrame::Round2([0; 32], BTreeMap::from([(1, b)])), SEAL_MAX);

    let mut many = beat(3);
    many.closed = (0..=u8::try_from(CLOSED_MAX).expect("small")).map(|i| [i; 32]).collect();
    assert_eq!(DipFrame::Beat(many).to_frame(), Err(DipFrameError::TooMuch));
    assert_eq!(DipFrame::Beat(beat(256)).to_frame(), Err(DipFrameError::TooMuch));
}

/// The largest frames of the largest republic fit one group event.
#[test]
fn a_full_republic_fits_the_publish_budget() {
    let seats = u16::try_from(SEATS_MAX).expect("small");
    let seals = (1..seats).map(|s| (s, vec![1; 190])).collect();
    for frame in [
        DipFrame::Beat(beat(seats)),
        DipFrame::Round2([1; 32], seals),
        DipFrame::Round1([1; 32], vec![1; ROUND1_MAX]),
        DipFrame::Package(vec![1; PACKAGE_MAX]),
    ] {
        let len = frame.to_frame().expect("fits").len();
        let room = molt_net::envelope::max_plaintext_for(molt_core::relay::SIZE_BUDGET);
        assert!(len < room, "{frame:?}: {len} of {room}");
    }
}

#[test]
fn the_tags_are_disjoint_from_every_other_frame() {
    let others = molt_net::supervisor::control_frame_tags();
    for (i, tag) in DIP_TAGS.iter().enumerate() {
        assert_eq!(tag.first(), Some(&0), "never reads as JSON");
        let rest = DIP_TAGS.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, t)| *t);
        for other in rest.chain(others.iter().copied().filter(|t| t != tag)) {
            assert!(!other.starts_with(tag) && !tag.starts_with(other));
        }
    }
    assert_eq!(DipFrame::from_frame(b"{\"v\":1}"), Err(DipFrameError::NotThisFrame));
    assert_eq!(DipFrame::from_frame(b""), Err(DipFrameError::NotThisFrame));
}

#[test]
fn no_seat_is_written_that_no_reader_takes() {
    let start = |starter, fresh: u16| KeyStart { starter, salt: [2; 32], fresh: BTreeMap::from([(fresh, [9; 32])]) };
    let beat_of = |s| DipFrame::Beat(KeyBeat { start: Some(s), ..beat(1) }).to_frame();
    let round2 = |to| DipFrame::Round2([1; 32], BTreeMap::from([(to, vec![7; 80])])).to_frame();
    for seat in [0, 256, u16::MAX] {
        assert!(start(seat, 1).encode().is_err() && start(1, seat).encode().is_err(), "{seat}");
        assert!(beat_of(start(seat, 1)).is_err() && beat_of(start(1, seat)).is_err(), "{seat}");
        assert!(round2(seat).is_err(), "{seat}");
    }
    for seat in [1, 255] {
        assert!(start(seat, seat).encode().is_ok() && beat_of(start(seat, seat)).is_ok() && round2(seat).is_ok());
    }
}
