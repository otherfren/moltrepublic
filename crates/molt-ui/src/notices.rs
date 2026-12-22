// SPDX-License-Identifier: GPL-3.0-or-later
//! The coalesced desktop notifications (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.4):
//! every trigger the wake knows, under the same `wake_on` switches.
//! Pure; the window wiring is `actions/wake.rs`.

use std::collections::BTreeSet;

use molt_core::wake::EXTERNAL_REASON;
use molt_core::{Event, Surface};

use crate::i18n::Lexicon;

/// The notification an engine event raises for seat `me`: the
/// `wake_on` reason and, for a poke, who poked.
pub(crate) fn notice_reason(ev: &Event, me: &str) -> Option<(&'static str, String)> {
    match ev {
        Event::Proposed { by, external: true, .. } if by != me => Some((EXTERNAL_REASON, String::new())),
        Event::Proposed { by, .. } if by != me => Some(("vote_pending", String::new())),
        // the engine's `board` wake (C§8) fires no event: any applied package stands in
        Event::Applied { surface: Surface::Quests, .. } => Some(("board", String::new())),
        Event::Poked { by, to } if to == me => Some(("poked", by.clone())),
        _ => None,
    }
}

/// The coalesced notifications: every trigger the wake knows, under
/// the same `wake_on` switches, one toast per burst.
#[derive(Default)]
pub(crate) struct Notices {
    reasons: BTreeSet<&'static str>,
    pokers: Vec<String>,
}

impl Notices {
    /// Mark one trigger; `true` when it armed an empty batch (start the
    /// coalescing timer).
    pub(crate) fn note(&mut self, reason: &'static str, wake_on: &[String]) -> bool {
        if !wake_on.iter().any(|r| r == reason) {
            return false;
        }
        let armed = self.reasons.is_empty();
        self.reasons.insert(reason);
        armed
    }

    /// A poke to this seat, with who poked.
    pub(crate) fn note_poke(&mut self, by: &str, wake_on: &[String]) -> bool {
        let armed = self.note("poked", wake_on);
        if self.reasons.contains("poked") && !self.pokers.iter().any(|p| p == by) {
            self.pokers.push(by.to_string());
        }
        armed
    }

    /// The batch as one toast, emptied.
    pub(crate) fn take(&mut self, l: &Lexicon, poked: &str) -> Option<String> {
        let reasons = std::mem::take(&mut self.reasons);
        let pokers = std::mem::take(&mut self.pokers);
        let mut parts = Vec::new();
        if reasons.contains("poked") && !pokers.is_empty() {
            parts.push(format!("{} {poked}", pokers.join(", ")));
        }
        if reasons.contains("vote_pending") || reasons.contains(EXTERNAL_REASON) {
            parts.push(l.nt_vote.to_string());
        }
        if reasons.contains("board") {
            parts.push(l.nt_board.to_string());
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}
