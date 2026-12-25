// SPDX-License-Identifier: GPL-3.0-or-later

//! Diplomacy on the chain (`docs_archive/diplomacy/diplomacy.md`), as `consulate.rs` has it
//! for the Consulate, and the one check of a DAO key's record.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, PoisonError};

use molt_core::diplomacy::{
    self, founding_table_hash, DiplomacyRefusal, Effect, KeyProof, KeyRule, Mode, ModeValue, DIPLOMACY_CAP,
    DIPLOMACY_FEATURE, DIPLOMACY_READY,
};
use molt_core::{CheckpointState, MemberIdentity};
use molt_daokey::dkg;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::*;

/// The live twin of the group a walk carries.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct DiplomacyLive {
    /// The group, as `core/diplomacy.rs` reads it.
    pub(crate) group: Vec<(u64, Value)>,
    /// What each block above the anchor did, by proposal id.
    effects: BTreeMap<u64, Effect>,
    /// The keys that blocks above the anchor took out of the group.
    pub(crate) removed: Vec<RemovedKey>,
}

/// A key the group no longer names; until the block that removed it is final,
/// a branch choice may bring it back.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RemovedKey {
    /// The proposal whose block removed it.
    pub(crate) by: u64,
    /// Its entry.
    pub(crate) entry: (u64, Value),
    /// The compromise vote it was given up by, where its successor removed it.
    pub(crate) given_up: Option<u64>,
}

/// Verdicts kept. A check costs milliseconds and every look at a card asks.
const PROVEN_MAX: usize = 1024;

/// The verdict depends on the key's preimage alone, so all states share it.
#[derive(Default)]
struct Proven {
    verdicts: HashMap<[u8; 32], bool>,
    order: VecDeque<[u8; 32]>,
}

impl Proven {
    fn get(&self, key: &[u8; 32]) -> Option<bool> {
        self.verdicts.get(key).copied()
    }

    fn put(&mut self, key: [u8; 32], verdict: bool) {
        if self.verdicts.insert(key, verdict).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > PROVEN_MAX {
            if let Some(old) = self.order.pop_front() {
                self.verdicts.remove(&old);
            }
        }
    }
}

fn proven() -> std::sync::MutexGuard<'static, Proven> {
    static PROVEN: LazyLock<Mutex<Proven>> = LazyLock::new(Mutex::default);
    PROVEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Over all that `checks` reads: the run's hash binds the republic, the rule
/// and the founding table with its keys.
fn proof_key(run: &dkg::Run, p: &KeyProof) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(run.hash());
    h.update(p.transcript);
    // both lists have fixed-size entries; the first one's length parts them
    h.update(p.commitment.len().to_le_bytes());
    p.commitment.iter().for_each(|c| h.update(c));
    p.attestations.iter().for_each(|a| h.update(a));
    h.finalize().into()
}

#[cfg(test)]
thread_local!(pub(super) static PROOFS_RUN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });

#[cfg(test)]
thread_local!(pub(super) static NOT_FOLLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

/// This build follows a chain that enabled the feature.
fn followed() -> bool {
    #[cfg(test)]
    if NOT_FOLLOWED.with(std::cell::Cell::get) {
        return false;
    }
    DIPLOMACY_READY || cfg!(test)
}

/// What a key record is checked under: block 0 and nothing else, so a seat
/// on the whole chain and one on a cut answer alike.
struct Founding<'a> {
    republic_id: &'a str,
    m: u8,
    n: u8,
    table: &'a [MemberIdentity],
}

impl<'a> Founding<'a> {
    fn of_cut(blob: &'a CheckpointState) -> Self {
        Self { republic_id: &blob.republic_id, m: blob.rule_m, n: blob.rule_n, table: &blob.founding_identities }
    }

    /// Of a held chain: its cut, else its genesis. `None`: it has neither.
    fn of_chain(blob: Option<&'a CheckpointState>, blocks: &'a [ChainBlock]) -> Option<Self> {
        if let Some(blob) = blob {
            return Some(Self::of_cut(blob));
        }
        match blocks.first().map(|b| &b.change) {
            Some(ChainChange::Genesis { republic_id, rule_m, rule_n, identities, .. }) => {
                Some(Self { republic_id, m: *rule_m, n: *rule_n, table: identities })
            }
            _ => None,
        }
    }

    fn run(&self, init: u64, gen: u32, nonce: [u8; 32]) -> Option<dkg::Run> {
        let republic = hex::decode(self.republic_id).ok()?.try_into().ok()?;
        let (t, n) = (diplomacy::threshold(self.m), u16::from(self.n));
        dkg::Run::new(republic, init, gen, nonce, t, n, founding_table_hash(self.table)).ok()
    }

    fn proves(&self, p: &KeyProof) -> bool {
        let Some(run) = self.run(p.init, p.gen, p.run) else {
            return false;
        };
        let key = proof_key(&run, p);
        if let Some(known) = proven().get(&key) {
            return known;
        }
        let verdict = self.checks(&run, p);
        proven().put(key, verdict);
        verdict
    }

    fn checks(&self, run: &dkg::Run, p: &KeyProof) -> bool {
        #[cfg(test)]
        PROOFS_RUN.with(|c| c.set(c.get() + 1));
        let signed = |seat: u16, message: &[u8], sig: &[u8; 64]| {
            let row = usize::from(seat).checked_sub(1).and_then(|i| self.table.get(i));
            row.is_some_and(|r| molt_storage::identity_verify(&r.identity_pk, message, &hex::encode(sig)))
        };
        dkg::check_key_set(run, &p.transcript, &p.commitment, &p.attestations, &signed).is_ok()
    }

    /// The walk, the live projection and the vote check all come through here.
    fn with_rule<R>(&self, f: impl FnOnce(&KeyRule<'_>) -> R) -> R {
        f(&KeyRule::new(self.m, self.n, &|p| self.proves(p)))
    }
}

/// The refusal of a chain that enabled the feature, with the switch off.
const NOT_IN_THIS_BUILD: &str = "diplomacy: not in this build";

/// Checks a block of a walk before anything folds: the enabling vote needs
/// `block-v2`, an operation the enabled feature and a well-formed payload.
pub(super) fn check_walk(state: &CheckpointState, change: &ChainChange) -> Result<(), String> {
    if sets_feature(change, DIPLOMACY_FEATURE) {
        if !followed() {
            return Err(NOT_IN_THIS_BUILD.into());
        }
        if !blob_block_v2(state) {
            return Err("diplomacy requires block-v2".into());
        }
    }
    let ChainChange::Applied { surface: Surface::Diplomacy, payload, .. } = change else {
        return Ok(());
    };
    if !rank::blob_enables(state, DIPLOMACY_FEATURE) {
        return Err("diplomacy not enabled".into());
    }
    diplomacy::check(payload).map(|_| ()).map_err(|e| format!("diplomacy {e}"))
}

/// Folds a checked operation into the walk's group at `applied[at]`.
pub(super) fn fold_walk(state: &mut CheckpointState, at: usize, id: u64, payload: &Value) -> Result<(), String> {
    let CheckpointState { republic_id, rule_m, rule_n, founding_identities, applied, .. } = state;
    let founding = Founding { republic_id, m: *rule_m, n: *rule_n, table: founding_identities };
    let list = &mut applied[at].1;
    founding.with_rule(|rule| diplomacy::fold(list, rule, id, payload)).map_err(|e| format!("diplomacy {e}"))?;
    // a void first operation leaves no group behind
    if list.is_empty() {
        applied.remove(at);
    }
    Ok(())
}

/// Checks a served cut state: a founding never ratifies the feature, a group
/// needs it enabled, a fold can have made it, and every key in it proves
/// itself.
pub(super) fn check_blob(blob: &CheckpointState) -> Result<(), String> {
    let founded = blob.founding_features.as_ref().is_some_and(|f| f.iter().any(|k| k == DIPLOMACY_FEATURE));
    let on = rank::blob_enables(blob, DIPLOMACY_FEATURE);
    let group = blob.applied.iter().find(|(s, _)| *s == Surface::Diplomacy);
    if on && !followed() {
        return Err(NOT_IN_THIS_BUILD.into());
    }
    if founded || (on && !blob_block_v2(blob)) || (group.is_some() && !on) {
        return Err("diplomacy requires an enabling vote and block-v2".into());
    }
    if let Some((_, list)) = group {
        diplomacy::check_group(list).map_err(|e| format!("diplomacy {e}"))?;
    }
    if group.is_some_and(|(_, list)| !Founding::of_cut(blob).with_rule(|rule| diplomacy::keys_proven(list, rule))) {
        return Err("diplomacy: key not proven".into());
    }
    Ok(())
}

impl State {
    fn founding(&self) -> Option<Founding<'_>> {
        Founding::of_chain(self.chain.checkpoint_blob.as_ref(), &self.chain.blocks)
    }

    /// The run of generation `gen`, voted by proposal `init`, as every seat
    /// and every checker of its record names it.
    pub(crate) fn diplomacy_run(&self, init: u64, gen: u32, nonce: [u8; 32]) -> Option<dkg::Run> {
        self.founding()?.run(init, gen, nonce)
    }

    /// Folds a verified Diplomacy block into the live projection.
    pub(super) fn project_diplomacy(&self, live: &mut DiplomacyLive, id: u64, payload: &Value) {
        let Some(founding) = self.founding() else {
            tracing::error!(id, "diplomacy=unfolded error=no_founding");
            return;
        };
        let is = |p: &Value, op: &str| p.get("op").and_then(Value::as_str) == Some(op);
        let keyed = is(payload, "key_init") || is(payload, "key_set");
        let keys: Vec<_> = live.group.iter().filter(|(_, p)| keyed && is(p, "key_set")).cloned().collect();
        let given_up = diplomacy::key_init_of(&live.group).filter(|_| diplomacy::is_compromised(&live.group)).map(|(vote, _)| vote);
        match founding.with_rule(|rule| diplomacy::fold(&mut live.group, rule, id, payload)) {
            Ok(effect) => {
                let gone = keys.into_iter().filter(|(key, _)| live.group.iter().all(|(i, _)| i != key));
                live.removed.extend(gone.map(|entry| RemovedKey { by: id, entry, given_up }));
                live.effects.insert(id, effect);
            }
            // the walk refuses such a block
            Err(e) => tracing::error!(id, error = %e, "diplomacy=unfolded"),
        }
    }

    /// The generic readers see the group beside the other surfaces'.
    pub(super) fn set_diplomacy(&mut self, live: DiplomacyLive) {
        let entries: Vec<_> = live.group.iter().map(|(id, p)| (Some(*id), p.clone())).collect();
        if entries.is_empty() {
            self.chain.applied.remove(&Surface::Diplomacy);
        } else {
            self.chain.applied.insert(Surface::Diplomacy, entries);
        }
        self.chain.diplomacy = live;
        // read since the head moved, it would still say the old group
        self.dip.forget_group();
    }

    /// The live projection of a cut's state, before the blocks above it.
    pub(crate) fn diplomacy_seed(&self) -> DiplomacyLive {
        let blob = self.chain.checkpoint_blob.as_ref();
        let group = blob.and_then(|b| b.applied.iter().find(|(s, _)| *s == Surface::Diplomacy));
        DiplomacyLive { group: group.map(|(_, list)| list.clone()).unwrap_or_default(), effects: BTreeMap::new(), removed: Vec::new() }
    }

    /// What the applied operation `id` did. `None`: not applied here, or
    /// folded below the cut without an entry left, which no holder can tell.
    pub(crate) fn diplomacy_effect(&self, id: u64) -> Option<Effect> {
        let live = &self.chain.diplomacy;
        let kept = || live.group.iter().any(|(i, _)| *i == id).then_some(Effect::Took);
        live.effects.get(&id).copied().or_else(kept)
    }

    /// The charter enables Diplomacy, whatever its mode.
    pub(crate) fn diplomacy_enabled(&self) -> bool {
        self.effective_features().iter().any(|f| f == DIPLOMACY_FEATURE)
    }

    /// The switch as it stands.
    pub(crate) fn diplomacy_mode(&self) -> Mode {
        diplomacy::mode_of(&self.chain.diplomacy.group)
    }

    /// Why the key cannot be enabled now: this build's own switch, then the
    /// rank's gates.
    pub(crate) fn diplomacy_not_ready(&self) -> Option<String> {
        #[cfg(test)]
        let ready = self.chain.diplomacy_ready_override.unwrap_or(DIPLOMACY_READY);
        #[cfg(not(test))]
        let ready = DIPLOMACY_READY;
        if !ready {
            return Some("diplomacy unavailable".to_string());
        }
        self.upgrade_not_ready(DIPLOMACY_CAP)
    }

    /// Why this seat does not sign `change` now: it enables Diplomacy while
    /// a gate is shut.
    pub(super) fn diplomacy_enable_blocker(&self, change: &ChainChange) -> Option<String> {
        if !sets_feature(change, DIPLOMACY_FEATURE) || self.diplomacy_enabled() {
            return None;
        }
        self.diplomacy_not_ready()
    }

    /// `payload` may be put up and approved although Diplomacy is off.
    pub(super) fn diplomacy_passes_off(&self, payload: &Value) -> bool {
        self.diplomacy_enabled() && diplomacy::check(payload).is_ok_and(|op| op.passes_off())
    }

    /// Why the fold would not take `payload` on this head.
    pub(crate) fn diplomacy_refusal(&self, payload: &Value) -> Option<DiplomacyRefusal> {
        let Some(founding) = self.founding() else {
            return Some(DiplomacyRefusal::Malformed("no chain".into()));
        };
        let op = payload.get("op").and_then(Value::as_str);
        let keyed = matches!(op, Some("key_init" | "key_set"));
        if keyed && !crate::diplomacy::key_fits(diplomacy::threshold(founding.m), founding.n) {
            return Some(DiplomacyRefusal::TooManySeats);
        }
        let verdict = founding.with_rule(|rule| diplomacy::verdict(&self.chain.diplomacy.group, rule, payload));
        match verdict {
            Err(e) => Some(DiplomacyRefusal::Malformed(e)),
            Ok(Effect::Void(why)) => Some(DiplomacyRefusal::Void(why)),
            Ok(Effect::Took) => None,
        }
    }

    /// Why this seat does not sign the Diplomacy operation `payload` now.
    pub(super) fn diplomacy_sign_blocker(&self, payload: &Value) -> Option<String> {
        if !self.diplomacy_enabled() {
            return Some(molt_core::MoltError::FeatureDisabled(DIPLOMACY_FEATURE).to_string());
        }
        let why = self.diplomacy_refusal(payload).or_else(|| self.dip_text_missing(payload)).or_else(|| self.dip_unseen(payload));
        why.map(|r| molt_core::MoltError::Diplomacy(r).to_string())
    }

    /// The walk would refuse `change` on this head: sealing it pins the
    /// height. A void operation still seals.
    pub(super) fn diplomacy_unsealable(&self, change: &ChainChange) -> bool {
        if sets_feature(change, DIPLOMACY_FEATURE) && !self.diplomacy_enabled() {
            return !followed() || self.block_v2_from().is_none();
        }
        let ChainChange::Applied { surface: Surface::Diplomacy, payload, .. } = change else {
            return false;
        };
        !self.diplomacy_enabled() || diplomacy::check(payload).is_err()
    }

    /// Why no later block makes the open card `payload` take effect.
    pub(crate) fn diplomacy_moot(&self, payload: &Value) -> Option<String> {
        match self.diplomacy_refusal(payload)? {
            DiplomacyRefusal::Void(why) if !why.is_lasting() || self.chain_behind() => None,
            r => Some(r.to_string()),
        }
    }

    /// An applied operation: a void one is logged, and a selection the
    /// `off` just hid moves to the chat.
    pub(super) fn after_diplomacy_applied(&mut self, id: u64) {
        if let Some(Effect::Void(why)) = self.diplomacy_effect(id) {
            tracing::info!(id, reason = %why, "diplomacy=void");
        }
        if self.session.surface == Surface::Diplomacy && self.diplomacy_mode().value == ModeValue::Off {
            self.session.surface = Surface::Chat;
            self.session.view = Surface::Chat.default_view().to_string();
            self.emit_session(crate::SessionScope::Full);
        }
    }
}

#[cfg(test)]
mod proven_tests {
    use super::*;

    #[test]
    fn the_kept_verdicts_are_bounded() {
        let mut p = Proven::default();
        let key = |i: usize| {
            let mut k = [0; 32];
            k[..8].copy_from_slice(&i.to_le_bytes());
            k
        };
        for i in 0..PROVEN_MAX + 10 {
            p.put(key(i), i % 2 == 0);
            p.put(key(i), i % 2 == 0);
        }
        assert_eq!((p.verdicts.len(), p.order.len()), (PROVEN_MAX, PROVEN_MAX));
        assert_eq!((p.get(&key(9)), p.get(&key(10)), p.get(&key(11))), (None, Some(true), Some(false)));
    }
}
