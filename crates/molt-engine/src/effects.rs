// SPDX-License-Identifier: GPL-3.0-or-later

//! What the effect gate holds back (`docs/chain/effect_gate_plan.md` §3,
//! §5: derived, never stored) and the operator release (OD3): every effect
//! of this seat waiting for final fires now. A retention waits but is never
//! released: it would drop chat a fork may still want.

use molt_core::{EffectWaiting, EffectsWait, GatedEffect, MoltError, Reply};

impl crate::State {
    /// This seat's effects whose block sits above `F`, lowest first.
    pub(crate) fn effects_waiting(&self) -> Vec<EffectWaiting> {
        let row = |effect, id: String, height| EffectWaiting { effect, id, height };
        let mut out: Vec<EffectWaiting> = Vec::new();
        out.extend(self.vault_answers_waiting().into_iter().map(|(id, h)| row(GatedEffect::VaultAnswer, id, h)));
        out.extend(self.wallet_purse_waiting().map(|(id, h)| row(GatedEffect::Purse, id.to_string(), h)));
        let (forgets, drops) = self.files_effects_waiting();
        out.extend(forgets.into_iter().map(|(id, h)| row(GatedEffect::FileForget, id.to_string(), h)));
        out.extend(drops.into_iter().map(|(id, h)| row(GatedEffect::MirrorDrop, id.to_string(), h)));
        out.extend(self.retention_waiting().into_iter().map(|(id, h)| row(GatedEffect::Retention, id.to_string(), h)));
        out.sort_by(|a, b| a.height.cmp(&b.height).then(a.effect.cmp(&b.effect)).then(a.id.cmp(&b.id)));
        out
    }

    /// F moves on a head report and the beat fires what passed it, neither
    /// with an event: the 1 s tick tells the frontends once either changes.
    pub(crate) fn effects_tick(&mut self) {
        let seen = (self.final_height(), self.effects_waiting().len());
        if seen != self.effects_seen {
            self.effects_seen = seen;
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// The waiting line: how many, and the seats `F` waits for.
    pub(crate) fn effects_wait(&self) -> EffectsWait {
        let count = self.effects_waiting().len();
        if count == 0 {
            return EffectsWait::default();
        }
        let seats = self.final_wait();
        EffectsWait {
            count: u32::try_from(count).unwrap_or(u32::MAX),
            line: molt_core::effects_wait_line(count, &seats),
            seats,
        }
    }

    pub(crate) fn cmd_release_effects(&mut self) -> Result<Reply, MoltError> {
        if self.branch_abandoned() {
            return Err(MoltError::Branch(crate::chain::branch::ABANDONED.to_string()));
        }
        let (forgot, dropped) = self.files_release();
        let released = [
            ("vault_answer", self.vault_release_answers()),
            ("purse", self.wallet_release_purse()),
            ("file_forget", forgot),
            ("mirror_drop", dropped),
        ];
        let count: usize = released.iter().map(|(_, n)| n).sum();
        let by: Vec<String> = released.iter().filter(|(_, n)| *n > 0).map(|(e, n)| format!("{e}:{n}")).collect();
        tracing::info!(count, by = %by.join(","), "effects=released");
        // a stale button gets its answer: the line redraws either way
        self.effects_seen = (self.final_height(), self.effects_waiting().len());
        self.emit_session(crate::SessionScope::Full);
        Ok(Reply::Released { count })
    }
}
