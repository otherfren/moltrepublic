// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! What one seat's steps and one record check cost, by size:
//! `cargo test --release -p molt-daokey --test cost -- --ignored --nocapture`.

use std::collections::BTreeMap;
use std::time::Instant;

use molt_daokey::dkg::{attestation_message, check_key_set, Dealing, Fixed, Round1, Run, Stage};
use molt_daokey::{commit, Package};
use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha20Rng;

/// Milliseconds; signatures are the caller's and not in it.
fn timed<T>(what: &str, line: &mut String, f: impl FnOnce() -> T) -> T {
    let from = Instant::now();
    let out = f();
    let us = from.elapsed().as_micros();
    line.push_str(&format!(" {what} {}.{}", us / 1000, us % 1000 / 100));
    out
}

fn yes(_: u16, _: &[u8], _: &[u8; 64]) -> bool {
    true
}

#[ignore = "a measurement"]
#[test]
fn steps_and_checks_by_size() {
    for (t, n) in [(2, 3), (3, 5), (6, 10), (11, 20), (20, 20), (21, 40), (40, 40), (33, 64), (64, 64), (51, 100), (100, 100)] {
        let mut line = String::new();
        let mut rng = ChaCha20Rng::from_seed([1; 32]);
        let run = Run::new([1; 32], 1, 1, [2; 32], t, n, [3; 32]).expect("a run");
        let sign = |_: &[u8]| [0; 64];
        let own = timed("start", &mut line, || Dealing::start(run.clone(), 1, &mut rng, sign).expect("deals")).stored();
        let dealt: Vec<_> = (2..=n).map(|s| Dealing::start(run.clone(), s, &mut rng, sign).expect("deals").stored()).collect();
        let frames: BTreeMap<u16, Vec<u8>> =
            std::iter::once(&own).chain(&dealt).map(|d| (d.seat(), d.round1())).collect();
        let check = |s: u16| Round1::check(&run, s, &frames[&s], &yes).expect("good");
        timed("round1", &mut line, || check(2));
        let round1: BTreeMap<u16, Round1> = (1..=n).map(|s| (s, check(s))).collect();
        let but = |s: u16| round1.iter().filter(|(k, _)| **k != s).map(|(k, v)| (*k, v.clone())).collect();
        let others = but(1);
        let own = timed("fix", &mut line, || own.fix(&others).map_err(|e| e.error).expect("fixes")).stored();
        let fix = |d: Dealing| -> Fixed { let o = but(d.seat()); d.fix(&o).map_err(|e| e.error).expect("fixes").stored() };
        let sent: BTreeMap<u16, _> = dealt.into_iter().map(|d| (d.seat(), fix(d).round2().expect("seals"))).collect();
        timed("round2", &mut line, || own.check_round2(2, &sent[&2][&1]).expect("good"));
        let got = sent.iter().map(|(s, all)| (*s, own.check_round2(*s, &all[&1]).expect("good"))).collect();
        let next = timed("hold", &mut line, || own.hold(&got).map_err(|e| e.error).expect("holds"));
        let bytes = next.bytes().to_vec();
        let held = next.stored();
        let Stage::Held(again) = timed("reopen", &mut line, || Stage::decode(&bytes).expect("reads")) else { panic!("held") };
        let (commitment, transcript) = (held.commitment().to_vec(), *held.transcript());
        assert!(!attestation_message(&run, &transcript, &commitment).is_empty());
        let attest = vec![[0; 64]; usize::from(n)];
        timed("record", &mut line, || check_key_set(&run, &transcript, &commitment, &attest, &yes).expect("good"));
        let key = timed("finish", &mut line, || again.finish().stored());
        let (_nonce, own) = timed("commit", &mut line, || commit(&key, [3; 32], b"text", &mut rng).expect("commits"));
        assert!(Package::new(&[(1, own)].into()).is_ok() || t > 1);
        println!("t={t} n={n} ms:{line}");
    }
}
