// SPDX-License-Identifier: GPL-3.0-or-later

//! The operator release of the effect gate (`docs/chain/effect_gate_plan.md`
//! §3, OD3): every effect of this seat waiting for final fires now.

use molt_core::{MoltError, Reply};

impl crate::State {
    pub(crate) fn cmd_release_effects(&mut self) -> Result<Reply, MoltError> {
        // one line per gated effect (G3 file forget and mirror drop, G5 purse)
        let released = [("vault_answer", self.vault_release_answers())];
        let count: usize = released.iter().map(|(_, n)| n).sum();
        let by: Vec<String> = released.iter().filter(|(_, n)| *n > 0).map(|(e, n)| format!("{e}:{n}")).collect();
        tracing::info!(count, by = %by.join(","), "effects=released");
        if count > 0 {
            self.emit_session(crate::SessionScope::Full);
        }
        Ok(Reply::Released { count })
    }
}
