// SPDX-License-Identifier: GPL-3.0-or-later
//! Protected deposits, unanimous epoch certificates and folded reads.
use ed25519_dalek::{Signer, SigningKey};
use molt_core::vault::{
    rotation::EpochCertificate, secret_id, SecretText, VaultBase, VaultBaseDeposit, VaultCtx,
};
use molt_vault::{rand_core::SeedableRng, *};

fn as_hash(s: &str) -> [u8; 32] {
    hex::decode(s).expect("hex").try_into().expect("digest")
}

fn sign(cert: &mut EpochCertificate, seats: &[(String, SigningKey)]) {
    let round = RotationRound {
        republic: "group",
        deposit: as_hash(&cert.secret_id),
        parent: as_hash(&cert.parent),
        epoch: cert.counter,
        nonce: as_hash(&cert.nonce),
        proposal: as_hash(&cert.proposal),
        depositor: &cert.depositor,
    };
    let digest = as_hash(&cert.digest());
    cert.ready = seats
        .iter()
        .map(|(name, key)| {
            hex::encode(
                key.sign(&round.signing_bytes(RotationStage::Ready, name))
                    .to_bytes(),
            )
        })
        .collect();
    cert.stored = seats
        .iter()
        .filter(|(name, _)| name != round.depositor)
        .map(|(name, key)| {
            hex::encode(
                key.sign(&round.signing_bytes(RotationStage::Stored(digest), name))
                    .to_bytes(),
            )
        })
        .collect();
    let stage = RotationStage::Confirmed(digest);
    cert.confirmations = seats
        .iter()
        .map(|(name, key)| hex::encode(key.sign(&round.signing_bytes(stage, name)).to_bytes()))
        .collect();
}

#[test]
fn protected_deposit_excludes_legacy_paths_and_reads_only_the_certified_generation() {
    let seats: Vec<_> = (1..=4)
        .map(|i| (i.to_string(), SigningKey::from_bytes(&[i; 32])))
        .collect();
    let ctx = VaultCtx {
        m: 2,
        holders_in_genesis_order: seats
            .iter()
            .map(|(name, sk)| {
                (
                    name.clone(),
                    hex::encode(sk.verifying_key().to_bytes()),
                    String::new(),
                )
            })
            .collect(),
    };
    let msg = SecretText("material".into());
    let input = DepositInput {
        republic_id: "group",
        depositor: "1",
        name: "slot",
        kind: "text",
        replaces: "",
        text: &msg,
        ctx: &ctx,
    };
    let mut rng = rand_chacha::ChaCha20Rng::from_seed([42; 32]);
    assert!(build_protected(&input, 0, &seats[0].1, &mut rng).is_err());
    let (dep, file, shares) =
        build_protected(&input, 42, &seats[0].1, &mut rng).expect("protected");
    assert_eq!(dep.protected_at, Some(42));
    assert!(dep.enc_share.is_empty());
    verify_deposit_shape(&dep, &ctx).expect("shape");
    verify_deposit_sig(&dep, "group", &ctx.holders_in_genesis_order[0].1).expect("signature");
    assert!(check_my_share(&dep, "group", &ctx, "2", &vault_keypair(&[2; 32]).0).is_err());
    assert!(recover_secret(&dep, "group", &[1; 32]).is_err());
    assert!(rederive_share(&dep, "group", &ctx, &[1; 32], "2").is_err());
    assert!(decide(&dep, "group", &ctx, "2", &shares[0].1, &[1; 32]).is_err());
    let mut wrong = dep.clone();
    wrong.protected_at = None;
    assert!(verify_deposit_shape(&wrong, &ctx).is_err());
    wrong = dep.clone();
    wrong.enc_share.push("ab".repeat(80));
    assert!(verify_deposit_shape(&wrong, &ctx).is_err());
    let mut retry = dep.clone();
    retry.attempt = 1;
    assert!(verify_deposit_shape(&retry, &ctx).is_err());
    let folded_retry = VaultBase {
        deposits: vec![VaultBaseDeposit {
            deposit: retry.clone(),
            grants: Vec::new(),
        }],
    };
    verify_base(&folded_retry, "group", &ctx).expect("abort folded before first rotation");
    let mut frozen = dep.clone();
    frozen.frozen = true;
    assert_eq!(secret_id("group", &frozen), secret_id("group", &dep));
    assert!(verify_deposit_shape(&frozen, &ctx).is_err());
    let frozen_base = VaultBase {
        deposits: vec![VaultBaseDeposit {
            deposit: frozen,
            grants: Vec::new(),
        }],
    };
    verify_base(&frozen_base, "group", &ctx).expect("frozen state survives the cut");
    let initial: Vec<_> = shares
        .iter()
        .map(|(x, s)| SeatShare {
            seat: x.to_string(),
            x: *x,
            share: s.clone(),
        })
        .collect();
    assert_eq!(
        read(&dep, "group", &initial, &file)
            .expect("initial")
            .text
            .0,
        msg.0
    );

    let holders = [2, 3, 4];
    let deals: Vec<_> = shares[..2]
        .iter()
        .map(|(i, s)| (*i, reshare_deal(s, 2, &holders, &mut rng).expect("reshare")))
        .collect();
    let public: Vec<_> = deals
        .iter()
        .map(|(i, c)| (*i, c.commitments.clone()))
        .collect();
    let parent: Vec<_> = dep.commitments.iter().map(|c| as_hash(c)).collect();
    let new = reshare_commitments(&parent, &public).expect("verified public");
    let current: Vec<_> = holders
        .iter()
        .enumerate()
        .map(|(j, &x)| {
            let private: Vec<_> = deals
                .iter()
                .map(|(i, c)| (*i, c.shares[j].1.clone()))
                .collect();
            SeatShare {
                seat: x.to_string(),
                x,
                share: reshare_receive(&parent, &public, x, &private).expect("receiver"),
            }
        })
        .collect();
    let sid = secret_id("group", &dep);
    let mut cert = EpochCertificate {
        secret_id: sid.clone(),
        parent: sid.clone(),
        counter: 1,
        attempt: 0,
        depositor: "1".to_string(),
        nonce: "ab".repeat(32),
        proposal: "cd".repeat(32),
        transcript: "ef".repeat(32),
        devices: "12".repeat(32),
        activated_at: 55,
        commitments: new.iter().map(hex::encode).collect(),
        ready: Vec::new(),
        stored: Vec::new(),
        confirmations: Vec::new(),
    };
    sign(&mut cert, &seats);
    verify_epoch(&cert, "group", &ctx).expect("certificate");
    assert!(verify_epoch(&cert, "another", &ctx).is_err());
    let mut broken = cert.clone();
    broken.attempt = 1;
    assert_ne!(broken.digest(), cert.digest());
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    assert!(!broken.extends("group", &dep));
    assert!(broken.extends("group", &retry));
    broken = cert.clone();
    broken.ready.pop();
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    broken = cert.clone();
    broken.stored.pop();
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    broken = cert.clone();
    broken.ready.swap(1, 2);
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    broken = cert.clone();
    broken.stored[0] = broken.confirmations[1].clone();
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    broken = cert.clone();
    broken.confirmations.pop();
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    broken = cert.clone();
    broken.confirmations.swap(0, 1);
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    broken = cert.clone();
    broken.transcript = "AA".repeat(32);
    sign(&mut broken, &seats);
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    broken = cert.clone();
    broken.commitments[1] = "00".repeat(32);
    sign(&mut broken, &seats);
    assert!(verify_epoch(&broken, "group", &ctx).is_err());
    let mut folded = dep;
    folded.epoch = Some(Box::new(cert.clone()));
    assert_eq!(secret_id("group", &folded), sid);
    assert!(verify_deposit_shape(&folded, &ctx).is_err());
    assert_eq!(
        read(&folded, "group", &current, &file)
            .expect("current")
            .text
            .0,
        msg.0
    );
    assert!(read(&folded, "group", &initial, &file).is_err());
    let mut base = VaultBase {
        deposits: vec![VaultBaseDeposit {
            deposit: folded,
            grants: Vec::new(),
        }],
    };
    verify_base(&base, "group", &ctx).expect("folded");
    cert.commitments[0] = cert.commitments[1].clone();
    sign(&mut cert, &seats);
    base.deposits[0].deposit.epoch = Some(Box::new(cert));
    assert!(verify_base(&base, "group", &ctx).is_err());
}
