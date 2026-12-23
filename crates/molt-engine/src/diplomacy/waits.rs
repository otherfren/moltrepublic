// SPDX-License-Identifier: GPL-3.0-or-later

//! What this seat waits for by design, said to its members. Nothing is decided
//! by it.

use molt_core::diplomacy::{ModeValue, WaitReason, WaitView};

use crate::chain::finality::AppliedAt;
use crate::State;

pub(super) fn wait(why: WaitReason, seats: Vec<String>, secs: Option<u64>) -> WaitView {
    WaitView { why, seats, secs }
}

impl State {
    pub(super) fn dip_waits(&self) -> Vec<WaitView> {
        let mut out: Vec<_> = self.dip_sign_wait().into_iter().collect();
        out.extend(self.dip_key_wait().filter(|w| out.iter().all(|x| x.why != w.why)));
        out
    }

    /// What holds up all signing here, where there is a key to sign with.
    pub(super) fn dip_sign_wait(&self) -> Option<WaitView> {
        if self.dao.key().is_none() || self.dao_given_up() || self.branch_abandoned() || self.diplomacy_mode().value != ModeValue::On {
            return None;
        }
        if !self.dip.ext.open.as_ref()?.shelf.meta.synced {
            let why = if self.dao_hears() { WaitReason::Store } else { WaitReason::Relay };
            return Some(wait(why, Vec::new(), None));
        }
        self.dao_chain_wait()
    }

    fn dip_key_wait(&self) -> Option<WaitView> {
        let open = self.dao_open_vote();
        let voted = open.and_then(|id| match self.applied_at(id) {
            AppliedAt::Held(h) if !self.is_final(h) => Some(h),
            _ => None,
        });
        if let Some(height) = voted.or_else(|| self.dao_key_waiting().map(|(_, h)| h)) {
            let me = self.member();
            let lacks = |m: &String| *m != me && self.on_branch_height(m).map_or(true, |h| h < height);
            return Some(wait(WaitReason::KeyFinal, self.roster().into_iter().filter(lacks).collect(), None));
        }
        self.dao_run_wait(open?)
    }
}
