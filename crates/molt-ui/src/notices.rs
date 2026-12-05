// SPDX-License-Identifier: GPL-3.0-or-later
//! The coalesced desktop notifications (`docs_archive/kanban/kanban_workflows.md`
//! §8): every trigger the wake knows, under the same `wake_on` switches.
//! Pure; the window wiring is `actions/wake.rs`.

use std::collections::BTreeSet;

use molt_core::wake::WakeAction;
use molt_core::{Event, Surface};

use crate::i18n::Lexicon;

/// The notification an engine event raises for seat `me` (§8): the
/// `wake_on` reason and, for a poke, who poked.
pub(crate) fn notice_reason(ev: &Event, me: &str) -> Option<(&'static str, String)> {
    match ev {
        Event::Proposed { by, .. } if by != me => Some(("vote_pending", String::new())),
        Event::Applied { surface: Surface::Quests, .. } => Some(("kanban", String::new())),
        Event::Poked { by, to } if to == me => Some(("poked", by.clone())),
        _ => None,
    }
}

/// The coalesced notifications (§8): every trigger the wake knows, under
/// the same `wake_on` switches, one toast per burst.
#[derive(Default)]
pub(crate) struct Notices {
    reasons: BTreeSet<&'static str>,
    pokers: Vec<String>,
    pub(crate) seen_starts: BTreeSet<String>,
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

    /// Appointment starts not toasted yet: one `task_start` trigger.
    pub(crate) fn note_starts(&mut self, actions: &[WakeAction], wake_on: &[String]) -> bool {
        let mut fresh = false;
        for a in actions {
            // the engine's fire key (`StartDue::key`): a moved start is new
            if let WakeAction::TaskStart { task, begins, .. } = a {
                fresh |= self.seen_starts.insert(format!("{task}@{begins}"));
            }
        }
        fresh && self.note("task_start", wake_on)
    }

    /// The batch as one toast, emptied.
    pub(crate) fn take(&mut self, l: &Lexicon, poked: &str) -> Option<String> {
        let reasons = std::mem::take(&mut self.reasons);
        let pokers = std::mem::take(&mut self.pokers);
        let mut parts = Vec::new();
        if reasons.contains("poked") && !pokers.is_empty() {
            parts.push(format!("{} {poked}", pokers.join(", ")));
        }
        for (r, text) in [("vote_pending", l.kb_n_vote), ("kanban", l.kb_n_kanban), ("task_start", l.kb_n_start)] {
            if reasons.contains(r) {
                parts.push(text.to_string());
            }
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}
