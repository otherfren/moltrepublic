// SPDX-License-Identifier: GPL-3.0-or-later
//! Isolated V6 dealer/receiver tests. The roster and transport are external.
use molt_vault::{
    combine, deal, rand_core::SeedableRng, reshare_commitments, reshare_deal, reshare_receive,
    verify_share, Share,
};
use rand_chacha::ChaCha20Rng;

#[test]
fn the_same_secret_survives_with_only_m_sources_and_a_restored_recipient() {
    for (m, holders) in [(2, vec![1, 3, 4]), (3, vec![2, 4, 5, 255])] {
        let initial = deal(&[73; 32], m, &holders).expect("initial");
        let mut rng = ChaCha20Rng::from_seed([42; 32]);
        let mut shares = initial.shares.clone();
        let mut parent = initial.commitments.clone();
        for _ in 0..2 {
            let contributions: Vec<_> = shares[1..]
                .iter()
                .map(|(i, old)| {
                    (
                        *i,
                        reshare_deal(old, m, &holders, &mut rng).expect("source"),
                    )
                })
                .collect();
            let public: Vec<_> = contributions
                .iter()
                .map(|(i, c)| (*i, c.commitments.clone()))
                .collect();
            let fresh = reshare_commitments(&parent, &public).expect("verified public result");
            assert_eq!(fresh[0], parent[0]);
            assert_ne!(fresh, parent);
            let mut recovered = Vec::new();
            for (j, &x) in holders.iter().enumerate() {
                let private: Vec<_> = contributions
                    .iter()
                    .map(|(i, c)| {
                        assert_eq!(c.shares[j].0, x);
                        (*i, c.shares[j].1.clone())
                    })
                    .collect();
                let new = reshare_receive(&parent, &public, x, &private).expect("recipient");
                assert!(verify_share(&fresh, x, &new));
                assert!(!verify_share(&parent, x, &new));
                assert!(!verify_share(&fresh, x, &shares[j].1));
                assert!(reshare_receive(&parent, &public, x, &private[..1]).is_err());
                assert!(reshare_receive(&parent, &public, 0, &private).is_err());
                let mut wrong = private.clone();
                wrong.reverse();
                assert!(reshare_receive(&parent, &public, x, &wrong).is_err());
                wrong = private.clone();
                wrong[0].1 = Share::from_bytes([255; 32]);
                assert!(reshare_receive(&parent, &public, x, &wrong).is_err());
                recovered.push((x, new));
            }
            for skip in 0..holders.len() {
                let mut subset = recovered.clone();
                subset.remove(skip);
                assert_eq!(
                    combine(m, &subset).expect("quorum").commitment(),
                    initial.s.commitment()
                );
            }
            parent = fresh;
            shares = recovered;
        }
    }
}

#[test]
fn invalid_sources_and_public_transcripts_are_refused() {
    let order = [1, 3, 4];
    let mut rng = ChaCha20Rng::from_seed([27; 32]);
    let initial = deal(&[3; 32], 2, &order).expect("initial");
    let old = &initial.shares[0].1;
    for invalid in [&[0, 1, 3][..], &[1, 1, 3], &[3, 1, 2], &[1, 3]] {
        assert!(reshare_deal(old, 2, invalid, &mut rng).is_err());
    }
    for invalid in [[0; 32], [255; 32]] {
        assert!(reshare_deal(&Share::from_bytes(invalid), 2, &order, &mut rng).is_err());
    }
    let public: Vec<_> = initial
        .shares
        .iter()
        .map(|(x, s)| {
            (
                *x,
                reshare_deal(s, 2, &order, &mut rng)
                    .expect("deal")
                    .commitments,
            )
        })
        .collect();
    let parent = &initial.commitments;
    assert!(reshare_commitments(parent, &public).is_err());
    assert!(reshare_commitments(parent, &public[..1]).is_err());
    for coords in [[0, 3], [3, 1], [1, 1], [1, 4]] {
        let mut wrong = public[..2].to_vec();
        wrong[0].0 = coords[0];
        wrong[1].0 = coords[1];
        assert!(reshare_commitments(parent, &wrong).is_err());
    }
    for invalid in [[0; 32], [255; 32]] {
        let mut bad_parent = parent.clone();
        bad_parent[1] = invalid;
        assert!(reshare_commitments(&bad_parent, &public[..2]).is_err());
        let mut wrong = public[..2].to_vec();
        wrong[1].1[1] = invalid;
        assert!(reshare_commitments(parent, &wrong).is_err());
    }
    let mut short = public[..2].to_vec();
    short[0].1.pop();
    assert!(reshare_commitments(parent, &short).is_err());
    assert!(reshare_commitments(&[], &[]).is_err());
}
