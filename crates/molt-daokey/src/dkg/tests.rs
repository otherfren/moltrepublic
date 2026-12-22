// SPDX-License-Identifier: GPL-3.0-or-later

use ed25519_dalek::{Signer, SigningKey};
use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha20Rng;

use super::*;
use crate::{aggregate, commit, verify, Package};

type Frames<T> = BTreeMap<u16, T>;

fn rng(seed: u8) -> ChaCha20Rng {
    ChaCha20Rng::from_seed([seed; 32])
}

fn roster(seat: u16) -> SigningKey {
    SigningKey::from_bytes(&[u8::try_from(seat).expect("small") + 100; 32])
}

fn sign(seat: u16) -> impl Fn(&[u8]) -> [u8; 64] {
    move |m| roster(seat).sign(m).to_bytes()
}

fn by_roster(seat: u16, message: &[u8], sig: &[u8; 64]) -> bool {
    let sig = ed25519_dalek::Signature::from_bytes(sig);
    roster(seat).verifying_key().verify_strict(message, &sig).is_ok()
}

fn run(t: u16, n: u16, nonce: u8) -> Run {
    Run::new([1; 32], 7, 1, [nonce; 32], t, n, [2; 32]).expect("run")
}

fn start(run: &Run, seat: u16, seed: u8) -> Dealing {
    let mut rng = rng(seed.wrapping_mul(16).wrapping_add(u8::try_from(seat).expect("small")));
    Dealing::start(run.clone(), seat, &mut rng, sign(seat)).expect("start").stored()
}

fn ok<S, T>(r: Result<Unstored<S>, Box<Refused<T>>>) -> S {
    match r {
        Ok(s) => s.stored(),
        Err(e) => panic!("refused: {}", e.error),
    }
}

fn refused<S, T>(r: Result<S, Box<Refused<T>>>) -> DaoKeyError {
    match r {
        Ok(_) => panic!("not refused"),
        Err(e) => e.error,
    }
}

fn round1s(run: &Run, frames: &Frames<Vec<u8>>, me: u16) -> Frames<Round1> {
    frames
        .iter()
        .filter(|(s, _)| **s != me)
        .map(|(s, f)| (*s, Round1::check(run, *s, f, &by_roster).expect("round 1")))
        .collect()
}

fn fixed(run: &Run, seed: u8) -> Vec<Fixed> {
    let dealing: Vec<_> = (1..=run.n).map(|s| start(run, s, seed)).collect();
    let frames: Frames<_> = dealing.iter().map(|d| (d.seat(), d.round1())).collect();
    dealing
        .into_iter()
        .map(|d| {
            let others = round1s(run, &frames, d.seat());
            ok(d.fix(&others))
        })
        .collect()
}

/// Per sender, its frame to each recipient.
fn round2s(all: &[Fixed]) -> Frames<Frames<Vec<u8>>> {
    all.iter().map(|f| (f.seat(), f.round2().expect("round 2"))).collect()
}

fn to_seat(me: &Fixed, sent: &Frames<Frames<Vec<u8>>>) -> Frames<Round2> {
    sent.iter()
        .filter(|(from, _)| **from != me.seat())
        .map(|(from, f)| (*from, me.check_round2(*from, &f[&me.seat()]).expect("round 2")))
        .collect()
}

fn held(run: &Run, seed: u8) -> Vec<Held> {
    let all = fixed(run, seed);
    let sent = round2s(&all);
    all.into_iter()
        .map(|f| {
            let others = to_seat(&f, &sent);
            ok(f.hold(&others))
        })
        .collect()
}

/// `seats` sign with their new shares and the result verifies strictly.
fn signs(keys: &[KeyShare], seats: &[u16]) {
    let message = b"we agree";
    let mut rng = rng(77);
    let mut nonces = Vec::new();
    let mut commitments = BTreeMap::new();
    for s in seats {
        let key = &keys[usize::from(*s) - 1];
        let (nonce, c) = commit(key, [5; 32], message, &mut rng).expect("commit");
        nonces.push((key, nonce));
        commitments.insert(*s, c);
    }
    let package = Package::new(&commitments).expect("package");
    let shares =
        nonces.into_iter().map(|(k, n)| (k.seat(), n.sign(k, message, &package).expect("share"))).collect();
    let group = keys[0].group();
    let sig = aggregate(group, message, &package, &shares).expect("signature");
    assert!(verify(group.key(), message, &sig));
}

#[test]
fn every_seat_derives_one_key() {
    for n in 2..=7u16 {
        for t in BTreeSet::from([2, n / 2 + 1, n]).into_iter().filter(|t| n < 6 || *t == n) {
            let run = run(t, n, 1);
            let all = held(&run, 1);
            let attests: Vec<_> = all.iter().map(|h| h.attest(sign(h.seat()))).collect();
            let sigs: Vec<[u8; 64]> = (1..=n)
                .zip(&attests)
                .map(|(s, a)| all[0].check_attestation(s, a, &by_roster).expect("attestation"))
                .collect();
            for h in &all {
                assert_eq!(h.group(), all[0].group(), "{t} of {n}");
                assert_eq!((h.group().t(), h.group().n()), (t, n));
                assert_eq!(h.commitment().len(), usize::from(t));
                let of_record = check_key_set(&run, h.transcript(), h.commitment(), &sigs, &by_roster);
                assert_eq!(of_record.as_ref(), Ok(h.group()));
            }
            let keys: Vec<_> = all.into_iter().map(|h| h.finish().stored()).collect();
            signs(&keys, &(1..=t).collect::<Vec<_>>());
            signs(&keys, &(n - t + 1..=n).collect::<Vec<_>>());
        }
    }
}

#[test]
fn a_restart_gives_the_same_round_one() {
    let run = run(2, 3, 1);
    let mut random = rng(4);
    let first = Dealing::start(run.clone(), 2, &mut random, sign(2)).expect("start");
    let stored = first.bytes().to_vec();
    let frame = first.stored().round1();
    for _ in 0..2 {
        let Ok(Stage::Dealing(again)) = Stage::decode(&stored) else { panic!("stage") };
        assert_eq!(again.round1(), frame);
        assert_eq!((again.run(), again.seat()), (&run, 2));
    }
    // the seed makes the frame, nothing else does
    let twin = Dealing::start(run.clone(), 2, &mut rng(4), sign(2)).expect("start").stored();
    assert_eq!(twin.round1(), frame);
    let other = Dealing::start(run, 2, &mut random, sign(2)).expect("start").stored();
    assert_ne!(other.round1(), frame);
}

#[test]
fn the_draws_are_pinned() {
    let frame = start(&run(2, 3, 1), 1, 1).own.body();
    assert_eq!(hex::encode(Sha256::digest(&frame)), "e2161ec2a3b641923dffd86704a7033a735d5028eaa5e7d47fc4563e76f55b7d");
}

#[test]
fn the_seals_are_pinned() {
    let frame = fixed(&run(2, 2, 1), 1)[0].round2().expect("round 2")[&2].clone();
    assert_eq!(hex::encode(Sha256::digest(&frame)), "415dd3491c5821aed8652eff4a891ede8800e9d20005101a4f8d6f305a535d13");
}

#[test]
fn no_two_inputs_share_a_draw() {
    let base = |f: &dyn Fn(&mut Run)| {
        let mut r = run(2, 4, 1);
        f(&mut r);
        r
    };
    let runs = [
        base(&|_| ()),
        base(&|r| r.republic[0] ^= 1),
        base(&|r| r.init ^= 1),
        base(&|r| r.generation ^= 1),
        base(&|r| r.nonce[31] ^= 1),
        base(&|r| r.t = 3),
        base(&|r| r.n = 5),
        base(&|r| r.table[0] ^= 1),
    ];
    let mut seen = BTreeSet::new();
    let mut count = 0;
    let mut note = |b: &[u8]| {
        seen.insert(b.to_vec());
        count += 1;
    };
    for run in &runs {
        assert_ne!(run.hash(), [0; 32]);
        for seat in [1, 2] {
            // one and the same seed everywhere
            let me = Seat { run: run.clone(), seat, seed: secret(&[9; 32]).expect("seed") };
            let frame = me.deal().expect("deal").1;
            note(&frame.box_key);
            note(&frame.proof[..32]);
            frame.commitment.iter().for_each(|c| note(c));
            for transcript in [[1u8; 32], [2; 32]] {
                for to in [3u16, 4] {
                    let extra = [transcript.as_slice(), &to.to_le_bytes()].concat();
                    let mut ikm = [0; 32];
                    me.draws(SEAL, &extra, 32).fill(&mut ikm);
                    note(&ikm);
                }
            }
        }
    }
    assert_eq!(seen.len(), count);
}

#[test]
fn an_unexpected_draw_is_an_error() {
    let me = Seat { run: run(2, 3, 1), seat: 1, seed: secret(&[9; 32]).expect("seed") };
    let mut d = me.draws(DEAL, b"", 64);
    d.fill(&mut [0; 64]);
    assert_eq!(d.took(1), Ok(()));
    assert!(d.took(2).is_err());
    d.fill(&mut [0; 32]);
    assert!(d.took(2).is_err());
}

#[test]
fn a_replayed_package_of_another_run_is_refused() {
    let (old, new) = (run(2, 3, 1), run(2, 3, 2));
    let replay = start(&old, 2, 1).round1();
    assert_eq!(Round1::check(&new, 2, &replay, &by_roster), Err(DaoKeyError::OtherRun));
    // renamed to the new run, its signature gives it away
    let mut renamed = replay.clone();
    let at = 4 + R1_TAG.len() + 4;
    renamed[at..at + 32].copy_from_slice(&new.hash());
    assert_eq!(Round1::check(&new, 2, &renamed, &by_roster), Err(DaoKeyError::BadRound1(2)));
    // checked for the old run, then handed to the new one
    let checked = |s| (s, Round1::check(&old, s, &start(&old, s, 1).round1(), &by_roster).expect("old"));
    assert_eq!(refused(start(&new, 1, 1).fix(&BTreeMap::from([checked(2), checked(3)]))), DaoKeyError::OtherRun);

    let (a, b) = (held(&old, 1), fixed(&new, 1));
    let old2 = a[1].round2().expect("round 2");
    assert_eq!(b[0].check_round2(2, &old2[&1]), Err(DaoKeyError::OtherRun));
    let b = held(&new, 1);
    assert_eq!(b[0].check_attestation(2, &a[1].attest(sign(2)), &by_roster), Err(DaoKeyError::OtherRun));
}

#[test]
fn a_frame_counts_only_for_its_sender() {
    let run = run(2, 3, 1);
    let two = start(&run, 2, 1).round1();
    assert_eq!(Round1::check(&run, 3, &two, &by_roster), Err(DaoKeyError::BadRound1(3)));
    assert_eq!(Round1::check(&run, 0, &two, &by_roster), Err(DaoKeyError::Seat(0)));
    assert_eq!(Round1::check(&run, 4, &two, &by_roster), Err(DaoKeyError::Seat(4)));

    // seat 3 signs seat 2's polynomial as its own: the proof names seat 2
    let mut copy = Round1::check(&run, 2, &two, &by_roster).expect("round 1");
    let original = copy.clone();
    copy.sig = sign(3)(&copy.message(&run, 3));
    let copy = Round1::check(&run, 3, &copy.encode(), &by_roster).expect("signed");
    let error = refused(start(&run, 1, 1).fix(&BTreeMap::from([(2, original), (3, copy)])));
    assert_eq!(error, DaoKeyError::BadRound1(3));

    let all = fixed(&run, 1);
    let sent = round2s(&all);
    assert_eq!(all[0].check_round2(2, &sent[&2][&3]), Err(DaoKeyError::Seat(3)));
    assert_eq!(all[0].check_round2(3, &sent[&2][&1]), Err(DaoKeyError::BadDeals(vec![3])));
    assert_eq!(all[0].check_round2(1, &sent[&2][&1]), Err(DaoKeyError::Seat(1)));
    assert_eq!(all[0].check_round2(4, &sent[&2][&1]), Err(DaoKeyError::Seat(4)));
}

#[test]
fn equivocation_breaks_the_transcript() {
    let run = run(2, 3, 1);
    let good: Frames<_> = (1..=3).map(|s| (s, start(&run, s, 1).round1())).collect();
    // seat 3 shows seat 2 another frame, signed as well
    let mut other = good.clone();
    other.insert(3, start(&run, 3, 2).round1());
    let one = ok(start(&run, 1, 1).fix(&round1s(&run, &good, 1)));
    let two = ok(start(&run, 2, 1).fix(&round1s(&run, &other, 2)));
    assert_ne!(one.transcript(), two.transcript());
    // the two frames prove it; the honest seats blame nobody
    assert_ne!(round1s(&run, &good, 1)[&3], round1s(&run, &other, 1)[&3]);
    let (from_one, from_two) = (one.round2().expect("round 2"), two.round2().expect("round 2"));
    assert_eq!(one.check_round2(2, &from_two[&1]), Err(DaoKeyError::OtherTranscript));
    assert_eq!(two.check_round2(1, &from_one[&2]), Err(DaoKeyError::OtherTranscript));
}

/// What `from` would send `to` if it dealt `share`.
fn dealt(from: &Fixed, to: u16, share: [u8; 32]) -> Vec<u8> {
    let mut frame = from.round2().expect("round 2")[&to].clone();
    let aad = round2_aad(from.transcript(), from.seat(), to);
    let ikm = from.me.draw(SEAL, b"bad").expect("draw");
    let sealed = seal_raw(&from.frames[&to].box_key, b"", &aad, &share, &ikm).expect("seal");
    let at = frame.len() - SEALED;
    frame[at..].copy_from_slice(&sealed);
    frame
}

#[test]
fn a_bad_share_is_seen_by_its_recipient() {
    let mut all = fixed(&run(2, 4, 1), 1);
    let mut sent = round2s(&all);
    let mut one = [0; 32];
    one[0] = 1;
    // seat 3 deals well to 1 and 4, badly to 2; seat 4 sends 2 noise
    sent.get_mut(&3).expect("3").insert(2, dealt(&all[2], 2, one));
    let noise = sent.get_mut(&4).expect("4").get_mut(&2).expect("2");
    *noise.last_mut().expect("byte") ^= 1;
    let two = all.remove(1);
    assert_eq!(two.check_round2(3, &sent[&3][&2]), Err(DaoKeyError::BadDeals(vec![3])));
    assert_eq!(two.check_round2(4, &sent[&4][&2]), Err(DaoKeyError::BadDeals(vec![4])));
    // unreduced and zero scalars are no shares either
    for share in [[0xff; 32], [0; 32]] {
        let frame = dealt(&all[1], 2, share);
        assert_eq!(two.check_round2(3, &frame), Err(DaoKeyError::BadDeals(vec![3])));
    }

    // even unchecked frames cannot make a key; every culprit is named
    let raw = |from: u16| {
        let f = &sent[&from][&2];
        (from, Round2 { transcript: *two.transcript(), sealed: f[f.len() - SEALED..].try_into().expect("80") })
    };
    let others = [1, 3, 4].map(raw).into();
    assert_eq!(refused(two.hold(&others)), DaoKeyError::BadDeals(vec![3, 4]));

    for me in all {
        let others = to_seat(&me, &sent);
        ok(me.hold(&others));
    }
}

#[test]
fn a_refused_step_leaves_the_state() {
    let run = run(2, 3, 1);
    let frames: Frames<_> = (1..=3).map(|s| (s, start(&run, s, 1).round1())).collect();
    let mut others = round1s(&run, &frames, 1);
    let three = others.remove(&3).expect("3");
    let Err(r) = start(&run, 1, 1).fix(&others) else { panic!("fixed") };
    assert_eq!(r.error, DaoKeyError::MissingFrame(3));
    others.insert(1, others[&2].clone());
    let Err(r) = r.state.fix(&others) else { panic!("fixed") };
    assert_eq!(r.error, DaoKeyError::Seat(1));
    others.remove(&1);
    // a proof that does not hold
    let mut bad = three.clone();
    bad.proof[32..].copy_from_slice(&[1; 32]);
    bad.proof[63] = 0;
    others.insert(3, bad);
    let Err(r) = r.state.fix(&others) else { panic!("fixed") };
    assert_eq!(r.error, DaoKeyError::BadRound1(3));
    others.insert(3, three);
    let one = ok(r.state.fix(&others));
    assert_eq!(refused(one.hold(&BTreeMap::new())), DaoKeyError::MissingFrame(2));
}

/// Hands out these 64-byte draws.
struct Script(Vec<[u8; 64]>);

impl RngCore for Script {
    fn next_u32(&mut self) -> u32 {
        unreachable!()
    }
    fn next_u64(&mut self) -> u64 {
        unreachable!()
    }
    fn fill_bytes(&mut self, dst: &mut [u8]) {
        dst.copy_from_slice(&self.0.remove(0));
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), RngError> {
        self.fill_bytes(dst);
        Ok(())
    }
}

impl CryptoRng for Script {}

/// Seat 2's validly proven and signed frame over chosen coefficients.
fn chosen(run: &Run, coefficients: [[u8; 32]; 2]) -> Round1 {
    let wide = |b: [u8; 32]| {
        let mut w = [0; 64];
        w[..32].copy_from_slice(&b);
        w
    };
    let draws = Script(vec![wide(coefficients[0]), wide(coefficients[1]), [3; 64]]);
    let (_, package) = dkg::part1(Identifier::try_from(2u16).expect("2"), run.n, run.t, draws).expect("part 1");
    let mut frame = start(run, 2, 1).own;
    frame.proof = package.proof_of_knowledge().serialize().expect("proof").try_into().expect("64");
    frame.commitment =
        package.commitment().serialize().expect("points").into_iter().map(|c| c.try_into().expect("32")).collect();
    frame.sig = sign(2)(&frame.message(run, 2));
    Round1::check(run, 2, &frame.encode(), &by_roster).expect("well formed")
}

#[test]
fn an_identity_key_is_refused() {
    let run = run(2, 2, 1);
    let me = start(&run, 1, 1);
    let mine = me.me.deal().expect("deal").0.coefficients();
    let minus = |k: usize| (-mine[k]).to_bytes();
    let plain = |k: usize| mine[k].to_bytes();
    // the key itself, then the degree
    let error = |c| refused(start(&run, 1, 1).fix(&BTreeMap::from([(2, chosen(&run, c))])));
    assert_eq!(error([minus(0), plain(1)]), DaoKeyError::GroupKey);
    assert_eq!(error([plain(0), minus(1)]), DaoKeyError::GroupKey);
    ok(me.fix(&BTreeMap::from([(2, chosen(&run, [plain(0), plain(1)]))])));

    let good = start(&run, 1, 1).own.commitment;
    let mut identity = [0; 32];
    identity[0] = 1;
    for bad in [identity, [0; 32], [0xff; 32]] {
        assert_eq!(GroupPublic::of_commitment(2, &[bad, good[1]]), Err(DaoKeyError::GroupKey));
        assert_eq!(GroupPublic::of_commitment(2, &[good[0], bad]), Err(DaoKeyError::GroupKey));
    }
    assert_eq!(GroupPublic::of_commitment(2, &good[..1]), Err(DaoKeyError::Threshold));
    assert_eq!(GroupPublic::of_commitment(1, &good), Err(DaoKeyError::Threshold));
    assert_eq!(GroupPublic::of_commitment(256, &good), Err(DaoKeyError::Threshold));
}

#[test]
fn small_order_points_and_box_keys_are_refused() {
    let run = run(2, 3, 1);
    let good = start(&run, 2, 1).own;
    let check = |f: &dyn Fn(&mut Round1)| {
        let mut frame = good.clone();
        f(&mut frame);
        frame.sig = sign(2)(&frame.message(&run, 2));
        Round1::check(&run, 2, &frame.encode(), &by_roster).err()
    };
    assert_eq!(check(&|_| ()), None);
    let mut one = [0; 32];
    one[0] = 1;
    let mut order2 = [0xff; 32];
    order2[0] = 0xec;
    order2[31] = 0x7f;
    for bad in [one, [0; 32], order2] {
        assert_eq!(check(&|f| f.commitment[0] = bad), Some(DaoKeyError::Layout("point")));
        assert_eq!(check(&|f| f.commitment[1] = bad), Some(DaoKeyError::Layout("point")));
        assert_eq!(check(&|f| f.proof[..32].copy_from_slice(&bad)), Some(DaoKeyError::Layout("point")));
    }
    // u = 0 and 1 are of low order, p - 1 too; the rest is not canonical
    let mut p = order2;
    p[0] = 0xed;
    let mut top = good.box_key;
    top[31] |= 0x80;
    for bad in [[0; 32], one, order2, p, [0xff; 32], top] {
        assert_eq!(check(&|f| f.box_key = bad), Some(DaoKeyError::Layout("box key")), "{bad:?}");
    }
}

#[test]
fn attestations_are_over_this_key() {
    let run = run(2, 3, 1);
    let all = held(&run, 1);
    let frame = all[1].attest(sign(2));
    assert!(all[0].check_attestation(2, &frame, &by_roster).is_ok());
    assert_eq!(all[0].check_attestation(3, &frame, &by_roster), Err(DaoKeyError::BadAttestation(3)));
    assert_eq!(all[0].check_attestation(4, &frame, &by_roster), Err(DaoKeyError::Seat(4)));
    let twin = held(&run, 2);
    assert_eq!(all[0].check_attestation(2, &twin[1].attest(sign(2)), &by_roster), Err(DaoKeyError::OtherTranscript));

    let sigs: Vec<[u8; 64]> =
        all.iter().map(|h| sign(h.seat())(&attestation_message(&run, h.transcript(), h.commitment()))).collect();
    let (tr, sum) = (all[0].transcript(), all[0].commitment());
    let set = |tr, sum: &[[u8; 32]], sigs: &[[u8; 64]]| check_key_set(&run, tr, sum, sigs, &by_roster).err();
    assert_eq!(set(tr, sum, &sigs), None);
    assert_eq!(set(twin[0].transcript(), sum, &sigs), Some(DaoKeyError::BadAttestation(1)));
    assert_eq!(set(tr, twin[0].commitment(), &sigs), Some(DaoKeyError::BadAttestation(1)));
    assert_eq!(set(tr, sum, &sigs[..2]), Some(DaoKeyError::Layout("count")));
    assert_eq!(set(tr, &sum[..1], &sigs), Some(DaoKeyError::Threshold));
    let mut bad = sigs.clone();
    bad[2] = sigs[1];
    assert_eq!(set(tr, sum, &bad), Some(DaoKeyError::BadAttestation(3)));
}

/// One seat as its engine would run it: the slot survives a restart, the
/// collected frames do not.
struct Node {
    slot: Vec<u8>,
    stage: Option<Stage>,
    round1: Frames<Round1>,
    round2: Frames<Round2>,
    attested: Frames<[u8; 64]>,
}

impl Node {
    fn new(slot: Vec<u8>) -> Self {
        let stage = Stage::decode(&slot).ok();
        Self { slot, stage, round1: BTreeMap::new(), round2: BTreeMap::new(), attested: BTreeMap::new() }
    }

    fn restart(&mut self) {
        *self = Self::new(std::mem::take(&mut self.slot));
    }

    fn frames(&self) -> Vec<(Option<u16>, Vec<u8>)> {
        let (all, each) = match self.stage.as_ref().expect("stage") {
            Stage::Dealing(d) => (vec![d.round1()], BTreeMap::new()),
            Stage::Fixed(f) => (vec![f.round1()], f.round2().expect("round 2")),
            Stage::Held(h) => (vec![h.round1(), h.attest(sign(h.seat()))], h.round2().expect("round 2")),
        };
        all.into_iter().map(|f| (None, f)).chain(each.into_iter().map(|(to, f)| (Some(to), f))).collect()
    }

    fn receive(&mut self, run: &Run, from: u16, frame: &[u8]) {
        if let Ok(f) = Round1::check(run, from, frame, &by_roster) {
            self.round1.insert(from, f);
        }
        match self.stage.as_ref().expect("stage") {
            Stage::Dealing(_) => {}
            Stage::Fixed(me) => {
                if let Ok(f) = me.check_round2(from, frame) {
                    self.round2.insert(from, f);
                }
            }
            Stage::Held(me) => {
                if let Ok(s) = me.check_attestation(from, frame, &by_roster) {
                    self.attested.insert(from, s);
                }
            }
        }
    }

    /// Goes on if it can. A crash before the store loses the step.
    fn step(&mut self, crash: bool) {
        let (next, slot) = match self.stage.take().expect("stage") {
            Stage::Dealing(d) => match d.fix(&self.round1) {
                Ok(n) => (None, Some(n.bytes().to_vec())),
                Err(r) => (Some(Stage::Dealing(r.state)), None),
            },
            Stage::Fixed(f) => match f.hold(&self.round2) {
                Ok(n) => (None, Some(n.bytes().to_vec())),
                Err(r) => (Some(Stage::Fixed(r.state)), None),
            },
            held => (Some(held), None),
        };
        self.stage = next;
        if let Some(slot) = slot {
            if !crash {
                self.slot = slot;
            }
        }
        if crash || self.stage.is_none() {
            self.restart();
        }
    }
}

#[test]
fn restarts_repeats_and_losses_in_any_order_end_in_one_key() {
    for (case, (t, n)) in [(2u16, 2u16), (2, 3), (3, 3), (3, 4)].into_iter().enumerate() {
        let run = run(t, n, 1);
        let mut rng = rng(u8::try_from(case).expect("small") + 40);
        let mut nodes: Vec<Node> = (1..=n)
            .map(|s| Node::new(Dealing::start(run.clone(), s, &mut rng, sign(s)).expect("start").bytes().to_vec()))
            .collect();
        let mut pick = |n: usize| usize::try_from(rng.next_u32()).expect("usize") % n;
        // every frame ever sent: a later one may arrive first, or twice
        let mut air: Vec<(u16, Option<u16>, Vec<u8>)> = Vec::new();
        let mut sent = BTreeSet::new();
        // a seat that saw every attestation once is through
        let mut done = BTreeSet::new();
        let mut rounds = 0;
        while done.len() < nodes.len() {
            rounds += 1;
            assert!(rounds < 4000, "{t} of {n} stuck");
            let i = pick(nodes.len());
            let me = u16::try_from(i + 1).expect("seat");
            match pick(60) {
                0 => nodes[i].restart(),
                1 => nodes[i].step(true),
                2..=5 => {
                    for (to, f) in nodes[i].frames() {
                        if sent.insert((me, to, f.clone())) {
                            air.push((me, to, f));
                        }
                    }
                }
                6..=12 => nodes[i].step(false),
                _ => {
                    let to_me: Vec<_> =
                        air.iter().filter(|(from, to, _)| *from != me && to.unwrap_or(me) == me).collect();
                    if !to_me.is_empty() {
                        let (from, _, f) = to_me[pick(to_me.len())];
                        nodes[i].receive(&run, *from, f);
                    }
                }
            }
            if nodes[i].attested.len() == usize::from(n) - 1 {
                done.insert(me);
            }
        }
        // one frame of each kind per seat, however often it restarted
        let seats = usize::from(n);
        assert_eq!(sent.len(), seats * 2 + seats * (seats - 1), "{t} of {n}");
        let keys: Vec<KeyShare> = nodes
            .iter()
            .map(|x| {
                let Ok(Stage::Held(h)) = Stage::decode(&x.slot) else { panic!("not held") };
                let last = h.finish();
                KeyShare::decode(last.bytes()).expect("key share")
            })
            .collect();
        assert!(keys.iter().all(|k| k.group() == keys[0].group()));
        signs(&keys, &(n - t + 1..=n).collect::<Vec<_>>());
    }
}

/// (what, a valid encoding, decode then encode).
type Case<'a> = (&'static str, Vec<u8>, Box<dyn Fn(&[u8]) -> Option<Vec<u8>> + 'a>);

fn state_bytes(s: Stage) -> Vec<u8> {
    match s {
        Stage::Dealing(d) => d.me.encode(DEALING_TAG, std::iter::once(&d.own), None),
        Stage::Fixed(f) => f.me.encode(FIXED_TAG, f.frames.values(), None),
        Stage::Held(h) => h.fixed.me.encode(HELD_TAG, h.fixed.frames.values(), Some(h.key.secret())),
    }
    .to_vec()
}

#[test]
fn only_whole_canonical_bytes_decode_and_nothing_panics() {
    let run = run(2, 2, 1);
    let me = fixed(&run, 1).remove(0);
    let sent = round2s(&fixed(&run, 1));
    let mine = held(&run, 1).remove(0);
    let two = held(&run, 1).remove(1);
    let stage = |b: &[u8]| Stage::decode(b).ok().map(state_bytes);
    let yes = |_: u16, _: &[u8], _: &[u8; 64]| true;
    let cases: Vec<Case<'_>> = vec![
        ("round 1", two.round1(), Box::new(|b| Round1::check(&run, 2, b, &yes).ok().map(|f| f.encode()))),
        ("round 2", sent[&2][&1].clone(), Box::new(|b| me.check_round2(2, b).ok().map(|_| b.to_vec()))),
        ("attest", two.attest(sign(2)), Box::new(|b| mine.check_attestation(2, b, &yes).ok().map(|_| b.to_vec()))),
        ("dealing", state_bytes(Stage::Dealing(start(&run, 1, 1))), Box::new(stage)),
        ("fixed", state_bytes(Stage::Fixed(fixed(&run, 1).remove(0))), Box::new(stage)),
        ("held", state_bytes(Stage::Held(held(&run, 1).remove(0))), Box::new(stage)),
        (
            "key share",
            held(&run, 1).remove(0).finish().bytes().to_vec(),
            Box::new(|b| KeyShare::decode(b).ok().map(|k| k.encode().to_vec())),
        ),
    ];
    let mut rng = rng(6);
    for (name, bytes, decode) in &cases {
        assert_eq!(decode(bytes).as_ref(), Some(bytes), "{name}");
        for cut in 0..bytes.len() {
            assert_eq!(decode(&bytes[..cut]), None, "{name} cut at {cut}");
        }
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None, "{name} with a tail");
        for (other, foreign, _) in cases.iter().filter(|(o, ..)| o != name) {
            if stage(foreign).is_none() || stage(bytes).is_none() {
                assert_eq!(decode(foreign), None, "{other} as {name}");
            }
        }
        for at in (0..bytes.len()).step_by(3) {
            let mut b = bytes.clone();
            b[at] ^= 1 << (at % 8);
            if let Some(back) = decode(&b) {
                assert_eq!(back, b, "{name} byte {at}");
            }
        }
        for len in 0..200 {
            let mut junk = vec![0; len];
            rng.fill_bytes(&mut junk);
            let tag = 4 + usize::from(bytes[0]);
            assert_eq!(decode(&junk), None, "{name}");
            assert_eq!(decode(&[&bytes[..tag], &junk].concat()), None, "{name}");
        }
    }
}

#[test]
fn a_state_with_huge_counts_is_refused() {
    let bytes = state_bytes(Stage::Fixed(fixed(&run(2, 3, 1), 1).remove(0)));
    let at = 4 + FIXED_TAG.len() + 4 + CTX_TAG.len() + FIELD + 8 + 4 + FIELD;
    assert_eq!(bytes[at..at + 4], [2, 0, 3, 0]);
    for (t, n) in [(255u16, 255u16), (2, 255), (2, 65535), (65535, 65535), (1, 3), (4, 3), (2, 2), (3, 3)] {
        let mut b = bytes.clone();
        b[at..at + 2].copy_from_slice(&t.to_le_bytes());
        b[at + 2..at + 4].copy_from_slice(&n.to_le_bytes());
        assert!(Stage::decode(&b).is_err(), "{t} of {n}");
    }
}

#[test]
fn a_state_this_build_would_not_compute_is_refused() {
    let run = run(2, 3, 1);
    let mut bytes = state_bytes(Stage::Dealing(start(&run, 1, 1)));
    *bytes.last_mut().expect("seed") ^= 1;
    assert_eq!(Stage::decode(&bytes).err(), Some(DaoKeyError::Recomputed));
}
