use super::*;
use molt_core::ext_store::{ExtRecord, ExtText, Intake, Request};

const B: Book = Book::Consulate;
const RID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn id(n: u64) -> Hash {
    let mut h = [0u8; 32];
    h[..8].copy_from_slice(&n.to_be_bytes());
    h
}

fn parse(f: &[u8]) -> ExtFrame {
    ExtFrame::from_frame(f).expect("a good frame")
}

fn record(n: usize) -> ExtRecord {
    ExtRecord::Request(Request {
        id: "00".repeat(32),
        key: "0".repeat(16),
        gen: 1,
        idem: ExtText("a".to_string()),
        about: None,
        salt: "00".repeat(32),
        text: Some(ExtText("a".repeat(n))),
        json: None,
        files: vec![],
        key_sig: "00".repeat(64),
    })
}

fn hash_of(r: &ExtRecord) -> Hash {
    let mut h = [0u8; 32];
    hex::decode_to_slice(r.hash(RID), &mut h).expect("hex");
    h
}

fn parts(r: &ExtRecord) -> Vec<ExtFrame> {
    let frames = record_frames(B, hash_of(r), &r.to_bytes()).expect("fits");
    frames.iter().map(|f| parse(f)).collect()
}

fn part(hash: Hash, index: u8, total: u8, len: usize) -> ExtFrame {
    ExtFrame::Part(RecordPart { book: B, hash, index, total, bytes: vec![1; len] })
}

fn rows(n: usize) -> BTreeMap<Hash, RowDigest> {
    (0..n).map(|i| (id(u64::try_from(i).expect("small")), [7; 16])).collect()
}

fn page(gen: u64, page: u8, pages: u8, first: u64) -> ExtFrame {
    let rows = (0..3).map(|i| (id(first + i), [7; 16])).collect();
    ExtFrame::Summary(SummaryPage { book: B, gen, page, pages, rows })
}

fn take(a: &mut Assembler, now: u64, from: &str, f: ExtFrame) -> Accepted {
    a.accept(now, from, f, |_| false)
}

#[test]
fn frame_bytes_are_pinned() {
    let mut want = b"\x00molt-xsum-v1\x01\x05\0\0\0\0\0\0\0\0\x01".to_vec();
    want.extend_from_slice(&[1; 32]);
    want.extend_from_slice(&[2; 16]);
    assert_eq!(summary_frames(B, 5, &[([1; 32], [2; 16])].into()), Ok(vec![want]));
    let mut want = b"\x00molt-xwant-v1\x01\x02".to_vec();
    for n in [1, 3, 2] {
        want.extend_from_slice(&[n; 32]);
    }
    assert_eq!(want_frame(B, &[[3; 32], [1; 32]].into(), &[[2; 32]].into()), Ok(want));
    let mut want = b"\x00molt-xrec-v1\x01".to_vec();
    want.extend_from_slice(&[9; 32]);
    want.extend_from_slice(b"\0\x01abc");
    assert_eq!(record_frames(B, [9; 32], b"abc"), Ok(vec![want]));
}

/// SHA-256 vector computed outside this code.
#[test]
fn row_digest_is_pinned() {
    assert_eq!(hex::encode(row_digest(&[[2; 32], [1; 32]].into())), "80c4ec1f5214ee6be26fe6cd690a91e8");
    assert_ne!(row_digest(&BTreeSet::new()), row_digest(&[[0; 32]].into()));
}

#[test]
fn frames_read_back() {
    for n in [0, 1, PAGE_ROWS, PAGE_ROWS + 1, SUMMARY_ROWS_MAX] {
        let mut a = Assembler::new(RID);
        let frames = summary_frames(B, 1, &rows(n)).expect("fits");
        assert_eq!(frames.len(), n.div_ceil(PAGE_ROWS).max(1));
        let mut last = Accepted::Nothing;
        for f in &frames {
            assert_eq!(last, Accepted::Nothing);
            last = take(&mut a, 0, "a", parse(f));
        }
        assert_eq!(last, Accepted::Summary { book: B, gen: 1, rows: rows(n) });
        assert_eq!(a.bytes(), 0);
    }
    assert_eq!(summary_frames(B, 1, &rows(SUMMARY_ROWS_MAX + 1)), Err(ExtFrameError::TooMuch));
    let ids: BTreeSet<Hash> = (0..32).map(id).collect();
    let held: BTreeSet<Hash> = (0..1024).map(id).collect();
    let w = want_frame(B, &ids, &held).expect("fits");
    assert_eq!(parse(&w), ExtFrame::Want(Want { book: B, ids: ids.clone(), held: held.clone() }));
    assert!(want_frame(B, &BTreeSet::new(), &held).is_err());
    assert!(want_frame(B, &(0..33).map(id).collect(), &held).is_err());
    assert!(want_frame(B, &ids, &(0..1025).map(id).collect()).is_err());
    assert!(record_frames(B, id(1), b"").is_err());
    assert!(record_frames(B, id(1), &vec![0; RECORD_MAX + 1]).is_err());
    assert_eq!(record_frames(B, id(1), &vec![0; RECORD_MAX]).expect("fits").len(), PARTS_MAX);
}

#[test]
fn parts_reassemble_and_a_wrong_hash_drops() {
    let r = record(70_000);
    let whole = Accepted::Record { book: B, hash: hash_of(&r), bytes: r.to_bytes() };
    let mut a = Assembler::new(RID);
    let mut p = parts(&r);
    assert_eq!(p.len(), 3);
    p.reverse();
    assert_eq!(take(&mut a, 0, "a", p[0].clone()), Accepted::Nothing);
    assert_eq!(take(&mut a, 0, "a", p[0].clone()), Accepted::Nothing, "twice is once");
    assert_eq!(take(&mut a, 0, "a", p[1].clone()), Accepted::Nothing);
    assert_eq!(take(&mut a, 0, "a", p[2].clone()), whole);
    assert_eq!(a.bytes(), 0);

    // one flipped byte
    let mut bad = parts(&r);
    if let ExtFrame::Part(p) = &mut bad[1] {
        p.bytes[5] ^= 1;
    }
    let last = bad.into_iter().map(|f| take(&mut a, 0, "a", f)).last();
    assert_eq!(last, Some(Accepted::Bad("record hash")));
    assert_eq!(a.bytes(), 0);
    // the same record in another republic
    let mut other = Assembler::new(&"ab".repeat(32));
    let last = parts(&r).into_iter().map(|f| take(&mut other, 0, "a", f)).last();
    assert_eq!(last, Some(Accepted::Bad("record hash")));
    // the right hash over bytes that are no record
    let junk = b"{\"kind\":\"intake\" }";
    let hash = Sha256::digest(record_hash_bytes(RID, junk)).into();
    let f = parse(&record_frames(B, hash, junk).expect("fits")[0]);
    let whole = Accepted::Record { book: B, hash, bytes: junk.to_vec() };
    assert_eq!(take(&mut a, 0, "a", f), whole, "the form is the book's to judge");
}

#[test]
fn a_small_record_needs_no_memory() {
    let r = ExtRecord::Intake(Intake {
        request: "00".repeat(32),
        via: "b".to_string(),
        at: 1,
        epoch: 0,
        sig: "00".repeat(64),
    });
    let mut a = Assembler::new(RID);
    let f = parts(&r).remove(0);
    assert!(matches!(take(&mut a, 0, "a", f), Accepted::Record { .. }));
    assert_eq!(a.bytes(), 0);
}

#[test]
fn a_held_record_costs_nothing() {
    let r = record(70_000);
    let mut a = Assembler::new(RID);
    let h = hash_of(&r);
    for f in parts(&r) {
        assert_eq!(a.accept(0, "a", f, |x| *x == h), Accepted::Nothing);
        assert_eq!(a.bytes(), 0);
    }
}

#[test]
fn senders_do_not_spoil_each_other() {
    let r = record(70_000);
    let mut a = Assembler::new(RID);
    let h = hash_of(&r);
    for (i, f) in parts(&r).into_iter().enumerate() {
        let i = u8::try_from(i).expect("small");
        let _ = take(&mut a, 0, "bad", part(h, i, 3, if i == 2 { 9 } else { PART_LEN }));
        let got = take(&mut a, 0, "a", f);
        assert_eq!(matches!(got, Accepted::Record { .. }), i == 2);
    }
}

#[test]
fn a_changed_part_count_drops_the_assembly() {
    let mut a = Assembler::new(RID);
    take(&mut a, 0, "a", part(id(1), 0, 3, PART_LEN));
    assert_eq!(take(&mut a, 0, "a", part(id(1), 1, 4, PART_LEN)), Accepted::Bad("part count"));
    assert_eq!(a.bytes(), 0);
}

#[test]
fn an_unfinished_record_expires() {
    let mut a = Assembler::new(RID);
    take(&mut a, 100, "a", part(id(1), 0, 3, PART_LEN));
    take(&mut a, 100 + ASSEMBLY_TTL_SECS - 1, "a", part(id(1), 1, 3, PART_LEN));
    assert!(a.bytes() > 2 * PART_LEN);
    a.expire(0);
    assert!(a.bytes() > 0, "a clock set back drops nothing");
    a.expire(100 + ASSEMBLY_TTL_SECS);
    assert_eq!(a.bytes(), 0, "counted from the first part");
}

#[test]
fn memory_is_bounded_per_sender_and_in_all() {
    let mut a = Assembler::new(RID);
    take(&mut a, 0, "quiet", part(id(1), 0, 2, PART_LEN));
    for n in 0..500 {
        take(&mut a, n / 100, "loud", part(id(n), 0, 8, PART_LEN));
        take(&mut a, n / 100, "loud", part(id(n), 1, 8, PART_LEN));
        assert!(a.sender_bytes("loud") <= SENDER_BYTES_MAX);
        assert!(a.open["loud"].len() <= SENDER_OPEN_MAX);
    }
    // the last part may be tiny: the count bounds those
    for n in 0..500 {
        take(&mut a, 9, "tiny", part(id(n), 7, 8, 1));
        assert!(a.open["tiny"].len() <= SENDER_OPEN_MAX);
    }
    for s in 0..40 {
        for n in 0..6 {
            for i in 0..7 {
                take(&mut a, 10, &format!("s{s}"), part(id(n), i, 8, PART_LEN));
            }
        }
        assert!(a.bytes() <= ALL_BYTES_MAX);
    }
    assert_eq!(a.sender_bytes("quiet"), PART_LEN + OPEN_COST, "who holds little is left alone");
}

#[test]
fn a_newer_summary_replaces_an_unfinished_one() {
    let mut a = Assembler::new(RID);
    assert_eq!(take(&mut a, 0, "a", page(5, 0, 2, 0)), Accepted::Nothing);
    assert_eq!(take(&mut a, 0, "a", page(4, 1, 2, 10)), Accepted::Nothing, "an older page is late");
    assert_eq!(take(&mut a, 0, "a", page(6, 1, 2, 10)), Accepted::Nothing);
    assert_eq!(take(&mut a, 0, "a", page(5, 1, 2, 10)), Accepted::Nothing);
    let Accepted::Summary { rows, .. } = take(&mut a, 0, "a", page(6, 0, 2, 0)) else {
        panic!("complete");
    };
    assert_eq!(rows.len(), 6);
    // pages that overlap are no summary
    take(&mut a, 0, "a", page(7, 0, 2, 0));
    assert_eq!(take(&mut a, 0, "a", page(7, 1, 2, 2)), Accepted::Bad("summary order"));
    // one page is a whole newer summary
    take(&mut a, 0, "a", page(8, 0, 2, 0));
    assert!(matches!(take(&mut a, 0, "a", page(9, 0, 1, 0)), Accepted::Summary { .. }));
    assert_eq!(a.bytes(), 0);
}

#[test]
fn a_bad_frame_is_refused() {
    let good_part = record_frames(B, id(1), &vec![1; PART_LEN + 5]).expect("fits");
    let head = EXT_RECORD_TAG.len() + 1 + 32;
    let set = |f: &[u8], at: usize, v: u8| {
        let mut f = f.to_vec();
        f[at] = v;
        f
    };
    let sum = summary_frames(B, 1, &rows(PAGE_ROWS + 2)).expect("fits");
    let shead = EXT_SUMMARY_TAG.len() + 1 + 8;
    let mut swapped = sum[1].clone();
    let (x, y) = swapped[shead + 2..].split_at_mut(ROW_LEN);
    x.swap_with_slice(y);
    let want = want_frame(B, &[id(1), id(2)].into(), &[id(3)].into()).expect("fits");
    let whead = EXT_WANT_TAG.len() + 1;
    let mut doubled = want.clone();
    doubled.copy_within(whead + 1..whead + 33, whead + 33);
    let bad = [
        good_part[0][..good_part[0].len() - 1].to_vec(),
        good_part[1][..head + 2].to_vec(),
        [&good_part[0][..], b"x"].concat(),
        set(&good_part[0], head, 2),
        set(&good_part[0], head + 1, 0),
        set(&good_part[0], head + 1, 9),
        swapped,
        sum[0][..sum[0].len() - ROW_LEN].to_vec(),
        sum[1][..sum[1].len() - 1].to_vec(),
        sum[1][..shead + 2].to_vec(),
        set(&sum[0], shead, 2),
        set(&sum[0], shead + 1, 17),
        set(&sum[0], shead + 1, 0),
        set(&want, whead, 0),
        set(&want, whead, 4),
        set(&want, whead, 33),
        want[..want.len() - 1].to_vec(),
        doubled,
        EXT_RECORD_TAG.to_vec(),
    ];
    for (i, f) in bad.iter().enumerate() {
        assert_eq!(ExtFrame::from_frame(f), Err(ExtFrameError::Malformed), "{i}");
    }
    for (code, book) in [(1, Book::Consulate), (2, Book::Diplomacy), (3, Book::Bots)] {
        assert_eq!(ExtFrame::book_of(&set(&want, EXT_WANT_TAG.len(), code)), Some(book));
    }
    let foreign = set(&want, EXT_WANT_TAG.len(), 4);
    assert_eq!(ExtFrame::from_frame(&foreign), Err(ExtFrameError::UnknownBook));
    assert_eq!(ExtFrame::from_frame(b"\x00molt-x"), Err(ExtFrameError::NotThisFrame));
}

/// xorshift64: a fixed run, no dependency.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(n).expect("fits")).expect("fits")
    }
}

#[test]
fn no_input_makes_it_panic() {
    let mut r = Rng(7);
    let seeds: Vec<Vec<u8>> = [
        summary_frames(B, 3, &rows(PAGE_ROWS + 3)).expect("fits"),
        record_frames(B, id(1), &vec![1; 2 * PART_LEN + 7]).expect("fits"),
        record_frames(B, hash_of(&record(3)), &record(3).to_bytes()).expect("fits"),
        vec![want_frame(B, &[id(1)].into(), &[id(2)].into()).expect("fits")],
    ]
    .concat();
    let mut a = Assembler::new(RID);
    let mut parsed = 0;
    for n in 0..20_000 {
        let mut f = seeds[r.below(seeds.len())].clone();
        let head = f.len().min(64);
        for _ in 0..r.below(4) {
            let at = r.below(head);
            f[at] = u8::try_from(r.below(256)).expect("byte");
        }
        match r.below(4) {
            0 => f.truncate(r.below(f.len() + 1)),
            1 => f.extend((0..r.below(40)).map(|_| 0)),
            _ => {}
        }
        if let Ok(f) = ExtFrame::from_frame(&f) {
            assert_eq!(ExtFrame::from_frame(&f.to_frame()).as_ref(), Ok(&f));
            parsed += 1;
            let from = ["a", "b", "c"][r.below(3)];
            let _ = a.accept(u64::try_from(n / 50).expect("fits"), from, f, |h| h[0] == 1);
            assert!(a.bytes() <= ALL_BYTES_MAX);
        }
    }
    assert!(parsed > 1_000, "the run gets past the parser: {parsed}");
}
