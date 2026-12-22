// SPDX-License-Identifier: GPL-3.0-or-later
#![no_main]
//! Group bytes into a live member: `^` mutations of a real frame.
use libfuzzer_sys::fuzz_target;
use molt_net::MlsMember;
use std::sync::OnceLock;

fn setup() -> &'static (Vec<u8>, Vec<u8>) {
    static S: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    S.get_or_init(|| {
        let key = |b| molt_storage::SigningKey::from_bytes(&[b; 32]);
        let mut a = MlsMember::new(&key(1), "a").expect("a");
        a.create_group().expect("group");
        let mut b = MlsMember::new(&key(2), "b").expect("b");
        let w = a.add_members(&[b.key_package().expect("kp")]).expect("add").expect("welcome");
        b.join_from_welcome(&w).expect("join");
        (b.snapshot().expect("snapshot"), a.encrypt(b"hello").expect("frame"))
    })
}

fuzz_target!(|data: &[u8]| {
    let (snap, frame) = setup();
    let mut m = MlsMember::restore(snap).expect("restore");
    let _ = m.decrypt(data);
    let mut mutated = frame.clone();
    for (x, d) in mutated.iter_mut().zip(data) {
        *x ^= d;
    }
    let _ = m.decrypt(&mutated);
    let _ = MlsMember::restore(data);
});
