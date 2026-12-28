// SPDX-License-Identifier: GPL-3.0-or-later

//! What the effect gate holds back (`docs_archive/chain/effect_gate_plan.md` §3,
//! §5: derived, never stored) and the operator release (OD3): every effect
//! released here skips the wait for final. A retention, a vault erasure and a
//! DAO key wait but are never released: a block may still need what they drop.
//! Nor is a Consulate decision: the DAO waits for final or ten minutes.

use molt_core::{EffectWaiting, EffectsWait, GatedEffect, MemberId, MoltError, Reply};

/// The release's refusal while [`crate::State::effects_fork_open`].
pub(crate) const FORK_OPEN: &str = "a fork is open";

impl crate::State {
    /// This seat's effects whose block sits above `F`, lowest first.
    pub(crate) fn effects_waiting(&self) -> Vec<EffectWaiting> {
        self.effects_pending().1
    }

    /// `(F for firing, the seats it waits for)` and
    /// [`Self::effects_waiting`], both readings computed once. A row is an
    /// effect not fired yet above the firing `F`; a retention lists above
    /// the reached `F` only (one that took effect is never listed again).
    pub(crate) fn effects_pending(&self) -> ((u64, Vec<MemberId>), Vec<EffectWaiting>) {
        let all = self.finality_all();
        let fin = (all.fire, all.fire_wait.clone());
        if all.fire >= self.chain.head.as_ref().map_or(0, |h| h.height) {
            return (fin, Vec::new());
        }
        struct Memo<'a>(&'a std::cell::RefCell<Option<crate::chain::finality::Finality>>);
        impl Drop for Memo<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().take();
            }
        }
        *self.finality_memo.borrow_mut() = Some(all);
        let _memo = Memo(&self.finality_memo);
        (fin, self.effects_rows())
    }

    fn effects_rows(&self) -> Vec<EffectWaiting> {
        let row = |effect, id: String, height| EffectWaiting { effect, id, height };
        let mut out: Vec<EffectWaiting> = Vec::new();
        out.extend(self.vault_answers_waiting().into_iter().map(|(id, h)| row(GatedEffect::VaultAnswer, id, h)));
        out.extend(crate::vault::initial::erasures_waiting(self).into_iter().map(|(id, h)| row(GatedEffect::VaultErase, id, h)));
        out.extend(self.wallet_purse_waiting().map(|(id, h)| row(GatedEffect::Purse, id.to_string(), h)));
        let (forgets, drops) = self.files_effects_waiting();
        out.extend(forgets.into_iter().map(|(id, h)| row(GatedEffect::FileForget, id.to_string(), h)));
        out.extend(drops.into_iter().map(|(id, h)| row(GatedEffect::MirrorDrop, id.to_string(), h)));
        out.extend(self.dao_key_waiting().into_iter().map(|(id, h)| row(GatedEffect::DaoKey, id.to_string(), h)));
        out.extend(self.dip_waiting().into_iter().map(|(id, h)| row(GatedEffect::DiplomacySend, id.to_string(), h)));
        out.extend(self.dip_erasures_waiting().into_iter().map(|(id, h)| row(GatedEffect::DiplomacyErase, id.to_string(), h)));
        out.extend(self.retention_waiting().into_iter().map(|(id, h)| row(GatedEffect::Retention, id.to_string(), h)));
        out.extend(self.consulate_waiting().into_iter().map(|(id, h)| row(GatedEffect::ConsulateRelease, id, h)));
        out.sort_by(|a, b| a.height.cmp(&b.height).then(a.effect.cmp(&b.effect)).then(a.id.cmp(&b.id)));
        out
    }

    /// F moves on a head report and the beat fires what passed it, neither
    /// with an event: the 1 s tick tells the frontends once either changes,
    /// or the release button's fork guard does.
    pub(crate) fn effects_tick(&mut self) {
        self.vault_finish_answers();
        let seen = self.effects_seen_now();
        if seen != self.effects_seen {
            self.effects_seen = seen;
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// The waiting line: how many, and the seats `F` waits for.
    pub(crate) fn effects_wait(&self) -> EffectsWait {
        let ((_, seats), waiting) = self.effects_pending();
        let count = waiting.len();
        if count == 0 {
            return EffectsWait::default();
        }
        let other_branch: Vec<MemberId> = seats.iter().filter(|m| self.chain.diverged.contains_key(*m)).cloned().collect();
        EffectsWait {
            count: u32::try_from(count).unwrap_or(u32::MAX),
            line: molt_core::effects_wait_line(count, &seats, &other_branch),
            seats,
            other_branch,
        }
    }

    /// `(F, effects waiting, fork open while any waits)`.
    fn effects_seen_now(&self) -> (u64, usize, bool) {
        let ((f, wait), waiting) = self.effects_pending();
        (f, waiting.len(), !waiting.is_empty() && self.effects_fork_open(&wait))
    }

    /// M2: the current fold may be the losing branch - a rival is buffered,
    /// a heard seat is on another branch, or a seat `F` waits for is.
    pub(crate) fn effects_fork_open(&self, final_wait: &[MemberId]) -> bool {
        self.chain_unsettled() || final_wait.iter().any(|m| self.chain.diverged.contains_key(m))
    }

    pub(crate) fn cmd_release_effects(&mut self) -> Result<Reply, MoltError> {
        if self.branch_abandoned() {
            return Err(MoltError::Branch(crate::chain::branch::ABANDONED.to_string()));
        }
        if self.effects_fork_open(&self.fire_wait()) {
            return Err(MoltError::Branch(FORK_OPEN.to_string()));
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
        self.effects_seen = self.effects_seen_now();
        self.emit_session(crate::SessionScope::Full);
        Ok(Reply::Released { count })
    }
}

#[cfg(test)]
pub(crate) mod test_hooks {
    thread_local! {
        /// How often the vault part of the list ran.
        pub(crate) static VAULT_PART: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// How often `F` was computed (not served from the memo).
        pub(crate) static FINALITY_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
}
