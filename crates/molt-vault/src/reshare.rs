// SPDX-License-Identifier: GPL-3.0-or-later
//! RDKG-style redistribution with a fixed, unanimously agreed source set.
//! The caller verifies membership, signed transcript agreement, active
//! device bindings and private delivery. A failure aborts the round.
//! See docs_archive/vault/vault_key_rotation.md.

use crate::rand_core::{CryptoRng, RngCore};
use crate::share::{id, split, Id, SecretScalar, Verifier};
use crate::{combine, verify_share, Share, VaultError};
use vsss_rs::curve25519::WrappedRistretto;
use vsss_rs::curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use vsss_rs::curve25519_dalek::scalar::Scalar;
use vsss_rs::{ReadableShareSet, ValueGroup};

/// One source's contribution. Only commitments may be broadcast.
pub struct Contribution {
    /// Public coefficient commitments, constant first.
    pub commitments: Vec<[u8; 32]>,
    /// Private values indexed by recipient. Deliver each only to its holder.
    pub shares: Vec<(u8, Share)>,
}

/// Re-share one old share with independent randomness. The caller must
/// supply the full non-depositor roster in founding coordinate order.
///
/// # Errors
/// Invalid scalar, threshold, holder order or failed Feldman dealing.
pub fn reshare_deal(
    old_share: &Share,
    m: u8,
    holders: &[u8],
    rng: &mut (impl RngCore + CryptoRng),
) -> Result<Contribution, VaultError> {
    if m < 2 || holders.len() <= usize::from(m) || holders.len() >= usize::from(u8::MAX) {
        return Err(VaultError::Threshold);
    }
    if holders[0] == 0 || !holders.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err(VaultError::Shape("holder coordinates"));
    }
    let old = SecretScalar(old_share.scalar().ok_or(VaultError::Deal)?);
    if old.0 == Scalar::ZERO {
        return Err(VaultError::Deal);
    }
    let dealt = split(old, m, holders, rng)?;
    Ok(Contribution {
        commitments: dealt.commitments,
        shares: dealt.shares,
    })
}

fn points(vector: &[[u8; 32]]) -> Result<Vec<RistrettoPoint>, VaultError> {
    if vector.first() == Some(&[0; 32]) || vector.last() == Some(&[0; 32]) {
        return Err(VaultError::Shape("zero constant or leading coefficient"));
    }
    vector
        .iter()
        .map(|c| {
            CompressedRistretto(*c)
                .decompress()
                .ok_or(VaultError::Shape("commitment"))
        })
        .collect()
}

/// Recompute the public successor vector from exactly m ordered sources.
/// Commitments are interpolated at zero independently per coefficient
/// with the same vsss-rs implementation used for private evaluations.
///
/// # Errors
/// Refuses malformed points, invalid source coordinates, wrong parent
/// evaluations, changed secret, unchanged vector or reduced degree.
pub fn reshare_commitments(
    parent: &[[u8; 32]],
    sources: &[(u8, Vec<[u8; 32]>)],
) -> Result<Vec<[u8; 32]>, VaultError> {
    let m = parent.len();
    if !(2..=253).contains(&m) || sources.len() != m {
        return Err(VaultError::Threshold);
    }
    let old = points(parent)?;
    let mut verified = Vec::with_capacity(m);
    let mut last = 0;
    for (x, vector) in sources {
        if *x <= last || vector.len() != m {
            return Err(VaultError::Shape("source coordinates or degree"));
        }
        last = *x;
        let public = points(vector)?;
        let at = Scalar::from(u64::from(*x));
        let expected = old
            .iter()
            .rev()
            .fold(RistrettoPoint::default(), |acc, c| acc * at + c);
        if expected != public[0] {
            return Err(VaultError::Shape("source commitment"));
        }
        verified.push((id(*x), public));
    }
    let mut result = Vec::with_capacity(m);
    for k in 0..m {
        let column: Vec<(Id, Verifier)> = verified
            .iter()
            .map(|(i, v)| (*i, ValueGroup(WrappedRistretto(v[k]))))
            .collect();
        let coefficient = column.combine().map_err(|_| VaultError::Deal)?;
        result.push(coefficient.0 .0.compress().to_bytes());
    }
    if result[0] != parent[0] || result[m - 1] == [0; 32] || result == parent {
        return Err(VaultError::Shape("successor commitment"));
    }
    Ok(result)
}

/// Compute only the new share for one holder. Both lists are indexed by
/// the same founding source coordinates in ascending order.
///
/// # Errors
/// Rejects invalid public commitments or any missing, misplaced or
/// invalid contribution. No subset fallback or complaint disclosure.
pub fn reshare_receive(
    parent: &[[u8; 32]],
    sources: &[(u8, Vec<[u8; 32]>)],
    x: u8,
    private: &[(u8, Share)],
) -> Result<Share, VaultError> {
    if x == 0 || sources.len() != private.len() {
        return Err(VaultError::Shape("recipient or contribution count"));
    }
    let successor = reshare_commitments(parent, sources)?;
    for ((source, vector), (from, value)) in sources.iter().zip(private) {
        if source != from || !verify_share(vector, x, value) {
            return Err(VaultError::Shape("private contribution"));
        }
    }
    let threshold = u8::try_from(parent.len()).map_err(|_| VaultError::Threshold)?;
    let value = combine(threshold, private)?;
    let share = Share::from_bytes(*value.to_bytes());
    if !verify_share(&successor, x, &share) {
        return Err(VaultError::Shape("successor share"));
    }
    Ok(share)
}
