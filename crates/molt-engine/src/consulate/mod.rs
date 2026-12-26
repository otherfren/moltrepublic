// SPDX-License-Identifier: GPL-3.0-or-later

//! The Consulate's own commands (`docs_archive/consulate/consulate.md`): each opens an
//! ordinary card; what a block does is `chain/consulate.rs`.

use molt_core::chain::CONSULATE_BOTS_FEATURE;
use molt_core::consulate::{
    key_of, settings_of, ConsulateOp, ConsulateRefusal, Limits, Mode, ModeValue, Settings, VoidReason, BYTES_MAX, BYTES_MIN,
};
use molt_core::{MoltError, Reply, Surface};
use serde_json::Value;

pub(crate) mod bots;
pub(crate) mod client;
pub(crate) mod files;
pub(crate) mod keys;
pub(crate) mod members;
pub(crate) mod release;
pub(crate) mod thread;

/// The request or message a card is about.
pub(crate) fn root_of(payload: &Value) -> Option<&str> {
    let field = |f: &str| payload.get(f).and_then(Value::as_str);
    match field("op")? {
        "approach" | "answer" | "discard" => field("request"),
        "message" => field("id"),
        _ => None,
    }
}

fn refused(r: ConsulateRefusal) -> MoltError {
    MoltError::Consulate(r)
}

/// The revision a change of `rev` carries.
fn next(rev: u32) -> Result<u32, MoltError> {
    rev.checked_add(1).ok_or(refused(ConsulateRefusal::Void(VoidReason::Stale)))
}

fn payload(op: &ConsulateOp) -> Result<Value, MoltError> {
    serde_json::to_value(op).map_err(|e| MoltError::Engine(e.to_string()))
}

impl crate::State {
    /// Before a secret is drawn for a card nobody would sign.
    fn sendable(bytes: Option<u32>) -> Result<(), MoltError> {
        if bytes.is_some_and(|b| b > BYTES_MAX) {
            let why = format!("bytes: {BYTES_MIN} to {BYTES_MAX}");
            return Err(refused(ConsulateRefusal::Malformed(why)));
        }
        Ok(())
    }

    pub(crate) fn propose_consulate(&mut self, op: &ConsulateOp) -> Result<Reply, MoltError> {
        self.propose_payload(Surface::Consulate, payload(op)?)
    }

    /// Why the chain as it stands would make `op` void.
    pub(crate) fn consulate_voids(&self, op: &ConsulateOp) -> Result<Option<ConsulateRefusal>, MoltError> {
        Ok(self.consulate_refusal(&payload(op)?))
    }

    /// Why this seat would not sign `op`, going by its store.
    pub(crate) fn consulate_blocks(&self, op: &ConsulateOp) -> Result<Option<ConsulateRefusal>, MoltError> {
        Ok(self.ext_sign_blocker(&payload(op)?))
    }

    fn require_consulate(&self) -> Result<(), MoltError> {
        if self.consulate_enabled() {
            return Ok(());
        }
        Err(MoltError::FeatureDisabled(Surface::Consulate.as_str()))
    }

    fn require_bots(&self) -> Result<(), MoltError> {
        self.require_consulate()?;
        if self.bots_enabled() {
            return Ok(());
        }
        Err(MoltError::FeatureDisabled(CONSULATE_BOTS_FEATURE))
    }

    /// [`molt_core::Command::ConsulateSettings`].
    pub(crate) fn cmd_consulate_settings(
        &mut self,
        limits: Option<Limits>,
        retention_secs: Option<u32>,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Consulate)?;
        Self::sendable(limits.map(|l| l.bytes))?;
        let cur = settings_of(&self.chain.consulate.group);
        let new = Settings {
            rev: next(cur.rev)?,
            limits: limits.unwrap_or(cur.limits),
            retention_secs: retention_secs.unwrap_or(cur.retention_secs),
        };
        if (new.limits, new.retention_secs) == (cur.limits, cur.retention_secs) {
            return Err(refused(ConsulateRefusal::NoChange));
        }
        self.propose_consulate(&ConsulateOp::Settings(new))
    }

    /// [`molt_core::Command::ConsulateMode`].
    pub(crate) fn cmd_consulate_mode(&mut self, value: ModeValue) -> Result<Reply, MoltError> {
        self.require_consulate()?;
        let cur = self.consulate_mode();
        if cur.value == value {
            return Err(refused(ConsulateRefusal::NoChange));
        }
        let rev = next(cur.rev)?;
        let off_rev = if value == ModeValue::Off { rev } else { cur.off_rev };
        self.propose_consulate(&ConsulateOp::Mode(Mode { rev, value, off_rev }))
    }
}
