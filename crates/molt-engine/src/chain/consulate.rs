// SPDX-License-Identifier: GPL-3.0-or-later

//! The Consulate on the chain (`docs_archive/consulate/consulate.md`): its blocks in the
//! walk and in the live projection, the enabling gate, and the checks before
//! this seat puts up, keeps or signs an operation.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::chain::{
    CONSULATE_BOTS_CAP, CONSULATE_BOTS_FEATURE, CONSULATE_BOTS_READY, CONSULATE_CAP, CONSULATE_FEATURE, CONSULATE_READY,
};
use molt_core::consulate::bots::{is_bot_op, is_kept};
use molt_core::consulate::{self, ConsulateRefusal, Effect, Mode, ModeValue};
use serde_json::Value;

use super::*;

/// The live twin of the group a walk carries.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ConsulateLive {
    /// The group, as `core/consulate.rs` reads it.
    pub(crate) group: Vec<(u64, Value)>,
    /// What each block above the anchor did, by proposal id.
    effects: BTreeMap<u64, Effect>,
    /// The blocks above the anchor that gave a key a new secret.
    pub(crate) renewals: BTreeSet<u64>,
}

#[cfg(test)]
thread_local!(pub(super) static NOT_FOLLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// This build follows a chain that enabled the feature.
fn followed() -> bool {
    #[cfg(test)]
    if NOT_FOLLOWED.with(std::cell::Cell::get) {
        return false;
    }
    CONSULATE_READY || cfg!(test)
}

/// The refusal of a chain that enabled the feature, with the switch off.
const NOT_IN_THIS_BUILD: &str = "consulate: not in this build";

#[cfg(test)]
thread_local!(pub(super) static BOTS_NOT_FOLLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// [`followed`] for the bots.
fn bots_followed() -> bool {
    #[cfg(test)]
    if BOTS_NOT_FOLLOWED.with(std::cell::Cell::get) {
        return false;
    }
    CONSULATE_BOTS_READY || cfg!(test)
}

const BOTS_NOT_IN_THIS_BUILD: &str = "consulate-bots: not in this build";
const BOTS_NEED_CONSULATE: &str = "needs the consulate";

/// Checks a block of a walk before anything folds: the enabling vote needs
/// `block-v2`, an operation the enabled feature and a well-formed payload.
pub(super) fn check_walk(state: &molt_core::CheckpointState, change: &ChainChange) -> Result<(), String> {
    if sets_feature(change, CONSULATE_FEATURE) {
        if !followed() {
            return Err(NOT_IN_THIS_BUILD.into());
        }
        if !blob_block_v2(state) {
            return Err("the consulate requires block-v2".into());
        }
    }
    if sets_feature(change, CONSULATE_BOTS_FEATURE) {
        if !bots_followed() {
            return Err(BOTS_NOT_IN_THIS_BUILD.into());
        }
        if !rank::blob_enables(state, CONSULATE_FEATURE) && !sets_feature(change, CONSULATE_FEATURE) {
            return Err(format!("consulate-bots: {BOTS_NEED_CONSULATE}"));
        }
    }
    let ChainChange::Applied { surface: Surface::Consulate, payload, .. } = change else {
        return Ok(());
    };
    if !rank::blob_enables(state, CONSULATE_FEATURE) {
        return Err("consulate not enabled".into());
    }
    if is_bot_op(payload) && !rank::blob_enables(state, CONSULATE_BOTS_FEATURE) {
        return Err("consulate-bots not enabled".into());
    }
    consulate::check(payload).map(|_| ()).map_err(|e| format!("consulate {e}"))
}

/// Checks a served cut state: a founding never ratifies either feature, a
/// group and a bot's entry need theirs enabled, and a fold can have made it.
pub(super) fn check_blob(blob: &molt_core::CheckpointState) -> Result<(), String> {
    let ratified = |key: &str| blob.founding_features.as_ref().is_some_and(|f| f.iter().any(|k| k == key));
    let founded = ratified(CONSULATE_FEATURE);
    let on = rank::blob_enables(blob, CONSULATE_FEATURE);
    let group = blob.applied.iter().find(|(s, _)| *s == Surface::Consulate);
    if on && !followed() {
        return Err(NOT_IN_THIS_BUILD.into());
    }
    if founded || (on && !blob_block_v2(blob)) || (group.is_some() && !on) {
        return Err("the consulate requires an enabling vote and block-v2".into());
    }
    let bots_on = rank::blob_enables(blob, CONSULATE_BOTS_FEATURE);
    if bots_on && !bots_followed() {
        return Err(BOTS_NOT_IN_THIS_BUILD.into());
    }
    let has_bots = group.is_some_and(|(_, list)| list.iter().any(|(_, p)| is_bot_op(p) || is_kept(p)));
    if ratified(CONSULATE_BOTS_FEATURE) || (bots_on && !on) || (has_bots && !bots_on) {
        return Err("consulate-bots requires an enabling vote and the consulate".into());
    }
    group.map_or(Ok(()), |(_, list)| consulate::check_group(list)).map_err(|e| format!("consulate {e}"))
}

impl State {
    /// Folds a verified Consulate block into the live projection.
    pub(super) fn project_consulate(live: &mut ConsulateLive, id: u64, payload: &Value) {
        let gen_of = |live: &ConsulateLive| {
            let key = payload.get("key").and_then(Value::as_str)?;
            consulate::key_of(&live.group, key).map(|k| k.gen)
        };
        let before = gen_of(live);
        match consulate::fold(&mut live.group, id, payload) {
            Ok(effect) => {
                if before.is_some() && gen_of(live) > before {
                    live.renewals.insert(id);
                }
                live.effects.insert(id, effect);
            }
            // the walk refuses such a block
            Err(e) => tracing::error!(id, error = %e, "consulate=unfolded"),
        }
    }

    /// The generic readers see the group beside the other surfaces'.
    pub(super) fn set_consulate(&mut self, live: ConsulateLive) {
        let entries: Vec<_> = live.group.iter().map(|(id, p)| (Some(*id), p.clone())).collect();
        if entries.is_empty() {
            self.chain.applied.remove(&Surface::Consulate);
        } else {
            self.chain.applied.insert(Surface::Consulate, entries);
        }
        self.chain.consulate = live;
    }

    /// The live projection of a cut's state, before the blocks above it.
    pub(crate) fn consulate_seed(&self) -> ConsulateLive {
        let blob = self.chain.checkpoint_blob.as_ref();
        let group = blob.and_then(|b| b.applied.iter().find(|(s, _)| *s == Surface::Consulate));
        ConsulateLive { group: group.map(|(_, list)| list.clone()).unwrap_or_default(), ..ConsulateLive::default() }
    }

    /// What the applied operation `id` did. `None`: not applied here, or
    /// folded below the cut without an entry left, which no holder can tell.
    pub(crate) fn consulate_effect(&self, id: u64) -> Option<Effect> {
        let live = &self.chain.consulate;
        let kept = || live.group.iter().any(|(i, _)| *i == id).then_some(Effect::Took);
        live.effects.get(&id).copied().or_else(kept)
    }

    /// The charter enables the Consulate, whatever its mode.
    pub(crate) fn consulate_enabled(&self) -> bool {
        self.effective_features().iter().any(|f| f == CONSULATE_FEATURE)
    }

    /// The switch as it stands.
    pub(crate) fn consulate_mode(&self) -> Mode {
        consulate::mode_of(&self.chain.consulate.group)
    }

    /// This build's own switch.
    pub(crate) fn consulate_ready(&self) -> bool {
        #[cfg(test)]
        let ready = self.chain.consulate_ready_override.unwrap_or(CONSULATE_READY);
        #[cfg(not(test))]
        let ready = CONSULATE_READY;
        ready
    }

    /// Why the key cannot be enabled now: this build's own switch, then the
    /// rank's gates.
    pub(crate) fn consulate_not_ready(&self) -> Option<String> {
        if !self.consulate_ready() {
            return Some("consulate unavailable".to_string());
        }
        self.upgrade_not_ready(CONSULATE_CAP)
    }

    /// The charter enables bots, whatever the Consulate's mode.
    pub(crate) fn bots_enabled(&self) -> bool {
        self.effective_features().iter().any(|f| f == CONSULATE_BOTS_FEATURE)
    }

    /// This build's own switch for the bots.
    fn bots_ready(&self) -> bool {
        #[cfg(test)]
        let ready = self.chain.bots_ready_override.unwrap_or(CONSULATE_BOTS_READY);
        #[cfg(not(test))]
        let ready = CONSULATE_BOTS_READY;
        ready
    }

    /// [`State::consulate_not_ready`] for the bots, in a vote that sets the
    /// Consulate too or not.
    pub(crate) fn bots_not_ready(&self, with_consulate: bool) -> Option<String> {
        if !self.bots_ready() {
            return Some("bots unavailable".to_string());
        }
        if !self.consulate_enabled() && !with_consulate {
            return Some(BOTS_NEED_CONSULATE.to_string());
        }
        self.upgrade_not_ready(CONSULATE_BOTS_CAP)
    }

    /// Why this seat does not sign `change` now: it enables the Consulate or
    /// its bots while a gate is shut.
    pub(super) fn consulate_enable_blocker(&self, change: &ChainChange) -> Option<String> {
        let sets = sets_feature(change, CONSULATE_FEATURE);
        let new = sets && !self.consulate_enabled();
        let bots = sets_feature(change, CONSULATE_BOTS_FEATURE) && !self.bots_enabled();
        new.then(|| self.consulate_not_ready()).flatten().or_else(|| bots.then(|| self.bots_not_ready(sets)).flatten())
    }

    /// The feature `payload` waits for, once the Consulate is on.
    fn bots_missing(&self, payload: &Value) -> Option<molt_core::MoltError> {
        let missing = is_bot_op(payload) && !self.bots_enabled();
        missing.then_some(molt_core::MoltError::FeatureDisabled(CONSULATE_BOTS_FEATURE))
    }

    /// [`State::require_feature`] for one operation: the switch and a revoke
    /// pass while the Consulate is off, and what `diplomacy_passes_off` names.
    pub(crate) fn require_op(&self, surface: Surface, payload: &Value) -> Result<(), molt_core::MoltError> {
        let op = payload.get("op").and_then(Value::as_str);
        if surface == Surface::Consulate && matches!(op, Some("mode" | "key_revoke")) && self.consulate_enabled() {
            return Ok(());
        }
        if surface == Surface::Diplomacy && self.diplomacy_passes_off(payload) {
            return Ok(());
        }
        self.require_feature(surface)?;
        match surface {
            Surface::Consulate => self.bots_missing(payload).map_or(Ok(()), Err),
            _ => Ok(()),
        }
    }

    /// Why the fold would not take `payload` on this head.
    pub(crate) fn consulate_refusal(&self, payload: &Value) -> Option<ConsulateRefusal> {
        match consulate::verdict(&self.chain.consulate.group, payload) {
            Err(e) => Some(ConsulateRefusal::Malformed(e)),
            Ok(Effect::Void(why)) => Some(ConsulateRefusal::Void(why)),
            Ok(Effect::Took) => None,
        }
    }

    /// Why this seat does not sign the Consulate operation `payload` now.
    pub(super) fn consulate_sign_blocker(&self, payload: &Value) -> Option<String> {
        if !self.consulate_enabled() {
            return Some(molt_core::MoltError::FeatureDisabled(CONSULATE_FEATURE).to_string());
        }
        if let Some(e) = self.bots_missing(payload) {
            return Some(e.to_string());
        }
        self.consulate_refusal(payload)
            .or_else(|| self.ext_sign_blocker(payload))
            .map(|r| molt_core::MoltError::Consulate(r).to_string())
    }

    /// The walk would refuse `change` on this head: sealing it pins the
    /// height. A void operation still seals.
    pub(super) fn consulate_unsealable(&self, change: &ChainChange) -> bool {
        let new = sets_feature(change, CONSULATE_FEATURE) && !self.consulate_enabled();
        if new && (!followed() || self.block_v2_from().is_none()) {
            return true;
        }
        if sets_feature(change, CONSULATE_BOTS_FEATURE) && !self.bots_enabled() {
            return !bots_followed() || !(self.consulate_enabled() || sets_feature(change, CONSULATE_FEATURE));
        }
        let ChainChange::Applied { surface: Surface::Consulate, payload, .. } = change else {
            return false;
        };
        !self.consulate_enabled() || self.bots_missing(payload).is_some() || consulate::check(payload).is_err()
    }

    /// Why no later block makes the open card `payload` take effect.
    pub(crate) fn consulate_moot(&self, payload: &Value) -> Option<String> {
        match self.consulate_refusal(payload)? {
            ConsulateRefusal::Void(why) if !why.is_lasting() || self.chain_behind() => None,
            r => Some(r.to_string()),
        }
    }

    /// An applied operation: a void one is logged, a renewal starts its
    /// overlap, and a selection the `off` just hid moves to the chat.
    pub(super) fn after_consulate_applied(&mut self, id: u64) {
        self.note_key_renewal(id);
        if let Some(Effect::Void(why)) = self.consulate_effect(id) {
            tracing::info!(id, reason = %why, "consulate=void");
        }
        if self.session.surface == Surface::Consulate && self.consulate_mode().value == ModeValue::Off {
            self.session.surface = Surface::Chat;
            self.session.view = Surface::Chat.default_view().to_string();
            self.emit_session(crate::SessionScope::Full);
        }
    }
}
