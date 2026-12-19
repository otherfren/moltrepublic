// SPDX-License-Identifier: GPL-3.0-or-later

//! Check rotation transitions against the prefix being extended. Device
//! anchors come from that prefix, never from a later local restore.

use molt_core::MembershipOp;
use molt_core::{
    vault::{
        rotation::{EpochCertificate, RotationAbort},
        VaultDeposit, VaultOp,
    },
    ChainChange, CheckpointState, Surface,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use super::{vault_base, Held};
use crate::State;

const STALE: &str = "vault rotation needs the current protected version and generation";
const DEVICES: &str = "vault rotation names another device roster";
const PENDING: &str = "vault rotation already awaits a covering checkpoint";

fn is_rotation(payload: &Value) -> bool {
    matches!(
        payload.get("op").and_then(Value::as_str),
        Some("rotate" | "abort_rotation")
    )
}

fn is_transition(payload: &Value) -> bool {
    is_rotation(payload) || payload.get("op").and_then(Value::as_str) == Some("freeze")
}

enum Transition {
    Freeze(String),
    Rotate(Box<EpochCertificate>),
    Abort(Box<RotationAbort>),
}

impl Transition {
    fn parse(payload: &Value) -> Result<Self, String> {
        match serde_json::from_value(payload.clone()) {
            Ok(VaultOp::Freeze { secret_id, .. }) => Ok(Self::Freeze(secret_id)),
            Ok(VaultOp::Rotate(cert)) => Ok(Self::Rotate(cert)),
            Ok(VaultOp::AbortRotation(cert)) => Ok(Self::Abort(cert)),
            _ => Err("invalid vault rotation".into()),
        }
    }

    fn extends(&self, rid: &str, deposit: &VaultDeposit) -> bool {
        match self {
            Self::Freeze(sid) => {
                deposit.protected_at.is_some() && molt_core::vault::secret_id(rid, deposit) == *sid
            }
            Self::Rotate(c) => c.extends(rid, deposit),
            Self::Abort(c) => c.extends(rid, deposit),
        }
    }

    fn binding(&self) -> (&str, Option<&str>) {
        match self {
            Self::Freeze(sid) => (sid, None),
            Self::Rotate(c) => (&c.secret_id, Some(&c.devices)),
            Self::Abort(c) => (&c.secret_id, Some(&c.devices)),
        }
    }
}

/// Check the contextual facts that the certificate's signatures alone
/// cannot establish. A pruned restore may initially have only the base
/// commitment. Its parent is rechecked by the mandatory fold before a cut
/// can be signed or accepted, and the suffix cannot release shares.
pub(super) fn check_walk(
    state: &CheckpointState,
    change: &ChainChange,
    pending: &Pending,
    held: Held<'_>,
) -> Result<(), String> {
    let ChainChange::Applied {
        surface: Surface::Vault,
        payload,
        ..
    } = change
    else {
        return Ok(());
    };
    if !is_transition(payload)
        || state
            .founding_identities
            .iter()
            .all(|i| i.vault_pk.is_empty())
    {
        return Ok(());
    }
    let cert = Transition::parse(payload)?;
    let (sid, devices) = cert.binding();
    if let Some(devices) = devices {
        if pending.0.contains_key(sid) {
            return Err(PENDING.into());
        }
        let keys = state
            .founding_identities
            .iter()
            .map(|i| {
                (
                    i.member.clone(),
                    super::verify::walk_working_anchor(state, &i.member),
                )
            })
            .collect();
        if devices != crate::vault::rotation::device_digest(&state.republic_id, keys) {
            return Err(DEVICES.into());
        }
    }
    let group = state
        .applied
        .iter()
        .find(|(s, _)| *s == Surface::Vault)
        .map_or(&[][..], |(_, group)| group.as_slice());
    let missing = group
        .iter()
        .find_map(|(_, p)| vault_base::base_commitment_of(p))
        .is_some_and(|want| held.vault.map(vault_base::commitment) != Some(want));
    if missing {
        // Even without the base a suffix cannot rotate a replaced version.
        for (_, p) in group {
            if let Ok(VaultOp::Deposit(dep)) = serde_json::from_value(p.clone()) {
                if dep.replaces == sid
                    || (molt_core::vault::secret_id(&state.republic_id, &dep) == sid
                        && !cert.extends(&state.republic_id, &dep))
                {
                    return Err(STALE.into());
                }
            }
        }
    } else {
        let (_, base) = vault_base::summarize(group, held.vault, &state.republic_id)?;
        if !base
            .deposits
            .iter()
            .any(|d| cert.extends(&state.republic_id, &d.deposit))
        {
            return Err(STALE.into());
        }
    }
    Ok(())
}

impl State {
    /// Proposal, inbound card and re-signing guard. The vote path always
    /// needs the real parent even when a pruned restore is still loading.
    pub(crate) fn check_rotation_transition(&self, payload: &Value) -> Result<(), String> {
        if !self.is_vault_prepared() {
            return Ok(());
        }
        let enabled = self.vault_rotation_enabled();
        if payload.get("op").and_then(Value::as_str) == Some("deposit")
            && (payload.get("protected_at").is_some() != enabled
                || payload.get("epoch").is_some()
                || payload.get("attempt").is_some()
                || payload.get("frozen").is_some())
        {
            return Err("vault deposit does not match the enabled mode".into());
        }
        if !is_transition(payload) {
            return Ok(());
        }
        if !enabled || self.vault_base_pending() || (is_rotation(payload) && self.restore_open()) {
            return Err("vault rotation unavailable".into());
        }
        let cert = Transition::parse(payload)?;
        let (sid, devices) = cert.binding();
        let rid = self.republic_id();
        if let Some(devices) = devices {
            let ctx = self.vault_ctx().ok_or(STALE)?;
            let keys = ctx
                .holders_in_genesis_order
                .iter()
                .map(|(m, _, _)| (m.clone(), self.working_nostr_pk(m)))
                .collect();
            if devices != crate::vault::rotation::device_digest(&rid, keys) {
                return Err(DEVICES.into());
            }
            if self
                .applied_payloads(Surface::Vault)
                .any(|p| is_rotation(p) && p.get("secret_id").and_then(Value::as_str) == Some(sid))
            {
                return Err(PENDING.into());
            }
        }
        let st = self.vault_state();
        if !st.is_current(sid)
            || !st
                .versions
                .get(sid)
                .is_some_and(|v| cert.extends(&rid, &v.deposit))
        {
            return Err(STALE.into());
        }
        Ok(())
    }
}

/// A restore can be necessary precisely because a signer disappeared.
/// Supersede uncut transitions on the old roster, keeping their consumed
/// proposal IDs and every epoch already covered by an earlier cut.
#[derive(Clone, Debug, Default)]
pub(super) struct Pending(BTreeMap<String, u64>);

impl Pending {
    fn observe(&mut self, change: &ChainChange) -> BTreeSet<u64> {
        match change {
            ChainChange::Applied {
                proposal_id,
                surface: Surface::Vault,
                payload,
            } if is_rotation(payload) => {
                if let Some(sid) = payload.get("secret_id").and_then(Value::as_str) {
                    self.0.insert(sid.to_string(), *proposal_id);
                }
            }
            ChainChange::Membership {
                op: MembershipOp::Restored,
                ..
            } => {
                return std::mem::take(&mut self.0).into_values().collect();
            }
            c if super::CutKind::of(c).is_some() => self.0.clear(),
            _ => {}
        }
        BTreeSet::new()
    }

    pub(super) fn fold(&mut self, state: &mut CheckpointState, change: &ChainChange) {
        let superseded = self.observe(change);
        if !superseded.is_empty() {
            if let Some((_, group)) = state.applied.iter_mut().find(|(s, _)| *s == Surface::Vault) {
                group.retain(|(id, _)| !superseded.contains(id));
            }
        }
    }
}

pub(super) fn remove_superseded<'a>(
    blocks: impl Iterator<Item = &'a molt_core::ChainBlock>,
    group: &mut Vec<(Option<u64>, Value)>,
) {
    let mut pending = Pending::default();
    let mut superseded = BTreeSet::new();
    for b in blocks {
        superseded.extend(pending.observe(&b.change));
    }
    group.retain(|(id, _)| !id.is_some_and(|id| superseded.contains(&id)));
}
