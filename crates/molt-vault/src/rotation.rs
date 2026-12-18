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
        if ready.len() != n || confirmed.len() != n || stored.len() != n - 1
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
                vk.verify_strict(&self.signing_bytes(stage, name), &Signature::from_bytes(sig))
                    .map_err(|_| VaultError::Signature)
            };
            verify(RotationStage::Ready, &ready[i])?;
            if name != self.depositor {
                let receipt = receipts.next().ok_or(VaultError::Shape("rotation receipt"))?;
                verify(RotationStage::Stored(transcript), receipt)?;
            }
            verify(RotationStage::Confirmed(transcript), &confirmed[i])?;
        }
        Ok(())
    }
}
