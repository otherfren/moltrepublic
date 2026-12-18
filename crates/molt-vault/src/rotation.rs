// SPDX-License-Identifier: GPL-3.0-or-later
//! Identity attestations for rotation. This checks participation only.
//! The caller separately verifies the proposal, device proofs, resharing
//! transcript, adopted parent and final checkpoint before switching keys.

use std::collections::BTreeSet;

use ed25519_dalek::{Signature, VerifyingKey};
use molt_core::{put_bytes, vault::VaultCtx};

use crate::{hex_array, VaultError};

/// One attempt against an immutable deposit and an authenticated parent.
#[derive(Clone, Copy, Debug)]
pub struct RotationRound<'a> {
    /// Republic id from the adopted chain.
    pub republic: &'a str,
    /// Binary secret_id.
    pub deposit: [u8; 32],
    /// Digest of the active epoch.
    pub parent: [u8; 32],
    /// Proposed successor counter.
    pub epoch: u64,
    /// Fresh attempt nonce.
    pub nonce: [u8; 32],
    /// Digest covering policy, source set, roster and device bindings.
    pub proposal: [u8; 32],
    /// The one seat with no share.
    pub depositor: &'a str,
}

/// Separate signature domains for the three participation barriers.
#[derive(Clone, Copy, Debug)]
pub enum RotationStage {
    /// Will participate in this specific proposal.
    Ready,
    /// The holder durably stored its share for this transcript digest.
    Stored([u8; 32]),
    /// Accept the same transcript after verifying all storage receipts.
    Confirmed([u8; 32]),
}

impl RotationRound<'_> {
    /// Canonical message signed by the specified seat.
    #[must_use]
    pub fn signing_bytes(&self, stage: RotationStage, seat: &str) -> Vec<u8> {
        let mut bytes = b"molt-vault-rotation-v1\0".to_vec();
        put_bytes(&mut bytes, self.republic.as_bytes());
        bytes.extend(self.deposit);
        bytes.extend(self.parent);
        bytes.extend(self.epoch.to_le_bytes());
        bytes.extend(self.nonce);
        bytes.extend(self.proposal);
        put_bytes(&mut bytes, self.depositor.as_bytes());
        put_bytes(&mut bytes, seat.as_bytes());
        match stage {
            RotationStage::Ready => bytes.push(0),
            RotationStage::Stored(hash) => {
                bytes.push(1);
                bytes.extend(hash);
            }
            RotationStage::Confirmed(hash) => {
                bytes.push(2);
                bytes.extend(hash);
            }
        }
        bytes
    }

    /// Check the full founding roster in genesis order. Only storage
    /// receipts omit the depositor. Never infer the roster from signers.
    ///
    /// # Errors
    /// Rejects inconsistent rosters, missing, excess or invalid signatures.
    pub fn verify_participation(
        &self,
        ctx: &VaultCtx,
        transcript: [u8; 32],
        ready: &[[u8; 64]],
        stored: &[[u8; 64]],
        confirmed: &[[u8; 64]],
    ) -> Result<(), VaultError> {
        let seats = &ctx.holders_in_genesis_order;
        let n = seats.len();
        if ctx.m < 2 || n < usize::from(ctx.m) + 2 || n > usize::from(u8::MAX) {
            return Err(VaultError::Threshold);
        }
        if ready.len() != n
            || confirmed.len() != n
            || stored.len() != n - 1
            || !seats.iter().any(|(name, _, _)| name == self.depositor)
        {
            return Err(VaultError::Shape("rotation participants"));
        }
        let mut names = BTreeSet::new();
        let mut keys = BTreeSet::new();
        let mut receipts = stored.iter();
        for (i, (name, identity, _)) in seats.iter().enumerate() {
            let key = hex_array(identity).ok_or(VaultError::Key)?;
            if !names.insert(name) || !keys.insert(key) {
                return Err(VaultError::Shape("duplicate rotation seat"));
            }
            let vk = VerifyingKey::from_bytes(&key).map_err(|_| VaultError::Key)?;
            let verify = |stage, sig| {
                vk.verify_strict(
                    &self.signing_bytes(stage, name),
                    &Signature::from_bytes(sig),
                )
                .map_err(|_| VaultError::Signature)
            };
            verify(RotationStage::Ready, &ready[i])?;
            if name != self.depositor {
                let receipt = receipts
                    .next()
                    .ok_or(VaultError::Shape("rotation receipt"))?;
                verify(RotationStage::Stored(transcript), receipt)?;
            }
            verify(RotationStage::Confirmed(transcript), &confirmed[i])?;
        }
        Ok(())
    }
}

/// Check a compact certificate's shape and all three participation barriers.
/// The engine checks its parent, devices and current deposit on replay,
/// and recomputes the proposal and transcript before confirming.
///
/// # Errors
/// Invalid roster, shape, points or seat signature.
pub fn verify_epoch(
    cert: &molt_core::vault::rotation::EpochCertificate,
    rid: &str,
    ctx: &VaultCtx,
) -> Result<(), VaultError> {
    let n = ctx.holders_in_genesis_order.len();
    if ctx.m < 2 || n < usize::from(ctx.m) + 2 || n > usize::from(u8::MAX) {
        return Err(VaultError::Threshold);
    }
    let field = |value: &str| hex_array::<32>(value).ok_or(VaultError::Shape("epoch digest"));
    if cert.counter == 0
        || cert.activated_at == 0
        || cert.ready.len() != n
        || cert.stored.len() != n - 1
        || cert.confirmations.len() != n
        || (cert.counter == 1) != (cert.parent == cert.secret_id)
        || cert.commitments.len() != usize::from(ctx.m)
        || !ctx
            .holders_in_genesis_order
            .iter()
            .any(|(seat, _, _)| seat == &cert.depositor)
    {
        return Err(VaultError::Shape("epoch"));
    }
    field(&cert.transcript)?;
    field(&cert.devices)?;
    for (i, c) in cert.commitments.iter().enumerate() {
        let point = field(c)?;
        if !crate::share::is_point(&point)
            || ((i == 0 || i + 1 == cert.commitments.len()) && point == [0; 32])
        {
            return Err(VaultError::Shape("epoch commitment"));
        }
    }
    let round = RotationRound {
        republic: rid,
        deposit: field(&cert.secret_id)?,
        parent: field(&cert.parent)?,
        epoch: cert.counter,
        nonce: field(&cert.nonce)?,
        proposal: field(&cert.proposal)?,
        depositor: &cert.depositor,
    };
    let signatures = |values: &[String]| {
        values
            .iter()
            .map(|value| hex_array::<64>(value).ok_or(VaultError::Signature))
            .collect::<Result<Vec<_>, _>>()
    };
    round.verify_participation(
        ctx,
        field(&cert.digest())?,
        &signatures(&cert.ready)?,
        &signatures(&cert.stored)?,
        &signatures(&cert.confirmations)?,
    )
}

/// Check an abort against every founding seat, including the depositor.
/// The engine checks the adopted parent, attempt and device digest.
///
/// # Errors
/// Invalid roster, shape, exhausted attempt counter or seat signature.
pub fn verify_abort(
    abort: &molt_core::vault::rotation::RotationAbort,
    rid: &str,
    ctx: &VaultCtx,
) -> Result<(), VaultError> {
    let seats = &ctx.holders_in_genesis_order;
    let n = seats.len();
    if ctx.m < 2 || n < usize::from(ctx.m) + 2 || n > usize::from(u8::MAX) {
        return Err(VaultError::Threshold);
    }
    if abort.signatures.len() != n
        || abort.attempt == u64::MAX
        || [&abort.secret_id, &abort.parent, &abort.devices]
            .iter()
            .any(|s| hex_array::<32>(s).is_none())
    {
        return Err(VaultError::Shape("rotation abort"));
    }
    let mut names = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for ((name, identity, _), signature) in seats.iter().zip(&abort.signatures) {
        let key = hex_array(identity).ok_or(VaultError::Key)?;
        if !names.insert(name) || !keys.insert(key) {
            return Err(VaultError::Shape("duplicate rotation seat"));
        }
        let vk = VerifyingKey::from_bytes(&key).map_err(|_| VaultError::Key)?;
        let sig = hex_array(signature).ok_or(VaultError::Signature)?;
        vk.verify_strict(
            &abort.signing_bytes(rid, name),
            &Signature::from_bytes(&sig),
        )
        .map_err(|_| VaultError::Signature)?;
    }
    Ok(())
}
