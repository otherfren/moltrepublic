// SPDX-License-Identifier: GPL-3.0-or-later
//! An abort must itself be unanimous, scoped to one parent and attempt.

use ed25519_dalek::{Signer, SigningKey};
use molt_core::vault::{rotation::RotationAbort, VaultCtx};
use molt_vault::verify_abort;

#[test]
fn abort_requires_all_seats_for_this_exact_attempt() {
    let keys: Vec<_> = (1..=4).map(|i| SigningKey::from_bytes(&[i; 32])).collect();
    let mut ctx = VaultCtx {
        m: 2,
        holders_in_genesis_order: keys
            .iter()
            .enumerate()
            .map(|(i, k)| {
                (
                    i.to_string(),
                    hex::encode(k.verifying_key().to_bytes()),
                    String::new(),
                )
            })
            .collect(),
    };
    let mut op = RotationAbort {
        secret_id: "ab".repeat(32),
        parent: "cd".repeat(32),
        devices: "ef".repeat(32),
        attempt: 0,
        signatures: Vec::new(),
    };
    let sign = |a: &RotationAbort| {
        keys.iter()
            .enumerate()
            .map(|(i, k)| hex::encode(k.sign(&a.signing_bytes("group", &i.to_string())).to_bytes()))
            .collect::<Vec<_>>()
    };
    op.signatures = sign(&op);
    verify_abort(&op, "group", &ctx).expect("all seats");
    assert!(verify_abort(&op, "another", &ctx).is_err());
    let mut bad = op.clone();
    bad.attempt = 1;
    assert!(verify_abort(&bad, "group", &ctx).is_err());
    bad.signatures = sign(&bad);
    verify_abort(&bad, "group", &ctx).expect("another attempt");
    bad.parent = op.secret_id.clone();
    assert!(verify_abort(&bad, "group", &ctx).is_err());
    bad = op.clone();
    bad.devices = "aa".repeat(32);
    assert!(verify_abort(&bad, "group", &ctx).is_err());
    bad = op.clone();
    bad.signatures.swap(0, 1);
    assert!(verify_abort(&bad, "group", &ctx).is_err());
    bad = op.clone();
    bad.signatures.pop();
    assert!(verify_abort(&bad, "group", &ctx).is_err());
    bad = op.clone();
    bad.secret_id = "AB".repeat(32);
    bad.signatures = sign(&bad);
    assert!(verify_abort(&bad, "group", &ctx).is_err());
    bad = op.clone();
    bad.attempt = u64::MAX;
    bad.signatures = sign(&bad);
    assert!(verify_abort(&bad, "group", &ctx).is_err());
    ctx.holders_in_genesis_order[2].1 = ctx.holders_in_genesis_order[1].1.clone();
    assert!(verify_abort(&op, "group", &ctx).is_err());
}
