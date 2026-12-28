// SPDX-License-Identifier: GPL-3.0-or-later

//! Keep decisions while the writer catches up. Recheck them against the saved head.
use std::collections::BTreeMap;

use super::*;

pub(crate) const DISK_WAIT: &str = "waiting for disk";

#[derive(Default)]
pub(crate) struct DiskWait {
    pub(super) votes: bool,
    pub(super) cuts: BTreeSet<u64>,
    pub(crate) branches: BTreeMap<u64, (String, bool)>,
    pub(super) claim: bool,
    pub(super) snapshot: bool,
}

impl State {
    // Rebase can run before the batch reaches its blocking write.
    pub(super) fn chain_will_change(&mut self) {
        self.chain.unsaved |= self.active.is_some();
        #[cfg(test)]
        if self.chain.lock.fail_chain_writes {
            self.chain.unsaved = true;
        }
    }

    pub(super) fn chain_signature(&self, bytes: &[u8]) -> Option<String> {
        let key = self.identity_sk.as_ref()?;
        (!self.chain.unsaved).then(|| molt_storage::identity_sign(key, bytes))
    }

    pub(crate) fn vote_waits_for_disk(&self, id: u64) -> bool {
        (self.chain.unsaved || self.wallet_waits_for_disk(id))
            && (self.chain.lock.approved_forced.contains(&id) || self.standing_unsigned(id))
    }

    pub(crate) fn resume_after_chain_write(&mut self) {
        if self.chain.unsaved || self.seat_stopped() || self.branch_abandoned() {
            return;
        }
        let wait = std::mem::take(&mut self.chain.disk_wait);
        // A chain write cannot replace the snapshot of a still unsigned purse vote.
        self.chain.disk_wait.snapshot = wait.snapshot && self.purse.run.rewrite_owed;
        if wait.claim && self.hold_on() {
            self.send_head_statement();
        }
        for (id, (digest, ack)) in wait.branches {
            if self.chain.branch.file.cards.get(&id).is_some_and(|c| !c.sigs.contains_key(&self.member()))
                && self.cmd_approve_branch(id, &digest, ack).is_err()
                && self.chain.branch.unsaved
            {
                self.chain.disk_wait.branches.insert(id, (digest, ack));
            }
        }
        if wait.votes {
            self.resign_standing_approvals();
        }
        for id in wait.cuts {
            let Some(change) = self.proposal_change(id) else { continue };
            if let Some((upto, hash, kind)) = CutKind::of(&change) {
                self.receive_checkpoint_proposal(id, upto, hash, kind.wiki);
            }
        }
        self.lock_resume_after_save();
    }
}
