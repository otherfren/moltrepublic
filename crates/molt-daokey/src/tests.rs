// SPDX-License-Identifier: GPL-3.0-or-later
//! Keys come from the library's trusted dealer, which only tests may use.

use std::collections::BTreeMap;

use frost_ed25519::keys::{generate_with_dealer, IdentifierList, SigningShare, VerifyingShare};
use frost_ed25519::Identifier;
use rand_chacha::rand_core::{CryptoRng, RngCore, SeedableRng};
use rand_chacha::ChaCha20Rng;

use crate::sign::strict;
use crate::*;

const MSG: &[u8] = b"we agree";
const S1: [u8; 32] = [1; 32];
const S2: [u8; 32] = [2; 32];

fn rng(seed: u8) -> ChaCha20Rng {
    ChaCha20Rng::from_seed([seed; 32])
}

fn array<const N: usize>(v: &[u8]) -> [u8; N] {
    v.try_into().expect("length")
}

fn dealt(t: u16, n: u16) -> Vec<KeyShare> {
    let (secret, public) = generate_with_dealer(n, t, IdentifierList::Default, rng(9)).expect("dealer");
    let id = |seat: u16| Identifier::try_from(seat).expect("seat");
    let shares = (1..=n).map(|i| array(&public.verifying_shares()[&id(i)].serialize().expect("point"))).collect();
    let key = array(&public.verifying_key().serialize().expect("point"));
    let group = GroupPublic::new(t, key, shares).expect("group");
    (1..=n)
        .map(|i| KeyShare::new(group.clone(), i, &array(&secret[&id(i)].signing_share().serialize())).expect("share"))
        .collect()
}

struct Round {
    nonces: BTreeMap<u16, OnceNonce>,
    commitments: BTreeMap<u16, Commitment>,
}

fn round1(keys: &[KeyShare], seats: &[u16], session: [u8; 32], message: &[u8], seed: u8) -> Round {
    let mut rng = rng(seed);
    let mut out = Round { nonces: BTreeMap::new(), commitments: BTreeMap::new() };
    for s in seats {
        let (n, c) = commit(&keys[usize::from(*s) - 1], session, message, &mut rng).expect("commit");
        out.nonces.insert(*s, n);
        out.commitments.insert(*s, c);
    }
    out
}

fn shares(keys: &[KeyShare], nonces: BTreeMap<u16, OnceNonce>, package: &Package, message: &[u8]) -> BTreeMap<u16, SigShare> {
    nonces
        .into_iter()
        .map(|(s, n)| (s, n.sign(&keys[usize::from(s) - 1], message, package).expect("share")))
        .collect()
}

/// Seats 1 to 3 of a 3-of-5 group, through both rounds.
fn signed() -> (Vec<KeyShare>, Package, BTreeMap<u16, SigShare>) {
    let keys = dealt(3, 5);
    let r = round1(&keys, &[1, 2, 3], S1, MSG, 1);
    let package = Package::new(&r.commitments).expect("package");
    let s = shares(&keys, r.nonces, &package, MSG);
    (keys, package, s)
}

mod rfc9591 {
    use super::*;

    /// RFC 9591, appendix E.1, copied by script from the published text.
    const VECTORS: &[(&str, &str)] = &[
        ("group_public_key", "15d21ccd7ee42959562fc8aa63224c8851fb3ec85a3faf66040d380fb9738673"),
        ("message", "74657374"),
        ("P1 participant_share", "929dcc590407aae7d388761cddb0c0db6f5627aea8e217f4a033f2ec83d93509"),
        ("P2 participant_share", "a91e66e012e4364ac9aaa405fcafd370402d9859f7b6685c07eed76bf409e80d"),
        ("P3 participant_share", "d3cb090a075eb154e82fdb4b3cb507f110040905468bb9c46da8bdea643a9a02"),
        ("P1 hiding_nonce_randomness", "0fd2e39e111cdc266f6c0f4d0fd45c947761f1f5d3cb583dfcb9bbaf8d4c9fec"),
        ("P1 binding_nonce_randomness", "69cd85f631d5f7f2721ed5e40519b1366f340a87c2f6856363dbdcda348a7501"),
        ("P1 hiding_nonce", "812d6104142944d5a55924de6d49940956206909f2acaeedecda2b726e630407"),
        ("P1 binding_nonce", "b1110165fc2334149750b28dd813a39244f315cff14d4e89e6142f262ed83301"),
        ("P1 hiding_nonce_commitment", "b5aa8ab305882a6fc69cbee9327e5a45e54c08af61ae77cb8207be3d2ce13de3"),
        ("P1 binding_nonce_commitment", "67e98ab55aa310c3120418e5050c9cf76cf387cb20ac9e4b6fdb6f82a469f932"),
        ("P1 sig_share", "001719ab5a53ee1a12095cd088fd149702c0720ce5fd2f29dbecf24b7281b603"),
        ("P3 hiding_nonce_randomness", "86d64a260059e495d0fb4fcc17ea3da7452391baa494d4b00321098ed2a0062f"),
        ("P3 binding_nonce_randomness", "13e6b25afb2eba51716a9a7d44130c0dbae0004a9ef8d7b5550c8a0e07c61775"),
        ("P3 hiding_nonce", "c256de65476204095ebdc01bd11dc10e57b36bc96284595b8215222374f99c0e"),
        ("P3 binding_nonce", "243d71944d929063bc51205714ae3c2218bd3451d0214dfb5aeec2a90c35180d"),
        ("P3 hiding_nonce_commitment", "cfbdb165bd8aad6eb79deb8d287bcc0ab6658ae57fdcc98ed12c0669e90aec91"),
        ("P3 binding_nonce_commitment", "7487bc41a6e712eea2f2af24681b58b1cf1da278ea11fe4e8b78398965f13552"),
        ("P3 sig_share", "bd86125de990acc5e1f13781d8e32c03a9bbd4c53539bbc106058bfd14326007"),
        ("sig", "36282629c383bb820a88b71cae937d41f2f2adfcc3d02e55507e2fb9e2dd3cbebd9d2b0844e49ae0f3fa935161e1419aab7b47d21a37ebeae1f17d4987b3160b"),
    ];

    fn v(name: &str) -> Vec<u8> {
        let (_, hex) = VECTORS.iter().find(|(k, _)| *k == name).expect("vector");
        hex::decode(hex).expect("hex")
    }

    /// Hands out the vector's nonce randomness.
    struct Fixed(Vec<u8>);

    impl RngCore for Fixed {
        fn next_u32(&mut self) -> u32 {
            unreachable!()
        }
        fn next_u64(&mut self) -> u64 {
            unreachable!()
        }
        fn fill_bytes(&mut self, dst: &mut [u8]) {
            let rest = self.0.split_off(dst.len());
            dst.copy_from_slice(&self.0);
            self.0 = rest;
        }
        fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), rand_core::Error> {
            self.fill_bytes(dst);
            Ok(())
        }
    }

    impl CryptoRng for Fixed {}

    #[test]
    fn rfc9591_vectors_pass() {
        let secret = |i: u16| array::<32>(&v(&format!("P{i} participant_share")));
        let public = (1..=3)
            .map(|i| {
                let s = SigningShare::deserialize(&secret(i)).expect("share");
                array(&VerifyingShare::from(s).serialize().expect("point"))
            })
            .collect();
        let group = GroupPublic::new(2, array(&v("group_public_key")), public).expect("group");
        let message = v("message");
        let mut nonces = BTreeMap::new();
        let mut commitments = BTreeMap::new();
        for i in [1, 3] {
            let key = KeyShare::new(group.clone(), i, &secret(i)).expect("key");
            let mut random = v(&format!("P{i} hiding_nonce_randomness"));
            random.extend(v(&format!("P{i} binding_nonce_randomness")));
            let (nonce, c) = commit(&key, S1, &message, &mut Fixed(random)).expect("commit");
            assert_eq!(nonce.bytes()[0].to_vec(), v(&format!("P{i} hiding_nonce")));
            assert_eq!(nonce.bytes()[1].to_vec(), v(&format!("P{i} binding_nonce")));
            assert_eq!(c.points.hiding.to_vec(), v(&format!("P{i} hiding_nonce_commitment")));
            assert_eq!(c.points.binding.to_vec(), v(&format!("P{i} binding_nonce_commitment")));
            nonces.insert(i, (key, nonce));
            commitments.insert(i, c);
        }
        let package = Package::new(&commitments).expect("package");
        let mut shares = BTreeMap::new();
        for (i, (key, nonce)) in nonces {
            let s = nonce.sign(&key, &message, &package).expect("share");
            assert_eq!(s.scalar.to_vec(), v(&format!("P{i} sig_share")));
            shares.insert(i, s);
        }
        let sig = aggregate(&group, &message, &package, &shares).expect("signature");
        assert_eq!(sig.as_bytes().to_vec(), v("sig"));
    }
}

#[test]
fn a_result_passes_verify_strict() {
    let (keys, package, s) = signed();
    let group = keys[0].group();
    let sig = aggregate(group, MSG, &package, &s).expect("signature");
    assert!(verify(group.key(), MSG, &sig));
    assert!(!verify(group.key(), b"other", &sig));
    let dalek = ed25519_dalek::VerifyingKey::from_bytes(group.key()).expect("key");
    dalek.verify_strict(MSG, &ed25519_dalek::Signature::from_bytes(sig.as_bytes())).expect("strict");
}

#[test]
fn verification_is_strict() {
    // identity key, identity R, s = 0: the plain check takes it for any message
    let mut identity = [0u8; 32];
    identity[0] = 1;
    let mut sig = [0u8; 64];
    sig[0] = 1;
    let key = ed25519_dalek::VerifyingKey::from_bytes(&identity).expect("key");
    ed25519_dalek::Verifier::verify(&key, MSG, &ed25519_dalek::Signature::from_bytes(&sig)).expect("the plain check is lax");
    assert!(!strict(&identity, MSG, &sig));
}

#[test]
fn every_signer_subset_signs_and_every_smaller_one_is_refused() {
    for n in 2..=5u16 {
        for t in 2..=n {
            let keys = dealt(t, n);
            let group = keys[0].group();
            for mask in 1u16..(1 << n) {
                let seats: Vec<u16> = (1..=n).filter(|s| mask & (1 << (s - 1)) != 0).collect();
                let r = round1(&keys, &seats, S1, MSG, 3);
                if seats.len() < 2 {
                    assert_eq!(Package::new(&r.commitments), Err(DaoKeyError::TooFew));
                    continue;
                }
                let package = Package::new(&r.commitments).expect("package");
                if seats.len() < usize::from(t) {
                    for (s, nonce) in r.nonces {
                        assert_eq!(nonce.sign(&keys[usize::from(s) - 1], MSG, &package), Err(DaoKeyError::TooFew));
                    }
                    assert_eq!(aggregate(group, MSG, &package, &BTreeMap::new()), Err(DaoKeyError::TooFew));
                    continue;
                }
                let s = shares(&keys, r.nonces, &package, MSG);
                let sig = aggregate(group, MSG, &package, &s).unwrap_or_else(|e| panic!("{t} of {n}, {seats:?}: {e}"));
                assert!(verify(group.key(), MSG, &sig));
            }
        }
    }
}

#[test]
fn all_of_six_and_seven_sign_only_together() {
    for n in [6, 7] {
        let keys = dealt(n, n);
        let all: Vec<u16> = (1..=n).collect();
        let r = round1(&keys, &all, S1, MSG, 3);
        let package = Package::new(&r.commitments).expect("package");
        let s = shares(&keys, r.nonces, &package, MSG);
        let group = keys[0].group();
        assert!(verify(group.key(), MSG, &aggregate(group, MSG, &package, &s).expect("signature")));

        let mut r = round1(&keys, &all[1..], S1, MSG, 4);
        let package = Package::new(&r.commitments).expect("package");
        assert_eq!(r.nonces.remove(&2).expect("nonce").sign(&keys[1], MSG, &package), Err(DaoKeyError::TooFew));
    }
}

#[test]
fn a_bad_share_names_its_seat() {
    let (keys, package, good) = signed();
    let group = keys[0].group();
    let mut one = [0u8; 32];
    one[0] = 1;
    let bad = |seats: &[u16]| {
        let mut s = good.clone();
        for b in seats {
            s.insert(*b, SigShare { session: S1, package: package.hash(), scalar: one });
        }
        aggregate(group, MSG, &package, &s)
    };
    assert_eq!(bad(&[2]), Err(DaoKeyError::BadShares(vec![2])));
    assert_eq!(bad(&[1, 3]), Err(DaoKeyError::BadShares(vec![1, 3])));
    assert_eq!(bad(&[1, 2, 3]), Err(DaoKeyError::BadShares(vec![1, 2, 3])));

    // swapped shares add up to the same valid signature; one by one each is bad
    let mut s = good.clone();
    s.insert(1, good[&2].clone());
    s.insert(2, good[&1].clone());
    assert!(verify(group.key(), MSG, &aggregate(group, MSG, &package, &s).expect("signature")));
    assert_eq!(check_share(group, MSG, &package, 1, &s[&1]), Err(DaoKeyError::BadShares(vec![1])));
    assert_eq!(check_share(group, MSG, &package, 2, &s[&2]), Err(DaoKeyError::BadShares(vec![2])));

    for (seat, share) in &good {
        assert_eq!(check_share(group, MSG, &package, *seat, share), Ok(()));
    }
    let forged = SigShare { session: S1, package: package.hash(), scalar: one };
    assert_eq!(check_share(group, MSG, &package, 2, &forged), Err(DaoKeyError::BadShares(vec![2])));
    assert_eq!(check_share(group, MSG, &package, 4, &forged), Err(DaoKeyError::Seat(4)));
}

#[test]
fn two_packages_blame_no_honest_seat() {
    let keys = dealt(2, 3);
    let group = keys[0].group();
    let mut r = round1(&keys, &[1, 2, 3], S1, MSG, 1);
    let of = |seats: [u16; 2]| {
        Package::new(&seats.iter().map(|s| (*s, r.commitments[s].clone())).collect()).expect("package")
    };
    // seat 2 is in both, so each package holds its own commitment
    let (a, b) = (of([1, 2]), of([2, 3]));
    assert_ne!(a.hash(), b.hash());
    let mut sign = |seat: u16, p: &Package| {
        r.nonces.remove(&seat).expect("nonce").sign(&keys[usize::from(seat) - 1], MSG, p).expect("share")
    };
    let (one, two) = (sign(1, &a), sign(2, &b));
    let both = BTreeMap::from([(1, one.clone()), (2, two.clone())]);
    assert_eq!(aggregate(group, MSG, &a, &both), Err(DaoKeyError::OtherPackage));
    assert_eq!(check_share(group, MSG, &a, 2, &two), Err(DaoKeyError::OtherPackage));
    assert_eq!(check_share(group, MSG, &b, 2, &two), Ok(()));
    assert_eq!(check_share(group, MSG, &a, 1, &one), Ok(()));

    // a bad share over the package it names is still the seat's
    let mut bad = two;
    bad.package = a.hash();
    let both = BTreeMap::from([(1, one), (2, bad.clone())]);
    assert_eq!(aggregate(group, MSG, &a, &both), Err(DaoKeyError::BadShares(vec![2])));
    assert_eq!(check_share(group, MSG, &a, 2, &bad), Err(DaoKeyError::BadShares(vec![2])));
}

#[test]
fn aggregation_takes_exactly_the_packages_shares() {
    let (keys, package, good) = signed();
    let group = keys[0].group();
    let with = |f: &dyn Fn(&mut BTreeMap<u16, SigShare>)| {
        let mut s = good.clone();
        f(&mut s);
        aggregate(group, MSG, &package, &s)
    };
    let one = good[&1].clone();
    assert_eq!(with(&|s| s.retain(|seat, _| *seat != 2)), Err(DaoKeyError::MissingShare(2)));
    // seat 4 is in the group but not in the package, seat 6 in neither
    assert_eq!(with(&|s| s.extend([(4, one.clone())])), Err(DaoKeyError::Seat(4)));
    assert_eq!(with(&|s| s.extend([(6, one.clone())])), Err(DaoKeyError::Seat(6)));
    assert_eq!(with(&|s| s.extend([(0, one.clone())])), Err(DaoKeyError::Seat(0)));
    assert_eq!(with(&|s| s.get_mut(&3).expect("3").session = S2), Err(DaoKeyError::Session));
    assert_eq!(aggregate(group, b"other", &package, &good), Err(DaoKeyError::Digest));

    let mut foreign = package.clone();
    let points = foreign.signers[&3];
    foreign.signers.insert(6, points);
    let mut s = good.clone();
    s.insert(6, one.clone());
    assert_eq!(aggregate(group, MSG, &foreign, &s), Err(DaoKeyError::Seat(6)));
}

#[test]
fn a_changed_package_gets_no_share() {
    let keys = dealt(3, 5);
    let seats = [1, 2, 3];
    // the same seat's commitment from another draw
    let other = round1(&keys, &seats, S1, MSG, 2).commitments;
    let sign = |change: &dyn Fn(&mut Package), key: &KeyShare, message: &[u8]| {
        let mut r = round1(&keys, &seats, S1, MSG, 1);
        let mut package = Package::new(&r.commitments).expect("package");
        change(&mut package);
        r.nonces.remove(&1).expect("nonce").sign(key, message, &package)
    };
    let me = &keys[0];
    assert!(sign(&|_| (), me, MSG).is_ok());
    assert_eq!(sign(&|p| p.session = S2, me, MSG), Err(DaoKeyError::Session));
    assert_eq!(sign(&|p| p.digest = digest(b"other").expect("short"), me, MSG), Err(DaoKeyError::Digest));
    assert_eq!(sign(&|_| (), me, b"other"), Err(DaoKeyError::Digest));
    assert_eq!(sign(&|p| p.digest = digest(b"other").expect("short"), me, b"other"), Err(DaoKeyError::Digest));

    let own = |f: &dyn Fn(&mut Package)| assert_eq!(sign(f, me, MSG), Err(DaoKeyError::Commitment));
    own(&|p| p.signers.extend([(1, other[&1].points)]));
    own(&|p| p.signers.get_mut(&1).expect("1").binding = other[&1].points.binding);
    own(&|p| p.signers.get_mut(&1).expect("1").hiding = other[&1].points.hiding);
    own(&|p| {
        let mine = p.signers.remove(&1).expect("1");
        p.signers.insert(4, mine);
    });
    own(&|p| {
        let (a, b) = (p.signers[&1], p.signers[&2]);
        p.signers.insert(1, b);
        p.signers.insert(2, a);
    });

    assert_eq!(sign(&|p| p.signers.extend([(6, other[&2].points)]), me, MSG), Err(DaoKeyError::Seat(6)));
    assert_eq!(sign(&|p| p.signers.retain(|s, _| *s != 2), me, MSG), Err(DaoKeyError::TooFew));
}

#[test]
fn a_nonce_serves_only_its_key() {
    let keys = dealt(2, 3);
    let (secret, public) = generate_with_dealer(3, 2, IdentifierList::Default, rng(8)).expect("dealer");
    let id = |i: u16| Identifier::try_from(i).expect("seat");
    let group = GroupPublic::new(
        2,
        array(&public.verifying_key().serialize().expect("point")),
        (1..=3).map(|i| array(&public.verifying_shares()[&id(i)].serialize().expect("point"))).collect(),
    )
    .expect("group");
    let stranger = KeyShare::new(group, 1, &array(&secret[&id(1)].signing_share().serialize())).expect("share");
    for key in [&keys[1], &stranger] {
        let mut r = round1(&keys, &[1, 2], S1, MSG, 1);
        let package = Package::new(&r.commitments).expect("package");
        assert_eq!(r.nonces.remove(&1).expect("nonce").sign(key, MSG, &package), Err(DaoKeyError::Key));
    }
}

#[test]
fn a_package_takes_one_session_one_message_and_real_seats() {
    let keys = dealt(2, 3);
    let base = round1(&keys, &[1, 2], S1, MSG, 1).commitments;
    let with = |seat: u16, c: Commitment| {
        let mut all = base.clone();
        all.insert(seat, c);
        Package::new(&all)
    };
    let of = |session, message| round1(&keys, &[3], session, message, 2).commitments[&3].clone();
    assert!(with(3, of(S1, MSG)).is_ok());
    assert_eq!(with(3, of(S2, MSG)), Err(DaoKeyError::Session));
    assert_eq!(with(3, of(S1, b"other")), Err(DaoKeyError::Digest));
    assert_eq!(with(0, of(S1, MSG)), Err(DaoKeyError::Seat(0)));
    assert_eq!(with(256, of(S1, MSG)), Err(DaoKeyError::Seat(256)));
    assert_eq!(Package::new(&BTreeMap::new()), Err(DaoKeyError::TooFew));
}

#[test]
fn a_share_must_fit_its_seat() {
    let keys = dealt(2, 3);
    let group = keys[0].group().clone();
    let one = keys[0].secret_bytes();
    assert!(KeyShare::new(group.clone(), 1, &one).is_ok());
    assert_eq!(KeyShare::new(group.clone(), 2, &one).err(), Some(DaoKeyError::Share));
    assert_eq!(KeyShare::new(group.clone(), 1, &[0; 32]).err(), Some(DaoKeyError::Share));
    assert_eq!(KeyShare::new(group.clone(), 1, &[0xff; 32]).err(), Some(DaoKeyError::Share));
    assert_eq!(KeyShare::new(group.clone(), 0, &one).err(), Some(DaoKeyError::Seat(0)));
    assert_eq!(KeyShare::new(group, 4, &one).err(), Some(DaoKeyError::Seat(4)));
}

#[test]
fn thresholds_are_checked() {
    let g = dealt(2, 3)[0].group().clone();
    let s = *g.share(1).expect("1");
    let new = |t: u16, n: usize| GroupPublic::new(t, *g.key(), vec![s; n]).err();
    for (t, n) in [(2, 2), (2, 3), (3, 3), (2, 255), (255, 255)] {
        assert_eq!(new(t, n), None, "{t} of {n}");
    }
    for (t, n) in [(0, 3), (1, 1), (1, 3), (4, 3), (3, 2), (2, 1), (2, 0), (2, 256), (2, 65536), (2, 65539)] {
        assert_eq!(new(t, n), Some(DaoKeyError::Threshold), "{t} of {n}");
    }
}

fn identity() -> [u8; 32] {
    let mut b = [0u8; 32];
    b[0] = 1;
    b
}

/// Encodings no layout may take for a point.
fn bad_points() -> Vec<(&'static str, [u8; 32])> {
    let mut id_signed = identity();
    id_signed[31] = 0x80;
    // y = p + 1, the identity again
    let mut noncanonical = [0xff; 32];
    noncanonical[0] = 0xee;
    noncanonical[31] = 0x7f;
    // y = -1, order 2
    let mut order2 = [0xff; 32];
    order2[0] = 0xec;
    order2[31] = 0x7f;
    // y = 2 is not on the curve
    let mut off = [0u8; 32];
    off[0] = 2;
    vec![
        ("identity", identity()),
        ("identity, sign bit", id_signed),
        ("identity, y >= p", noncanonical),
        ("order 2", order2),
        ("order 4", [0; 32]),
        ("off the curve", off),
        ("mixed order", mixed()),
    ]
}

/// `B + (0, -1)` = `(-x, -y)` of the base point.
fn mixed() -> [u8; 32] {
    // p - 4/5, sign of -x = 1
    array(&hex::decode("9599999999999999999999999999999999999999999999999999999999999999").expect("hex"))
}

#[test]
fn an_identity_group_key_is_refused() {
    let g = dealt(2, 3)[0].group().clone();
    let shares: Vec<[u8; 32]> = (1..=3).map(|i| *g.share(i).expect("seat")).collect();
    for (what, p) in bad_points() {
        assert_eq!(GroupPublic::new(2, p, shares.clone()).err(), Some(DaoKeyError::GroupKey), "{what}");
        let mut s = shares.clone();
        s[1] = p;
        assert_eq!(GroupPublic::new(2, *g.key(), s).err(), Some(DaoKeyError::Layout("point")), "{what}");
    }
    let mut bytes = g.encode();
    let at = 4 + b"molt-dao-public-v1".len() + 4 + 4;
    bytes[at..at + 32].copy_from_slice(&identity());
    assert_eq!(GroupPublic::decode(&bytes), Err(DaoKeyError::GroupKey));
}

mod layouts {
    use super::*;

    type Decoder = fn(&[u8]) -> Option<Vec<u8>>;

    /// (name, a valid encoding, decode then encode).
    fn all() -> Vec<(&'static str, Vec<u8>, Decoder)> {
        let (keys, package, s) = signed();
        let group = keys[0].group();
        let c = round1(&keys, &[1], S1, MSG, 1).commitments[&1].clone();
        let sig = aggregate(group, MSG, &package, &s).expect("signature");
        vec![
            ("public", group.encode(), |b| GroupPublic::decode(b).ok().map(|x| x.encode())),
            ("commit", c.encode(), |b| Commitment::decode(b).ok().map(|x| x.encode())),
            ("package", package.encode(), |b| Package::decode(b).ok().map(|x| x.encode())),
            ("share", s[&1].encode(), |b| SigShare::decode(b).ok().map(|x| x.encode())),
            ("sig", sig.encode(), |b| Signature::decode(b).ok().map(|x| x.encode())),
        ]
    }

    fn head(tag: &str) -> Vec<u8> {
        head_of(tag.as_bytes())
    }

    fn head_of(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        molt_core::put_bytes(&mut out, bytes);
        out
    }

    #[test]
    fn the_bytes_are_as_documented() {
        let (keys, package, s) = signed();
        let group = keys[0].group();
        let l = |b: &[u8]| [&[u8::try_from(b.len()).expect("short"), 0, 0, 0], b].concat();
        let d = digest(MSG).expect("short");

        let mut want = [head("molt-dao-public-v1"), vec![3, 0, 5, 0], l(group.key())].concat();
        (1..=5).for_each(|i| want.extend(l(group.share(i).expect("seat"))));
        assert_eq!(group.encode(), want);

        let c = round1(&keys, &[1], S1, MSG, 1).commitments[&1].clone();
        let want = [head("molt-dao-commit-v1"), l(&S1), l(&d), l(&c.points.hiding), l(&c.points.binding)].concat();
        assert_eq!(c.encode(), want);

        let mut want = [head("molt-dao-package-v1"), l(&S1), l(&d), vec![3, 0, 0, 0]].concat();
        for (i, p) in &package.signers {
            want.extend([i.to_le_bytes().to_vec(), l(&p.hiding), l(&p.binding)].concat());
        }
        assert_eq!(package.encode(), want);

        assert_eq!(s[&1].encode(), [head("molt-dao-share-v1"), l(&S1), l(&package.hash()), l(&s[&1].scalar)].concat());
        let sig = aggregate(group, MSG, &package, &s).expect("signature");
        assert_eq!(sig.encode(), [head("molt-dao-sig-v1"), l(sig.as_bytes())].concat());
    }

    #[test]
    fn the_digest_is_pinned() {
        assert_eq!(hex::encode(digest(b"test").expect("short")), "6ca834f28b6c980ef8caf436a97012b33fbe4ead468fcff86efe23c4e517a778");
    }

    #[test]
    fn the_package_hash_is_pinned() {
        let (_, package, _) = signed();
        let pre = [head("molt-dao-package-hash-v1"), head_of(&package.encode())].concat();
        assert_eq!(package.hash(), <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(pre)));
    }

    #[test]
    fn they_round_trip() {
        for (name, bytes, decode) in all() {
            assert_eq!(decode(&bytes).as_ref(), Some(&bytes), "{name}");
        }
    }

    #[test]
    fn only_the_whole_encoding_decodes() {
        let all = all();
        for (name, bytes, decode) in &all {
            for cut in 0..bytes.len() {
                assert_eq!(decode(&bytes[..cut]), None, "{name} cut at {cut}");
            }
            assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None, "{name} with a tail");
            for (other, foreign, _) in all.iter().filter(|(o, ..)| o != name) {
                assert_eq!(decode(foreign), None, "{other} as {name}");
            }
        }
    }

    #[test]
    fn a_flipped_bit_in_any_byte_is_refused_or_kept() {
        for (name, bytes, decode) in all() {
            for bit in (0..bytes.len()).map(|byte| byte * 8 + byte % 8) {
                let mut b = bytes.clone();
                b[bit / 8] ^= 1 << (bit % 8);
                if let Some(back) = decode(&b) {
                    assert_eq!(back, b, "{name} bit {bit}");
                }
            }
        }
    }

    #[test]
    fn no_input_panics() {
        let mut rng = rng(5);
        let all = all();
        let mut taken = 0;
        for round in 0..600usize {
            let mut junk = vec![0u8; round % 300];
            rng.fill_bytes(&mut junk);
            for (name, bytes, decode) in &all {
                // junk alone, behind a valid tag, and written into a valid encoding
                let tag = 4 + usize::from(bytes[0]);
                let mut patched = bytes.clone();
                let at = (usize::try_from(rng.next_u32()).expect("usize")) % patched.len();
                let len = (round % 9).min(patched.len() - at).min(junk.len());
                patched[at..at + len].copy_from_slice(&junk[..len]);
                for input in [junk.clone(), [&bytes[..tag], &junk].concat(), patched] {
                    if let Some(back) = decode(&input) {
                        assert_eq!(back, input, "{name}");
                        taken += 1;
                    }
                }
            }
        }
        assert!(taken > 0);
    }

    #[test]
    fn a_huge_count_is_refused_before_anything_is_read() {
        let (_, package, _) = signed();
        let at = head("molt-dao-package-v1").len() + 2 * 36;
        for count in [0u32, 1, 2, 4, 255, 256, 65_535, 65_539, u32::MAX] {
            let mut b = package.encode();
            b[at..at + 4].copy_from_slice(&count.to_le_bytes());
            assert!(Package::decode(&b).is_err(), "{count}");
        }
        for t_n in [[2, 0, 0xff, 0], [2, 0, 0xff, 0xff], [1, 0, 5, 0], [6, 0, 5, 0]] {
            let b = [head("molt-dao-public-v1"), t_n.to_vec(), vec![32, 0, 0, 0], vec![0; 32]].concat();
            assert!(GroupPublic::decode(&b).is_err(), "{t_n:?}");
        }
    }

    #[test]
    fn seats_ascend_and_exist() {
        let (_, package, _) = signed();
        let at = head("molt-dao-package-v1").len() + 2 * 36 + 4;
        let seat = |entry: usize, seat: u16| {
            let mut b = package.encode();
            let o = at + entry * 74;
            b[o..o + 2].copy_from_slice(&seat.to_le_bytes());
            Package::decode(&b)
        };
        assert!(seat(2, 255).is_ok());
        for (entry, s) in [(0, 0), (1, 1), (0, 2), (2, 1), (2, 256)] {
            assert_eq!(seat(entry, s), Err(DaoKeyError::Layout("seat")), "entry {entry} = {s}");
        }
    }

    #[test]
    fn points_and_scalars_are_canonical() {
        let (keys, package, s) = signed();
        let c = round1(&keys, &[1], S1, MSG, 1).commitments[&1].encode();
        let p = package.encode();
        let sig = aggregate(keys[0].group(), MSG, &package, &s).expect("signature").encode();
        let put = |base: &[u8], at: usize, v: &[u8; 32]| {
            let mut b = base.to_vec();
            b[at..at + 32].copy_from_slice(v);
            b
        };
        for (what, v) in bad_points() {
            let refused = Some(DaoKeyError::Layout("point"));
            for back in [32, 68] {
                assert_eq!(Commitment::decode(&put(&c, c.len() - back, &v)).err(), refused, "{what}");
                assert_eq!(Package::decode(&put(&p, p.len() - back, &v)).err(), refused, "{what}");
            }
            assert_eq!(Signature::decode(&put(&sig, sig.len() - 64, &v)).err(), refused, "{what}");
        }
        // the group order l, and l + 1
        let l = "edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010";
        let mut order: [u8; 32] = array(&hex::decode(l).expect("hex"));
        for _ in 0..2 {
            let share = s[&1].encode();
            let refused = Some(DaoKeyError::Layout("scalar"));
            assert_eq!(SigShare::decode(&put(&share, share.len() - 32, &order)).err(), refused);
            assert_eq!(Signature::decode(&put(&sig, sig.len() - 32, &order)).err(), refused);
            order[0] += 1;
        }
    }
}

#[test]
fn a_share_prints_no_secret() {
    let key = dealt(2, 3).remove(0);
    let secret = format!("{:?}", key.secret_bytes());
    assert!(!format!("{:?}", key.encode()).contains(secret.trim_matches(['[', ']'])));
}

#[test]
fn a_package_holds_the_whole_commitment() {
    let keys = dealt(2, 3);
    let c = round1(&keys, &[1, 2], S1, MSG, 1).commitments;
    let package = Package::new(&c).expect("package");
    assert!(package.holds(1, &c[&1]));
    assert!(!package.holds(1, &Commitment { session: S2, ..c[&1].clone() }));
    assert!(!package.holds(1, &Commitment { digest: S2, ..c[&1].clone() }));
}

#[test]
fn a_nonce_signs_with_its_own_share_only() {
    let keys = dealt(2, 3);
    let mut r = round1(&keys, &[1, 2], S1, MSG, 1);
    let package = Package::new(&r.commitments).expect("package");
    // the same key and seat, seat 2's share
    let group = keys[0].group();
    let public = |s: u16| *group.share(s).expect("seat");
    let mixed = GroupPublic::new(2, *group.key(), vec![public(2), public(2), public(3)]).expect("group");
    let other = KeyShare::new(mixed, 1, &keys[1].secret_bytes()).expect("fits its own group");
    let got = r.nonces.remove(&1).expect("nonce").sign(&other, MSG, &package);
    assert_eq!(got.err(), Some(DaoKeyError::Key));
}

#[test]
fn a_message_has_a_limit() {
    let keys = dealt(2, 3);
    let long = vec![0; MESSAGE_MAX + 1];
    let to = |m: &[u8]| commit(&keys[0], S1, m, &mut rng(1)).map(drop);
    assert_eq!(to(&long[1..]), Ok(()));
    assert_eq!(to(&long), Err(DaoKeyError::TooLong));
    assert_eq!(digest(&long), Err(DaoKeyError::TooLong));
}
