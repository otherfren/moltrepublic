// SPDX-License-Identifier: GPL-3.0-or-later

//! **Live threshold governance over the transport**: the ephemeral
//! signature collection ([`PendingApproval`]), signing + gossiping an
//! approval, collecting and verifying peers' signatures, sealing a block
//! at m (deterministic: the m lowest-named valid signers), the post-apply
//! bookkeeping every block runs (`after_block_applied`), the re-base of
//! standing approvals onto a new head, the holder's cached incremental
//! verification (`extend_own`), the inbound `Proposed`/`Approved` gossip
//! and the open-governance re-serve. The chain write (`persist_chain_now`)
//! lives here too: once per accepted batch, never per block.

use super::*;

/// Measurement seam: own standing approvals signed again, per card;
/// `None` (nothing kept) until a test arms it.
#[cfg(feature = "measure")]
pub(crate) static RESIGNS: std::sync::Mutex<Option<std::collections::BTreeMap<u64, u64>>> = std::sync::Mutex::new(None);

/// Restore cards remembered with the change that sealed them.
const SEALED_RESTORES_KEPT: usize = 64;

/// One voter is told its vote was dropped at most this often.
const VOTE_REFUSAL_DEBOUNCE_SECS: u64 = 30;

/// L3: open cards one proposer may hold at once — a flooding member can
/// only crowd itself (the shed card is re-earned by the WP2 re-serve).
/// A pre-v0.1.1 receiver charges a re-server for every card it relays:
/// a sender's cards beyond that miscount are dropped there, unseen by
/// the sender, until a later re-serve re-earns them.
pub(super) const OPEN_CARDS_PER_PROPOSER_MAX: usize = 64;

/// A2.2 seal pacing (mcp_agent_friction_fixes.md): over a real transport a
/// local seal waits this long after the head last moved - one propagation
/// round, so a contender for the fresh block can still win the tip
/// tie-break before anything is built on it. The tie-break only settles
/// the TIP; a burst of seals buried a contended slot and forked a live
/// republic three ways (F00). Loopback has no round to wait for.
pub(super) const SEAL_PACE_SECS: u64 = 5;

/// S5: how long a sealer gets before the next seat in line takes over.
/// A late takeover only delays, an early one forks; Tor alone costs a few
/// seconds per hop.
pub const SEALER_GRACE_SECS: u64 = 60;

/// Head+2 and catch-up share the same space and sender limits.
const PARKED_APPROVALS_MAX: usize = 256;
/// C4: parked entries one relaying sender may hold.
const PARKED_PER_SENDER_MAX: usize = 64;

/// B5: the blocker a relay change meets on a forked chain.
pub(crate) const RELAYS_WAIT: &str = "relays wait: chain diverged";
/// C5: what an approve answers while its relay change waits.
pub(crate) const APPROVAL_HELD: &str = "held - chain diverged";
/// B6: the blocker a cut meets on a forked chain.
pub(crate) const CUT_WAIT: &str = "cut waits: chain diverged";

/// A pool edit (`set_relays`).
fn is_relay_change(change: &ChainChange) -> bool {
    matches!(change, ChainChange::Applied { surface: Surface::Organization, payload, .. }
        if payload.get("op").and_then(serde_json::Value::as_str) == Some("set_relays"))
}

/// What the `rank`-th seat in line does `waited` seconds after a proposal
/// became sealable.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SealerWait {
    Seal,
    Wait,
    /// Its turn has come: first ask the peers for a block it missed.
    Ask,
}

/// How long the lock's takeover waits for answers after asking (one serve
/// debounce, so its request is not swallowed by a recent one). The free
/// fallback seals on answers, never on this clock (D1).
pub const FALLBACK_ASK_SECS: u64 = 30;

/// Rank 0 seals; a fallback asks once its turn came, then waits for the
/// seats ahead ([`State::line_ahead_clear`]).
pub(super) fn sealer_wait(rank: u64, waited: u64, grace: u64) -> SealerWait {
    if rank == 0 {
        SealerWait::Seal
    } else if waited >= rank.saturating_mul(grace) {
        SealerWait::Ask
    } else {
        SealerWait::Wait
    }
}

/// D1: one seat's newest answer to this node's turn ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnAnswer {
    /// The answerer's envelope seq.
    pub(crate) seq: u64,
    /// Its top sample's height.
    pub(crate) top: u64,
    pub(crate) sealing: bool,
}

/// D1: a fallback's wait at one target height.
#[derive(Debug, Clone, Default)]
pub(crate) struct TurnWait {
    pub(crate) target: u64,
    /// The head it builds on: a re-base at the same height is a new wait.
    pub(crate) prev: String,
    /// This node's own ask seqs for `target`.
    pub(crate) asks: std::collections::BTreeSet<u64>,
    /// `head_reports` at the first ask: an older build's report counts above it.
    pub(crate) mark: u64,
    pub(crate) answers: std::collections::BTreeMap<molt_core::MemberId, TurnAnswer>,
    /// A seat's incarnation changed: ask once more.
    pub(crate) reask: bool,
    /// The seats ahead not yet clear, as last judged.
    pub(crate) waits_on: Vec<molt_core::MemberId>,
    pub(crate) cleared: bool,
}

enum ParkDecision {
    Insert,
    Keep,
    Full,
    Reject,
}

/// B6 (D3): an approval for head+2, held until the head moves.
#[derive(Debug, Clone)]
pub(crate) struct ParkedApproval {
    pub(crate) height: u64,
    pub(crate) sig: String,
    /// The wire sender that relayed it (the per-sender cap).
    pub(crate) via: molt_core::MemberId,
    since: u64,
    reported_head: Option<u64>,
    restored: bool,
    /// Checked at park time against the registered change.
    pub(crate) verified: bool,
}

impl ParkedApproval {
    /// Who may replace whom: verified over the signer's own frame over a
    /// relayed copy.
    fn rank(&self, by: &str) -> u8 {
        if self.verified {
            2
        } else {
            u8::from(self.via == by)
        }
    }
}

/// The **ephemeral** signature collection for one pending proposal on a
/// chain-governed republic (never persisted; rebuilt from gossip). The
/// committer bundles these into a block once `sigs` reaches the threshold. A
/// re-base (the head advanced past `height`) clears it and re-signs.
#[derive(Debug, Clone, Default)]
pub(crate) struct PendingApproval {
    /// The chain height every signature here is bound to.
    pub height: u64,
    /// The head identity they are bound to, where signatures bind `prev`.
    pub prev: String,
    /// One signature per distinct member (latest wins).
    pub sigs: Vec<RosterAttestation>,
    /// Only relayed signatures may be replaced by another uncheckable relay.
    pub relayed_by: std::collections::BTreeMap<String, String>,
    /// Members whose CURRENT signature verified against the live target's
    /// approval bytes (L2): the DISPLAY reads only these — a raw collected
    /// sig could paint a forged stance onto a named seat. `try_commit`
    /// keeps its own authoritative filter; a sig unverifiable YET (its
    /// card has not landed) stays collected and is re-checked on arrival.
    pub verified: std::collections::BTreeSet<String>,
}

/// Whether `p` is the approval card of this membership change: the reserved
/// op + member (never wearable via cmd_propose).
fn is_membership_card(p: &molt_core::ProposalRecord, op: MembershipOp, member: &str) -> bool {
    let want = match op {
        MembershipOp::Restored => "restore_member",
        MembershipOp::Joined => "add_member",
    };
    p.surface == Surface::Organization
        && p.payload.get("op").and_then(serde_json::Value::as_str) == Some(want)
        && p.payload.get("member").and_then(serde_json::Value::as_str) == Some(member)
}

impl State {
    /// A workspace whose governance runs through the chain (real m-of-n
    /// signatures) rather than the single-operator path.
    pub(crate) fn is_chain_governed(&self) -> bool {
        self.chain.head.is_some()
    }

    /// The committed change a pending proposal would enact. A registered change
    /// (any kind — e.g. a `Membership` re-admission) wins; otherwise it is a
    /// gated `Applied` reconstructed from the surface proposal.
    pub(super) fn proposal_change(&self, id: u64) -> Option<ChainChange> {
        if let Some(change) = self.chain.proposal_changes.get(&id) {
            return Some(change.clone());
        }
        let p = self.proposals.get(&id)?;
        // a MEMBERSHIP record without its registered chain change must not
        // fall through to the Applied shape — an approve would then sign a
        // fabricated surface transition instead of the membership bytes
        // everyone else signs (the reserved ops below never pass
        // `validate_org_payload`, so no user proposal can wear them)
        if matches!(
            p.payload.get("op").and_then(serde_json::Value::as_str),
            Some("restore_member" | "add_member")
        ) {
            return None;
        }
        Some(ChainChange::Applied {
            proposal_id: id,
            surface: p.surface,
            payload: p.payload.clone(),
        })
    }

    /// Whether `id` may register `change`: free unless it already names a
    /// surface proposal (`self.proposals`) or a *different* pending chain
    /// change. Re-gossip of the identical change is idempotent (true). The
    /// shared collision guard for every peer-chosen proposal id
    /// (`receive_proposed` / `receive_membership_proposal` /
    /// `receive_checkpoint_proposal`) — see the security note there.
    pub(crate) fn id_free_for(&self, id: u64, change: &ChainChange) -> bool {
        // the identical change re-gossiped is idempotent — checked FIRST,
        // because a membership proposal now also owns a ProposalRecord under
        // its id (the approval surface), and reading that record as a
        // collision would refuse the legitimate re-serve of the very change
        // it belongs to
        if let Some(existing) = self.chain.proposal_changes.get(&id) {
            return existing == change;
        }
        match self.proposals.get(&id) {
            None => true,
            // a membership RECORD may precede its chain-side registration —
            // the log applier runs first in the same ingest turn. It is the
            // same proposal, not a collision, exactly when the record wears
            // this change's reserved op + member (a record can never wear
            // them via cmd_propose — validate_org_payload knows no such op).
            // The threshold stays the security gate, as it always was for
            // membership gossip.
            Some(p) => {
                let ChainChange::Membership { op, member, .. } = change else {
                    return false;
                };
                is_membership_card(p, *op, member)
            }
        }
    }

    /// Distinct collected approvals for a proposal (for the UI progress).
    pub(crate) fn chain_approval_count(&self, id: u64) -> usize {
        // L2: the DISPLAYED count is the verified one — raw collected sigs
        // could inflate progress with junk a peer gossiped
        let signed = self.chain.pending_sigs.get(&id).map(|p| p.verified.len()).unwrap_or(0);
        // B7: at a locked height intents are the voices (§9)
        let next = self.chain.head.as_ref().map_or(1, |h| h.height + 1);
        if self.lock_mode(next) == LockMode::Lock {
            signed.max(self.lock_voices(id))
        } else {
            signed
        }
    }

    /// Whether this seat approved the very change `id` names here.
    pub(crate) fn approves(&self, id: u64) -> bool {
        let Some(Some(given)) = self.chain.own_approvals.get(&id) else {
            return false;
        };
        self.proposal_change(id).is_some_and(|c| *given == Self::approval_digest(&c))
    }

    /// Height-free: a re-base moves the position, never the decision.
    pub(crate) fn approval_digest(change: &ChainChange) -> String {
        super::lock_wire::change_digest("", 0, change)
    }

    /// Record this seat's approval of `change` under `id`; `true` when it is
    /// new. A cut's co-signature attests a state and is no approval.
    pub(super) fn record_own_approval(&mut self, id: u64, change: &ChainChange) -> bool {
        if CutKind::of(change).is_some() {
            return false;
        }
        let digest = Some(Self::approval_digest(change));
        self.chain.own_approvals.insert(id, digest.clone()) != Some(digest)
    }

    /// The log's own `Approved` for `id`: `false` when nothing here carries
    /// that id. A membership card's change is not in the log's replay, so
    /// its approval waits to be proven.
    pub(crate) fn replay_own_approval(&mut self, id: u64) -> bool {
        if let Some(change) = self.proposal_change(id) {
            self.record_own_approval(id, &change);
            return true;
        }
        let card = self.proposals.contains_key(&id);
        if card {
            self.chain.own_approvals.entry(id).or_insert(None);
        }
        card
    }

    /// An approval loaded without its digest stands again only where a
    /// signature of this seat covers the change `id` names; else it goes
    /// and the member votes again.
    pub(crate) fn prove_own_approval(&mut self, id: u64) {
        if self.chain.head.is_none() || self.chain.own_approvals.get(&id) != Some(&None) {
            return;
        }
        let change = self.proposal_change(id);
        if change.is_none() && self.proposals.contains_key(&id) {
            return; // a membership card whose change is not registered yet
        }
        if change.as_ref().is_some_and(|c| CutKind::of(c).is_some()) {
            self.chain.own_approvals.remove(&id);
            return;
        }
        if let Some(c) = change.filter(|c| self.own_signature_covers(id, c)) {
            self.record_own_approval(id, &c);
            return;
        }
        tracing::info!(id, "own_approval=dropped reason=unproven");
        self.chain.own_approvals.remove(&id);
        let me = self.member();
        if let Some(p) = self.chain.pending_sigs.get_mut(&id) {
            p.sigs.retain(|a| a.member != me);
            p.verified.remove(&me);
        }
    }

    /// A signature of this seat over `change`: the collected one, or the
    /// one on the held block that sealed it.
    fn own_signature_covers(&self, id: u64, change: &ChainChange) -> bool {
        let Some(head) = self.chain.head.as_ref() else {
            return false;
        };
        let me = self.member();
        let own = |block: &ChainBlock| {
            super::verify::signed_by(&self.republic_id(), &head.identities, block, head.block_v2_from, &me)
        };
        let collected = self.chain.pending_sigs.get(&id).is_some_and(|p| {
            let at = self.chain.blocks.iter().find(|b| b.height == p.height).map(|b| b.prev.clone());
            let prev = at.or_else(|| (p.height == head.height + 1).then(|| head.hash.clone())).unwrap_or_default();
            own(&ChainBlock { height: p.height, prev, change: change.clone(), sigs: p.sigs.clone() })
        });
        collected || self.chain.blocks.iter().any(|b| b.change == *change && own(b))
    }

    /// The replay guard every AUTOMATIC co-sign runs (a consented restore,
    /// a matching checkpoint cut): does this node already hold its OWN
    /// signature for `id` at the current target height? A re-received frame
    /// must not amplify into fresh `Approved` gossip. Headless (no chain
    /// head) there is no target, hence nothing standing.
    pub(crate) fn own_signature_stands(&self, id: u64) -> bool {
        let Some(head) = self.chain.head.as_ref() else {
            return false;
        };
        let me = self.member();
        let target = head.height + 1;
        // B7: at a locked height the announced intent is the standing voice
        if self.lock_mode(target) == LockMode::Lock && self.chain.lock.intent_sent.contains(&id) {
            return true;
        }
        let bound = prev_bound(head.block_v2_from, target);
        self.chain.pending_sigs
            .get(&id)
            .is_some_and(|p| p.height == target && (!bound || p.prev == head.hash) && p.sigs.iter().any(|a| a.member == me))
    }

    /// What this seat signs for `change` at `height` on its head.
    pub(crate) fn signing_bytes_at(&self, height: u64, change: &ChainChange) -> Vec<u8> {
        let (prev, v2) = self.chain.head.as_ref().map_or((GENESIS_PREV, None), |h| (h.hash.as_str(), h.block_v2_from));
        signing_bytes(&self.republic_id(), height, prev, change, v2)
    }

    /// Signatures bound to a head this seat no longer holds at `height`.
    fn bound_elsewhere(&self, p: &PendingApproval, height: u64) -> bool {
        self.chain
            .head
            .as_ref()
            .is_some_and(|h| prev_bound(h.block_v2_from, height) && !p.prev.is_empty() && p.prev != h.hash)
    }

    /// Sign this node's approval of a proposal at the current head+1 and
    /// record + gossip it (the outbox fans the self-authored `Approved`
    /// envelope out over the mesh). Then try to seal. The proposer's own
    /// co-signature and every explicit approve funnel through here.
    /// Why this seat could not sign an approval of `id` right now - the
    /// silent early returns of [`Self::chain_sign_and_gossip_approval`],
    /// named, so `approve` can refuse instead of answering like a counted
    /// vote (field report v0.0.11, point 2). `None` = it can sign.
    pub(crate) fn sign_blocker(&self, id: u64) -> Option<String> {
        if self.identity_sk.is_none() {
            return Some("no signing key on this seat".to_string());
        }
        if self.chain.head.is_none() {
            return Some("no chain yet".to_string());
        }
        if self.branch_abandoned() {
            return Some(super::branch_run::ABANDONED.to_string());
        }
        if let Some(e) = self.seat_stop_error() {
            return Some(e.to_string());
        }
        // G: a chain that runs the lock is beyond this build: no signature
        if self.lock_chain_unsupported() {
            return Some(crate::chain::LOCK_CHAIN_UNSUPPORTED.to_string());
        }
        let Some(change) = self.proposal_change(id) else {
            return Some("change unknown here".to_string());
        };
        if matches!(&change, ChainChange::Applied { payload, .. } if !crate::proposals::whole_numbers(payload)) {
            return Some(crate::proposals::WHOLE_NUMBERS.to_string());
        }
        if let Some(why) = self.restore_sign_hold(id, &change) {
            return Some(why.to_string());
        }
        if CutKind::of(&change).is_some() && (self.vault_base_pending() || self.wiki_base_pending()) {
            return Some("base still loading".to_string());
        }
        if let ChainChange::Applied { surface: Surface::Vault, payload, .. } = &change {
            if let Err(why) = self.check_rotation_transition(payload) {
                return Some(why);
            }
        }
        if let Some(why) = self.lock_enable_blocker(&change) {
            return Some(why);
        }
        if let Some(why) = self.block_v2_enable_blocker(&change) {
            return Some(why);
        }
        if sets_feature(&change, molt_core::chain::VAULT_ROTATION_FEATURE) && !self.vault_rotation_enabled() {
            if let Some(why) = self.vault_rotation_not_ready() {
                return Some(why);
            }
        }
        if let Some(why) = self
            .rank_enable_blocker(&change)
            .or_else(|| self.hold_enable_blocker(&change))
            .or_else(|| self.consulate_enable_blocker(&change))
            .or_else(|| self.diplomacy_enable_blocker(&change))
        {
            return Some(why);
        }
        if let ChainChange::Applied { surface: Surface::Consulate, payload, .. } = &change {
            if let Some(why) = self.consulate_sign_blocker(payload) {
                return Some(why);
            }
        }
        if let ChainChange::Applied { surface: Surface::Diplomacy, payload, .. } = &change {
            if let Some(why) = self.diplomacy_sign_blocker(payload) {
                return Some(why);
            }
        }
        if let ChainChange::Applied { surface: Surface::Quests, payload, .. } = &change {
            if let Some(why) = self.wait_not_due(payload) {
                return Some(why);
            }
        }
        // item 3: a card registered before the mode turned on may be too
        // large for its lock frames - it stays open and withdrawable
        if let ChainChange::Applied { surface, payload, .. } = &change {
            if self.lock_enabled() {
                let framed = crate::proposals::lock_frame_plaintext_len(*surface, payload, &self.roster());
                let ceiling = crate::proposals::transport_plaintext_ceiling();
                if framed > ceiling {
                    return Some(format!("the proposal is {} KiB over what this republic's relays carry", (framed - ceiling).div_ceil(1024)));
                }
            }
        }
        if self.chain_unsettled() {
            if CutKind::of(&change).is_some() {
                return Some(CUT_WAIT.to_string());
            }
            // N6: a pool sealed on one branch only can strand the other
            if is_relay_change(&change) {
                return Some(RELAYS_WAIT.to_string());
            }
        }
        None
    }

    /// A peer is on another branch or blocks of one are held. No state
    /// tracks an attestation variant this node won, so it does not count.
    /// A diverged seat gone silent does not count either: only it could
    /// clear its entry.
    pub(crate) fn chain_unsettled(&self) -> bool {
        if !self.chain.fork_candidates.is_empty() {
            return true;
        }
        if self.chain.diverged.is_empty() {
            return false;
        }
        let silent: Vec<String> = self.chain_lag().silent.into_iter().map(|s| s.member).collect();
        self.chain.diverged.keys().any(|p| !silent.contains(p))
    }

    /// [`Self::chain_unsettled`] as far as it can still move a block here:
    /// a seat that parted at or below the final height cannot.
    pub(crate) fn heal_open(&self) -> bool {
        self.heal_open_besides(None)
    }

    /// [`Self::heal_open`], ignoring `seat`'s own entry as well.
    pub(crate) fn heal_open_besides(&self, seat: Option<&str>) -> bool {
        if !self.chain.fork_candidates.is_empty() {
            return true;
        }
        if self.chain.diverged.is_empty() {
            return false;
        }
        let silent: Vec<String> = self.chain_lag().silent.into_iter().map(|s| s.member).collect();
        self.chain.diverged.keys().any(|p| Some(p.as_str()) != seat && !silent.contains(p) && !self.parted_below_final(p))
    }

    /// B5: sign the held relay approvals once the chain has healed; the
    /// head-move twin is [`Self::rebase_pending_approvals`].
    pub(crate) fn sign_held_approvals(&mut self) {
        if !self.is_chain_governed() || self.chain_unsettled() {
            return;
        }
        for id in self.standing_ids() {
            if self.standing_unsigned(id) && self.proposal_change(id).is_some_and(|c| is_relay_change(&c))
                && self.sign_blocker(id).is_none()
            {
                self.chain_sign_and_gossip_approval(id);
            }
        }
    }

    // Signing can seal a block and rebase the remaining cards synchronously.
    fn standing_ids(&self) -> Vec<u64> {
        self.chain.own_approvals.keys().copied().collect()
    }

    pub(crate) fn standing_unsigned(&self, id: u64) -> bool {
        self.proposals.get(&id).is_some_and(|p| p.state == ProposalState::Proposed)
            && !self.own_signature_stands(id) && self.approves(id)
    }

    /// WP2: sign every standing approval at the current head+1, once per
    /// (card, height) - a signed one stands. Held relay decisions wait for
    /// [`Self::sign_held_approvals`]; inside a block batch nothing signs.
    pub(crate) fn resign_standing_approvals(&mut self) {
        if self.chain.head.is_none() || self.chain.resign_hold > 0 {
            return;
        }
        if self.chain.unsaved {
            self.chain.disk_wait.votes = true;
            return;
        }
        for id in self.standing_ids() {
            if self.standing_unsigned(id) && self.sign_blocker(id).as_deref() != Some(RELAYS_WAIT) {
                self.chain_sign_and_gossip_approval(id);
            }
        }
    }

    /// WP2: a peer may have dropped this seat's standing signatures while
    /// the two chains differed: re-send each one that stands, once per
    /// (card, head+1), and sign the rest.
    pub(crate) fn resend_standing_approvals(&mut self) {
        let Some(target) = self.chain.head.as_ref().map(|h| h.height + 1) else {
            return;
        };
        if self.chain.resign_hold > 0 {
            return;
        }
        let open: BTreeSet<u64> = self
            .chain
            .own_approvals
            .keys()
            .copied()
            .filter(|id| self.proposals.get(id).is_some_and(|p| p.state == ProposalState::Proposed) && self.approves(*id))
            .collect();
        self.chain.resent_at.retain(|id, _| open.contains(id));
        let standing: Vec<u64> = open
            .into_iter()
            .filter(|id| self.own_signature_stands(*id) && self.chain.resent_at.get(id) != Some(&target))
            .filter(|id| !self.ext_card_withdrawing(*id))
            .collect();
        for id in standing {
            self.chain.resent_at.insert(id, target);
            self.reserve_signatures(id);
        }
        self.resign_standing_approvals();
    }

    /// WP2: apply a batch of blocks; the standing approvals re-sign once,
    /// at the batch's final head.
    pub(super) fn in_block_batch<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.chain.resign_hold += 1;
        let out = f(self);
        self.chain.resign_hold -= 1;
        self.resign_standing_approvals();
        out
    }

    /// Gap 6: a standing approval of a restore card whose `seat still
    /// active` hold kept it unsigned is signed once that hold lifts (the
    /// override, the seat going quiet, C.10's evidence); no head move may
    /// follow to re-sign it.
    fn resign_lifted_restores(&mut self) {
        if self.chain.resign_hold > 0 {
            return;
        }
        let Some(target) = self.chain.head.as_ref().map(|h| h.height + 1) else {
            return;
        };
        self.chain.lifted_noted.retain(|(_, h)| *h == target);
        for id in self.standing_ids() {
            if !matches!(self.chain.proposal_changes.get(&id), Some(ChainChange::Membership { op: MembershipOp::Restored, .. }))
                || !self.standing_unsigned(id) || self.sign_blocker(id).is_some()
            {
                continue;
            }
            let Some(target) = self.chain.head.as_ref().map(|h| h.height + 1) else { return };
            self.chain.quiet_sign = !self.chain.lifted_noted.insert((id, target));
            self.chain_sign_and_gossip_approval(id);
            self.chain.quiet_sign = false;
        }
    }

    /// C5: [`APPROVAL_HELD`] while this seat's decision on `id` waits for
    /// the heal.
    pub(crate) fn approval_held(&self, id: u64) -> Option<String> {
        if self.vote_waits_for_disk(id) {
            return Some(super::DISK_WAIT.to_string());
        }
        let waits = self.approves(id)
            && !self.own_signature_stands(id)
            && self.sign_blocker(id).as_deref() == Some(RELAYS_WAIT);
        waits.then(|| APPROVAL_HELD.to_string())
    }

    pub(crate) fn chain_sign_and_gossip_approval(&mut self, id: u64) {
        if let Some(why) = self.sign_blocker(id) {
            // B5: the decision stands, the signature waits for the heal; no
            // Approved envelope carries it, so the snapshot does
            // gap 6: so does a restore this seat holds, until the hold lifts
            let held = why == RELAYS_WAIT || why == super::membership::OVERRIDE_FIRST;
            let change = self.proposal_change(id).filter(|_| held);
            // An operator may repeat a held relay vote after a refused snapshot.
            if change.is_some_and(|c| self.record_own_approval(id, &c) || why == RELAYS_WAIT) {
                if let Some(active) = &self.active {
                    self.vote_snapshot = Some(active.handle.vote_snapshot(self.snapshot_now()));
                }
            }
            // the re-base path re-signs a STANDING decision: never silent
            if why.starts_with(crate::board::WAIT_NOT_DUE) {
                tracing::debug!(id, reason = %why, "approval not signed");
            } else {
                tracing::warn!(id, reason = %why, "approval not signed");
            }
            return;
        }
        let (Some(_), Some(head)) = (self.identity_sk.as_ref(), self.chain.head.as_ref()) else {
            return;
        };
        let height = head.height + 1;
        let Some(change) = self.proposal_change(id) else {
            return;
        };
        // plan 1.3.15: no cut over a base (vault or wiki) not held here
        if CutKind::of(&change).is_some() && (self.vault_base_pending() || self.wiki_base_pending())
        {
            tracing::warn!(id, reason = "base_pending", "cut not signed");
            return;
        }
        if !self.own_signature_stands(id) && self.is_cut_too_large(&change) {
            tracing::warn!(id, reason = super::checkpoint::CUT_TOO_LARGE, "cut not signed");
            return;
        }
        // the vault gate holds on every path that signs, not only `approve`
        if let ChainChange::Applied { surface: Surface::Vault, payload, .. } = &change {
            if let Err(e) = self.vault_approve_check(payload) {
                tracing::warn!(id, error = %e, "vault: not signing");
                return;
            }
        }
        if let ChainChange::Applied { surface: Surface::Wallet, payload, .. } = &change {
            if let Err(e) = self.wallet_approve_check(payload) {
                tracing::info!(id, error = %e, "wallet: not signing");
                return;
            }
        }
        // Preserve the decision as on a disk wait. Restore and lock have their own signing gates.
        if !matches!(change, ChainChange::Membership { .. }) && self.lock_mode(height) == LockMode::Free
            && self.head_lag().blocker().is_some()
        {
            if CutKind::of(&change).is_some() {
                self.chain.height_claims.retry_cut = Some(id);
            } else {
                self.chain.height_claims.retry_votes = true;
                if self.record_own_approval(id, &change) {
                    self.chain.disk_wait.snapshot = true;
                }
            }
            return;
        }
        if self.chain.unsaved || self.wallet_waits_for_disk(id) {
            if CutKind::of(&change).is_some() {
                self.chain.disk_wait.cuts.insert(id);
            } else {
                self.chain.disk_wait.votes |= self.chain.unsaved;
                if self.record_own_approval(id, &change) {
                    self.chain.disk_wait.snapshot = true;
                }
            }
            return;
        }
        // B7: at a locked height the approval is an intent; a free signature
        // passes the lock's one gate, durable before it leaves
        match self.lock_mode(height) {
            LockMode::Lock => {
                self.lock_intent(id);
                return;
            }
            LockMode::Free => {
                if !self.lock_sign_freely(height) {
                    if !self.chain.quiet_sign {
                        tracing::warn!(id, height, "approval not signed reason=lock");
                    }
                    return;
                }
            }
        }
        if !self.ext_note_signed(height, &change) {
            return;
        }
        let Some(sig) = self.chain_signature(&self.signing_bytes_at(height, &change)) else { return };
        #[cfg(feature = "measure")]
        if self.approves(id) {
            if let Some(r) = RESIGNS.lock().ok().as_mut().and_then(|r| r.as_mut()) {
                *r.entry(id).or_default() += 1;
            }
        }
        let me = self.member();
        // the decision register (see `rebase_pending_approvals`)
        self.record_own_approval(id, &change);
        // the own signature is genuine by construction (L2)
        self.collect_sig(id, height, &me, &sig, true);
        if let Some(p) = self.chain.pending_sigs.get_mut(&id) {
            p.verified.insert(me.clone());
        }
        self.note_signer(&me, height);
        let env = self.make_env(
            me.clone(),
            WorkspaceEvent::Approved {
                id: ProposalId(id),
                by: me,
                height,
                sig,
            },
        );
        self.record(env);
        self.try_commit(id);
    }

    pub(crate) fn clear_waiting_votes(&mut self, id: u64) {
        self.chain.parked_approvals.retain(|(card, _), _| *card != id);
        self.chain.future_approvals.retain(|(card, _), _| *card != id);
        let applied = self.proposals.get(&id).is_some_and(|p| p.state == ProposalState::Applied);
        self.chain.waiting_from_disk.retain(|(s, after_apply)| s.vote.id != id || (applied && *after_apply));
    }

    /// D6: keep the collected voter set as record-side DISPLAY data before
    /// the ephemeral signatures are cleared at a seal — each holder shows
    /// the voices that reached IT (over-subscribed voters included); the
    /// block's m signatures stay the only chain truth. Called at EVERY
    /// terminal transition (G17, 2026-09-06): a decline, a withdraw and a
    /// superseded patch lose their collection to the next re-base, and a
    /// post-mortem must still read who voted how.
    pub(crate) fn stash_voted(&mut self, id: u64) {
        self.clear_waiting_votes(id);
        let members: Vec<molt_core::MemberId> = self
            .chain.pending_sigs
            .get(&id)
            .map(|s| s.sigs.iter().map(|a| a.member.clone()).collect())
            .unwrap_or_default();
        if members.is_empty() {
            return;
        }
        if let Some(p) = self.proposals.get_mut(&id) {
            for m in members {
                if !p.voted.contains(&m) {
                    p.voted.push(m);
                }
            }
        }
    }

    /// D4: the applied card's DISPLAY stamp - the block's `Committed`
    /// envelope ts, taken like `chain.block_ts` itself (the earliest seen
    /// wins, so two holders converge on one moment). 0 = the log never
    /// carried that envelope; the stamp stays unknown.
    pub(crate) fn stamp_applied_at(&mut self, proposal_id: u64, at: u64) {
        if at == 0 {
            return;
        }
        if let Some(p) = self.proposals.get_mut(&proposal_id) {
            let cur = p.applied_at;
            p.applied_at = if cur == 0 { at } else { cur.min(at) };
        }
    }

    /// Drop the ephemeral vote bookkeeping of a DECIDED proposal id: its
    /// collected signatures (the voter set is stashed for the display
    /// first) and its registered chain change. Idempotent.
    pub(super) fn forget_vote(&mut self, id: u64) {
        self.stash_voted(id);
        self.chain.pending_sigs.remove(&id);
        self.chain.proposal_changes.remove(&id);
        // gap 6: a displaced restore reopens under this id, unlifted
        self.recovery.overrides.remove(&id);
        if !self.proposals.contains_key(&id) {
            self.release_id(id);
        }
    }

    /// `id` names nothing here any more: this seat's approval and the
    /// intents go with it, or they would speak for the id's next change.
    pub(crate) fn release_id(&mut self, id: u64) {
        self.clear_waiting_votes(id);
        self.chain.own_approvals.remove(&id);
        self.chain.lock.intents.remove(&id);
        self.chain.lock.intent_sent.remove(&id);
        self.chain.lock.intent_at.remove(&id);
    }

    /// [`State::forget_vote`] for a sealed change that carries no proposal
    /// id (a Membership or Checkpoint block): every registered entry with
    /// exactly this content is decided — the sealer (which also cleans by
    /// id), every passive applier and a catch-up all settle identically.
    pub(super) fn forget_votes_for(&mut self, sealed: &ChainChange) {
        let ids: Vec<u64> = self
            .chain.proposal_changes
            .iter()
            .filter(|(_, c)| *c == sealed)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.forget_vote(id);
        }
    }

    /// Collect one signature into a proposal's pending set: dedup by member,
    /// and rebase the set to a newer `height` (dropping stale signatures) —
    /// a signature for an already-superseded height is ignored. A TERMINAL
    /// card collects nothing (D6): a post-seal approval must not resurrect
    /// the ephemeral set the seal just cleared.
    ///
    /// `verified` is the caller's verdict on THIS signature. Among two for
    /// one member the later one wins — unless the held one verifies and the
    /// new one does not: junk under a roster name must never evict a
    /// genuine approval (one insider could otherwise stall every vote), and
    /// under the OWN name an unverified signature is never held at all.
    pub(crate) fn collect_sig(
        &mut self,
        id: u64,
        height: u64,
        member: &str,
        sig: &str,
        verified: bool,
    ) {
        self.collect_sig_via(member, id, height, member, sig, verified);
    }

    pub(crate) fn collect_sig_via(&mut self, via: &str, id: u64, height: u64, member: &str, sig: &str, verified: bool) {
        if self
            .proposals
            .get(&id)
            .is_some_and(|p| p.state != ProposalState::Proposed)
        {
            return;
        }
        // L3: only roster members' signatures collect — dedup is by the
        // free-form member string, so distinct fake names grew one Vec
        // without bound. Roster membership (not link identity) is the rule:
        // the WP2 re-serve legitimately relays other members' signatures.
        let rostered = match self.chain.head.as_ref() {
            Some(h) => h.identities.iter().any(|i| i.member == member),
            // the log replay runs BEFORE the chain is adopted (the reopen
            // order), so the genesis roster is the only membership fact
            // available yet; `verified` stays false until the adoption
            None => self.roster().iter().any(|m| m == member),
        };
        if !rostered {
            return;
        }
        if !verified && member == self.member() {
            return;
        }
        // a set ahead of the head binds its predecessor once that arrives
        let head_hash = self
            .chain
            .head
            .as_ref()
            .filter(|h| h.height + 1 == height)
            .map(|h| h.hash.clone())
            .unwrap_or_default();
        let moved = self.chain.pending_sigs.get(&id).is_some_and(|p| p.height == height && self.bound_elsewhere(p, height));
        let entry = self.chain.pending_sigs.entry(id).or_default();
        if height > entry.height || moved {
            entry.height = height;
            entry.prev = head_hash;
            entry.sigs.clear();
            entry.relayed_by.clear();
            entry.verified.clear();
        } else if height < entry.height {
            return;
        } else if entry.prev.is_empty() {
            entry.prev = head_hash;
        }
        if !verified && entry.verified.contains(member) {
            return;
        }
        if via == member {
            entry.relayed_by.remove(member);
        } else {
            entry.relayed_by.insert(member.to_string(), via.to_string());
        }
        entry.sigs.retain(|a| a.member != member);
        // the REPLACED signature's verdict must not survive the replacement
        entry.verified.remove(member);
        entry.sigs.push(RosterAttestation {
            member: member.to_string(),
            sig: sig.to_string(),
        });
    }

    /// L2: does this (member, sig) verify against the LIVE target's
    /// approval bytes? Checkable only when the head exists, the height is
    /// the current target and the change is registered here — anything
    /// else is "not verifiable yet", which callers treat as not-displayed
    /// rather than dropped (liveness: an approval may outrun its card).
    fn approval_verifies(&self, id: u64, height: u64, member: &str, sig: &str) -> bool {
        let Some(head) = self.chain.head.as_ref() else {
            return false;
        };
        if height != head.height + 1 {
            return false;
        }
        let Some(change) = self.proposal_change(id) else {
            return false;
        };
        let bytes = self.signing_bytes_at(height, &change);
        head.identities
            .iter()
            .any(|i| i.member == member && molt_storage::identity_verify(&i.identity_pk, &bytes, sig))
    }

    /// L2: re-check every collected-but-unverified signature of `id` — the
    /// card (or its registered change) just landed, so sigs that outran it
    /// become displayable now.
    pub(crate) fn reverify_pending(&mut self, id: u64) {
        self.prove_own_approval(id);
        let Some(pending) = self.chain.pending_sigs.get(&id) else {
            return;
        };
        let height = pending.height;
        let candidates: Vec<(String, String)> = pending
            .sigs
            .iter()
            .filter(|a| !pending.verified.contains(&a.member))
            .map(|a| (a.member.clone(), a.sig.clone()))
            .collect();
        for (member, sig) in candidates {
            if self.approval_verifies(id, height, &member, &sig) {
                if let Some(p) = self.chain.pending_sigs.get_mut(&id) {
                    p.verified.insert(member.clone());
                }
                self.note_signer(&member, height);
            }
        }
    }

    /// Try to seal a block for a proposal that has gathered the threshold of
    /// valid, distinct signatures at the current head+1. Deterministic: the m
    /// lowest-named valid signers are chosen, so two nodes that both reach the
    /// threshold seal the byte-identical block (it self-dedups on receipt).
    pub(crate) fn try_commit(&mut self, id: u64) {
        let Some(head) = self.chain.head.clone() else {
            return;
        };
        // a chain that runs the lock is extended by the lock only
        if self.lock_chain_unsupported() || self.branch_abandoned() || self.seat_stopped() {
            return;
        }
        // already committed?
        if matches!(self.proposals.get(&id), Some(p) if p.state != ProposalState::Proposed) {
            return;
        }
        let target = head.height + 1;
        // item 7: a locked height is sealed by the lock alone
        if self.lock_mode(target) == super::LockMode::Lock {
            return;
        }
        let Some(change) = self.proposal_change(id) else {
            return;
        };
        let bytes = self.signing_bytes_at(target, &change);
        let Some(pending) = self.chain.pending_sigs.get(&id) else {
            return;
        };
        if pending.height != target {
            return; // stale set awaiting a re-base
        }
        // D2 (last vote counts): a CURRENT decliner's signature never
        // counts toward m — a stale re-served sig from a peer that missed
        // the decline must not seal a majority-declined proposal here. (A
        // block sealed elsewhere still wins on arrival; the chain is the
        // record.)
        let current_decliners: Vec<molt_core::MemberId> = self
            .proposals
            .get(&id)
            .map(|p| p.decliners.clone())
            .unwrap_or_default();
        let mut valid: Vec<RosterAttestation> = pending
            .sigs
            .iter()
            .filter(|a| {
                !current_decliners.contains(&a.member)
                    && head.identities.iter().any(|i| {
                        i.member == a.member
                            && molt_storage::identity_verify(&i.identity_pk, &bytes, &a.sig)
                    })
            })
            .cloned()
            .collect();
        valid.sort_by(|a, b| a.member.cmp(&b.member));
        valid.dedup_by(|a, b| a.member == b.member);
        // the restored member's consent is one distinct signer (recovery
        // approval design, 2026-08-08) — the sealer must count EXACTLY like
        // `verify_next`, or it seals blocks the verifiers reject. The consent
        // was validated when the change was registered; the member's own
        // roster signature (it is not on the mesh) cannot legitimately be in
        // `pending`, and dropping it here keeps the distinctness rule the
        // verifier enforces.
        let consented = match &change {
            ChainChange::Membership {
                op: MembershipOp::Restored,
                member,
                consent: Some(_),
                ..
            } => {
                // §7e: re-judged at THIS height - a re-based v2 consent may
                // have left its window or been spent meanwhile, and the
                // verifier rejects such a block whole
                if let Err(why) = self.restore_consent_at(&change, target) {
                    tracing::warn!(%id, reason = why, "consented restore no longer seals");
                    return;
                }
                valid.retain(|a| a.member != *member);
                1
            }
            _ => 0,
        };
        // A2 (user, 2026-09-06): a CUT seals n-of-n, like the genesis. It
        // drops history every seat has to be able to reproduce, and it has
        // no hurry - a silent seat leaves the cut pending, and the next
        // committed block re-proposes it at the new head.
        let need = if CutKind::of(&change).is_some() {
            head.identities.len()
        } else {
            usize::from(head.rule_m)
        };
        if valid.len() >= need {
            // enough survivor signatures on their own — the consent still
            // rides the change, but never displaces a survivor's voice
            valid.truncate(need);
        } else if valid.len() + consented < need {
            return;
        }
        if self.restore_seal_held(id, &change, true) {
            return;
        }
        // a seat behind may hold valid signatures of a race lost at a height
        // the others already passed: it seals only once level
        let behind = if matches!(change, ChainChange::Membership { .. }) {
            self.chain_asking() || self.furthest_peer_ahead().is_some()
        } else {
            self.chain_behind()
        };
        if behind {
            // a seat that can seal gets this seat's signatures, once
            if self.seal_pace_secs() > 0 {
                self.prune_ready_at(target);
                if !self.chain.ready_at.contains_key(&id) {
                    self.chain.ready_at.insert(id, (target, self.presence_now()));
                    self.reserve_signatures(id);
                }
            }
            if self.chain.seal_held.insert(id) {
                let lag = self.chain_lag();
                tracing::debug!(id, catchup_from = ?self.chain.catchup_from, head = target - 1, peers_ahead = lag.peers_ahead, "seal=held reason=behind");
            }
            return;
        }
        // S5/B6: one sealer per height; the others wait their turn
        if !self.sealer_turn(id, target, &change) {
            self.chain.seal_held.insert(id);
            return;
        }
        // A2.2: one round after the head moved, a local seal may build on it
        let pace = self.seal_pace_secs();
        if pace > 0 && self.presence_now().saturating_sub(self.chain.head_moved_at) < pace {
            self.chain.seal_held.insert(id);
            return;
        }
        if self.sealed_a_smaller_id(id, target) {
            return;
        }
        let block = ChainBlock {
            height: target,
            prev: head.hash.clone(),
            change,
            sigs: valid,
        };
        // tried again on the tick, until the lost block is back or given up
        if self.waits_for_lost_final(&block) {
            self.chain.seal_held.insert(id);
            return;
        }
        self.chain.seal_held.remove(&id);
        self.adopt_committed_block(block, id);
    }

    /// B6 (`docs_archive/chain/rejoin_divergence_build_plan.md`): the sealing line
    /// at `height` - the roster seats heard within
    /// [`super::sync::SILENT_AFTER_SECS`] (this seat always), by name. Per
    /// height, never per proposal: two proposals at one height must not
    /// have two first sealers. A seat on another branch cannot seal on
    /// ours and leaves the line (every seat learns that from the same
    /// block; its catch-up request after a re-base clears it). A seat
    /// merely behind stays: its height here is stale while it catches up.
    /// A freshly restored seat ([`Self::fresh_restores`]) moves to the
    /// tail, this seat included, so the line is never empty.
    pub(crate) fn sealing_line(&self, height: u64) -> Vec<String> {
        let me = self.member();
        let unseen = self.unseen_seats();
        let fresh = self.fresh_restores(height);
        let mut line: Vec<String> = self
            .roster()
            .into_iter()
            .filter(|m| *m == me || (!unseen.contains(m) && !self.chain.diverged.contains_key(m)))
            .collect();
        line.sort_by(|a, b| (fresh.contains(a), a).cmp(&(fresh.contains(b), b)));
        line.dedup();
        line
    }

    /// Gap 17: seats restored below `height` whose signature is on no block
    /// of this seat's copy since. Their device may lack every card opened
    /// before it joined; a signed block shows it caught up.
    fn fresh_restores(&self, height: u64) -> std::collections::BTreeSet<String> {
        let key = self.fresh_key(height);
        if let Some((k, fresh)) = self.chain.fresh_memo.borrow().as_ref() {
            if *k == key {
                return fresh.clone();
            }
        }
        let roster = self.roster().len();
        let mut signed = std::collections::BTreeSet::new();
        let mut fresh = std::collections::BTreeSet::new();
        for b in self.chain.blocks.iter().rev().filter(|b| b.height < height) {
            if signed.len() >= roster {
                break;
            }
            if let ChainChange::Membership { op: MembershipOp::Restored, member, .. } = &b.change {
                if !signed.contains(member.as_str()) {
                    fresh.insert(member.clone());
                }
            }
            signed.extend(b.sigs.iter().map(|a| a.member.as_str()));
        }
        *self.chain.fresh_memo.borrow_mut() = Some((key, fresh.clone()));
        fresh
    }

    /// What [`Self::fresh_restores`] reads. Blocks below the head change
    /// only with the head (a re-base, a tip swap), the held range (a cut's
    /// pruning) or a wholesale adoption, which clears the memo.
    fn fresh_key(&self, height: u64) -> super::FreshKey {
        let blocks = &self.chain.blocks;
        let first = blocks.first().map_or(0, |b| b.height);
        let head = self.chain.head.as_ref().map(|h| h.hash.clone()).unwrap_or_default();
        let signers = blocks.last().map(|b| b.sigs.iter().map(|a| a.member.clone()).collect()).unwrap_or_default();
        (height, first, blocks.len(), head, signers)
    }

    /// B6: who seals at `height` before any fallback. The hook a lock
    /// stage (B7) calls or overrides.
    pub(crate) fn turn_holder(&self, height: u64) -> Option<String> {
        self.sealing_line(height).into_iter().next()
    }

    /// S5/B6: whether this node may seal at `target` now. The first seat of
    /// the line seals at once; the k-th asks once `k` grace periods passed
    /// since a proposal first became sealable here at this height, and
    /// seals once the seats ahead answered (D1). Off without a real
    /// transport.
    fn sealer_turn(&mut self, id: u64, target: u64, change: &ChainChange) -> bool {
        if self.seal_pace_secs() == 0 {
            return true;
        }
        let now = self.presence_now();
        self.prune_ready_at(target);
        let fresh = !self.chain.ready_at.contains_key(&id);
        self.chain.ready_at.entry(id).or_insert((target, now));
        // the wait is the HEIGHT's: a proposal sealable later inherits it
        let since = self.chain.ready_at.values().map(|(_, t)| *t).min().unwrap_or(now);
        let me = self.member();
        let mut line = self.sealing_line(target);
        // the seat being restored has no node in the group to seal with
        if let ChainChange::Membership { op: MembershipOp::Restored, member, .. } = change {
            line.retain(|m| m != member);
        }
        let rank = line
            .iter()
            .position(|m| *m == me)
            .unwrap_or(line.len());
        let rank = u64::try_from(rank).unwrap_or(u64::MAX);
        let waited = now.saturating_sub(since);
        let turn = sealer_wait(rank, waited, self.lock_grace());
        // waiting on a seat ahead: hand it the signatures held here, once,
        // or it may lack one it needs and the wait runs to the fallback
        if fresh && turn != SealerWait::Seal {
            self.reserve_signatures(id);
        }
        match turn {
            SealerWait::Seal => true,
            SealerWait::Wait => false,
            SealerWait::Ask if self.lock_seam(&self.lock_seams.clock_fallback) => {
                self.clock_fallback_turn(target, rank, waited)
            }
            SealerWait::Ask => {
                let ahead = &line[..usize::try_from(rank).unwrap_or(usize::MAX).min(line.len())];
                let prev = self.chain.head.as_ref().map(|h| h.hash.clone()).unwrap_or_default();
                if self.chain.turn_wait.as_ref().map(|w| (w.target, &w.prev)) != Some((target, &prev)) {
                    tracing::info!(target, rank, ahead = %ahead.join(","), "sealer=fallback");
                    let mark = self.chain.head_reports;
                    self.chain.turn_wait = Some(TurnWait { target, prev, mark, ..TurnWait::default() });
                    self.send_turn_ask(target);
                } else if self.chain.turn_wait.as_ref().is_some_and(|w| w.reask) {
                    self.send_turn_ask(target);
                }
                self.line_ahead_clear(target, rank, ahead)
            }
        }
    }

    /// D1: record a turn ask for `target` and remember its seq.
    fn send_turn_ask(&mut self, target: u64) {
        let seq = self.ask_turn(target);
        if let Some(w) = self.chain.turn_wait.as_mut() {
            w.reask = false;
            w.asks.extend(seq);
        }
    }

    /// D1: every seat ahead answered that it holds no block at `target` and
    /// is not about to seal, or (an older build) reported below it since
    /// the ask. A seat that left the line is no longer in `ahead`.
    fn line_ahead_clear(&mut self, target: u64, rank: u64, ahead: &[String]) -> bool {
        let waits_on: Vec<String> = ahead.iter().filter(|s| !self.clear_of(s, target)).cloned().collect();
        let clear = waits_on.is_empty();
        if let Some(w) = self.chain.turn_wait.as_mut() {
            if clear && !w.cleared {
                tracing::info!(target, rank, "sealer=clear");
            }
            w.cleared = clear;
            w.waits_on = waits_on;
        }
        clear
    }

    /// D1: whether seat `s` ahead lets this node seal at `target`. Its
    /// answer decides whatever its build; without one only an older or
    /// unknown build is cleared, by a report below `target` since the ask.
    fn clear_of(&self, s: &str, target: u64) -> bool {
        let Some(w) = self.chain.turn_wait.as_ref().filter(|w| w.target == target) else {
            return false;
        };
        if let Some(a) = w.answers.get(s) {
            return a.top < target && !a.sealing;
        }
        if self.seat_answers_turn(s) {
            return false;
        }
        self.chain.peer_head_n.get(s).is_some_and(|n| *n > w.mark)
            && self.chain.peer_heights.get(s).is_some_and(|h| *h < target)
    }

    /// D1: `from`'s answer (its frame `seq`) to this node's ask `ask`.
    /// Only an answer to an own ask for the current target counts, the
    /// newest per seat.
    pub(crate) fn note_turn_answer(
        &mut self,
        from: &str,
        seq: u64,
        ask: u64,
        height: u64,
        sealing: bool,
        known: &[molt_core::HeightHash],
    ) {
        let Some(top) = known.iter().map(|k| k.height).max() else { return };
        let Some(w) = self.chain.turn_wait.as_mut().filter(|w| w.target == height && w.asks.contains(&ask)) else {
            return;
        };
        if w.answers.get(from).is_some_and(|a| a.seq >= seq) {
            return;
        }
        w.answers.insert(from.to_string(), TurnAnswer { seq, top, sealing });
        tracing::debug!(%from, target = height, top, sealing, "sealer=answer");
        // a claim alone fetches nothing: its serve may have been debounced
        let head = self.chain.head.as_ref().map_or(u64::MAX, |h| h.height);
        if top >= height && head < height {
            self.request_catchup(head + 1);
        }
    }

    /// D1: the seats ahead this node's fallback seal at `head + 1` waits for.
    pub(crate) fn seal_waits_on(&self) -> Vec<String> {
        let next = self.chain.head.as_ref().map_or(0, |h| h.height + 1);
        self.chain.turn_wait.as_ref().filter(|w| w.target == next).map(|w| w.waits_on.clone()).unwrap_or_default()
    }

    /// Test seam: the pre-D1 fallback - a catch-up ask, then a seal once
    /// the ask round ran out, answered or not.
    fn clock_fallback_turn(&mut self, target: u64, rank: u64, waited: u64) -> bool {
        let grace = self.lock_grace();
        if self.chain.turn_wait.as_ref().map(|w| w.target) != Some(target) {
            self.chain.turn_wait = Some(TurnWait { target, ..TurnWait::default() });
            tracing::info!(target, rank, waited, "sealer=fallback clock=on");
            self.ask_for_height(target);
        }
        waited >= rank.saturating_mul(grace).saturating_add(FALLBACK_ASK_SECS.min(grace))
    }

    /// C2: keep a "sealable since" only while its proposal is still
    /// sealable at `target`. Re-judged at every use and every delivery
    /// tick, so no terminal path (withdraw, decline, supersede, a lost
    /// signature) can leave a stale start behind.
    fn prune_ready_at(&mut self, target: u64) {
        let ids: Vec<u64> = self.chain.ready_at.keys().copied().collect();
        for id in ids {
            let keep = self.chain.ready_at.get(&id).is_some_and(|(h, _)| *h == target)
                && self.still_sealable(id, target);
            if !keep {
                self.chain.ready_at.remove(&id);
            }
        }
    }

    /// Open, its change registered, and holding the needed verified
    /// signatures at `target` (the counting rule of [`Self::try_commit`]).
    pub(super) fn still_sealable(&self, id: u64, target: u64) -> bool {
        let Some(head) = self.chain.head.as_ref() else {
            return false;
        };
        let card = self.proposals.get(&id);
        if card.is_some_and(|p| p.state != ProposalState::Proposed) {
            return false;
        }
        let (Some(change), Some(pending)) = (self.proposal_change(id), self.chain.pending_sigs.get(&id)) else {
            return false;
        };
        if pending.height != target {
            return false;
        }
        let decliners = card.map(|p| p.decliners.as_slice()).unwrap_or_default();
        let restored = match &change {
            ChainChange::Membership { op: MembershipOp::Restored, member, consent: Some(_), .. } => Some(member),
            _ => None,
        };
        let voices = pending
            .verified
            .iter()
            .filter(|m| !decliners.contains(m) && restored != Some(m))
            .count();
        let need = if CutKind::of(&change).is_some() {
            head.identities.len()
        } else {
            usize::from(head.rule_m)
        };
        voices + usize::from(restored.is_some()) >= need
    }

    /// B6: the turn seals the SMALLEST sealable id at `target`, so a seat
    /// that takes over seals what the turn-holder would. Tries every
    /// smaller open id first; `true` when one of them sealed.
    fn sealed_a_smaller_id(&mut self, id: u64, target: u64) -> bool {
        if self.seal_pace_secs() == 0 || self.chain.sealing_smaller {
            return false;
        }
        let mut smaller: Vec<u64> = self
            .chain
            .pending_sigs
            .iter()
            .filter(|(other, p)| **other < id && p.height == target)
            .map(|(other, _)| *other)
            .collect();
        if smaller.is_empty() {
            return false;
        }
        smaller.sort_unstable();
        let moved = |st: &Self| st.chain.head.as_ref().is_some_and(|h| h.height >= target);
        self.chain.sealing_smaller = true;
        for other in smaller {
            self.try_commit(other);
            if moved(self) {
                break;
            }
        }
        self.chain.sealing_smaller = false;
        moved(self)
    }

    /// Seats with no recent sign of life here: never seen, or silent for
    /// [`super::sync::SILENT_AFTER_SECS`]. The sealing line takes only seats
    /// it has seen, so an unknown seat (a fresh founding, a seat being
    /// restored) never holds the others back.
    pub(crate) fn unseen_seats(&self) -> Vec<String> {
        let now = self.presence_now();
        self.roster()
            .into_iter()
            .filter(|m| {
                let seen = self.member_last_seen(m);
                seen == molt_core::MemberInfo::NEVER || now.saturating_sub(seen) >= super::sync::SILENT_AFTER_SECS
            })
            .collect()
    }

    /// The pacing round: [`SEAL_PACE_SECS`] over a Nostr transport, none
    /// without one (the loopback twin delivers inside the same call).
    pub(super) fn seal_pace_secs(&self) -> u64 {
        if self.nostr.is_some() {
            SEAL_PACE_SECS
        } else {
            0
        }
    }

    /// C1: how long this node's held seal for `id` still waits, `None`
    /// when nothing is held for it. The pacing round is measured from the
    /// last head move, so the wait shrinks with every read.
    pub(crate) fn seal_hold_secs(&self, id: u64) -> Option<u64> {
        // behind, no sealing round runs here
        if !self.chain.seal_held.contains(&id) || self.chain_behind() {
            return None;
        }
        let waited = self.presence_now().saturating_sub(self.chain.head_moved_at);
        Some(self.seal_pace_secs().saturating_sub(waited))
    }

    /// The delivery tick's half of the pacing: retry every held seal, which
    /// lands once the round has passed and is dropped once its proposal is
    /// no longer open (a peer sealed it, or it was withdrawn).
    pub(crate) fn drain_held_seals(&mut self) {
        if (self.chain.height_claims.retry_votes || self.chain.height_claims.retry_cut.is_some())
            && self.head_lag().blocker().is_none() && !self.seat_stopped() && !self.branch_abandoned()
        {
            if std::mem::take(&mut self.chain.height_claims.retry_votes) {
                self.resign_standing_approvals();
            }
            if let Some(id) = self.chain.height_claims.retry_cut.take() {
                if let Some(change) = self.proposal_change(id) {
                    if let Some((upto, hash, kind)) = CutKind::of(&change) {
                        self.receive_checkpoint_proposal(id, upto, hash, kind.wiki);
                    }
                }
            }
        }
        self.resign_lifted_restores();
        // a seat that turned level without a head move counts what it held
        if !self.chain.future_approvals.is_empty() {
            self.judge_parked_approvals();
        }
        if let Some(target) = self.chain.head.as_ref().map(|h| h.height + 1) {
            self.prune_ready_at(target);
        }
        let open: Vec<u64> = self
            .chain
            .seal_held
            .iter()
            .copied()
            // a checkpoint or membership change has no surface card; its
            // registered change is the only thing to check
            .filter(|id| {
                self.proposals
                    .get(id)
                    .map_or(true, |p| p.state == ProposalState::Proposed)
            })
            .collect();
        self.chain.seal_held.clear();
        for id in open {
            self.try_commit(id);
        }
    }

    /// Append a block we sealed ourselves: adopt it, then broadcast it to the
    /// mesh (record a self-authored `Committed` envelope the outbox fans out).
    ///
    /// ORDER is load-bearing: `after_block_applied` runs **before** the
    /// `Committed` envelope is recorded. A `Restored` block's re-key advances
    /// this node's MLS epoch and records the raw `MlsCommit` — and because the
    /// outbox encrypts lazily at *send* time, any envelope sequenced before
    /// that `MlsCommit` gets new-epoch ciphertext the still-old-epoch peers
    /// drop (no cross-epoch buffer). Recording `Committed` after the re-key
    /// puts it *behind* the `MlsCommit` in the per-link stream, so every
    /// survivor merges the commit first and then decrypts the block. (The
    /// ephemeral Proposed/Approved gossip sequenced earlier is caught by the
    /// receive side's cross-epoch retry — held until the commit merges — but
    /// this sender-side ordering keeps the BLOCK's delivery independent of
    /// that bounded buffer.) The recovery E2E with a live survivor pins this.
    pub(crate) fn adopt_committed_block(&mut self, block: ChainBlock, proposal_id: u64) {
        if !self.append_committed_block(block.clone()) {
            return;
        }
        self.drop_passed_pending();
        // the ONE write of this seal — behind the bookkeeping, because a
        // Checkpoint block's cut (blob set, history below it dropped) is
        // part of what must reach the disk before the block is announced.
        // The re-base waits for the `Committed` below (B6 D2): approvals
        // for the next height that outran their block were dropped.
        self.settle_block(&block);
        // a seal of this seat's own restore stops it before anything goes out
        self.note_seat_restored_elsewhere();
        let durable = self.write_current_chain();
        // clean up the proposal we just committed — a Membership block carries
        // no proposal id for after_block_applied to key on, so drop it here
        self.forget_vote(proposal_id);
        // **H3 second half (total_review.md): broadcast only what is
        // durable.** The block stays appended and projected — the m
        // signatures are real, and the peers seal the byte-identical block
        // from the same approval gossip themselves — but a node whose disk
        // did not take it must not spread it as republic history: after a
        // crash it would be asking the group for the very block it
        // announced.
        if !durable {
            tracing::error!(
                height = block.height,
                proposal = proposal_id,
                "sealed block held back from broadcast - not durable; \
                 peers seal it from the gossip themselves"
            );
            self.rebase_pending_approvals();
            return;
        }
        let me = self.member();
        let env = self.make_env(me, WorkspaceEvent::Committed(block.clone()));
        self.record(env);
        self.note_head_stated();
        self.resume_after_chain_write();
        self.rebase_pending_approvals();
        // an accepted VOTE posts its summary into its discussion (story
        // 2026-08-09) — minted exactly once, by the sealer (a passively
        // applied broadcast/catch-up block receives this message over the
        // wire instead); sequenced AFTER the Committed envelope, so
        // receivers fold the decision before its notice
        if let ChainChange::Applied { payload, .. } = &block.change {
            let payload = payload.clone();
            self.post_decision_summary(proposal_id, &payload, None);
        }
        tracing::debug!(height = block.height, %proposal_id, "sealed and broadcast a chain block");
        // WP4b automation (2026-07-18): checkpoints trigger themselves —
        // HERE and only here, because reaching adopt_committed_block means
        // THIS node just sealed at the live head with fresh signatures. A
        // passively applied block (apply_next_block: catch-up serve,
        // another sealer's broadcast) must never trigger: a node draining
        // a catch-up would propose at a stale intermediate head, and in a
        // lockstep whole-republic catch-up m nodes could even co-sign that
        // stale cut and fork a holder AFTER it dropped its history. After
        // the re-base above, so a cut this very block staled is swept (and
        // announced stale) before the re-propose at the new head.
        self.maybe_auto_checkpoint();
    }

    /// Write the chain as it stands. Returns whether it is DURABLE — the
    /// seal path gates its broadcast on this (H3 second half); a state
    /// without storage has promised nothing, so it reports `true`.
    ///
    /// **Once per accepted batch, never per block.** The round-trip is
    /// synchronous — `persist_chain_blocking` waits on the writer's ack — so
    /// a catch-up draining N blocks used to sit through N blocking
    /// whole-chain writes inside one uninterruptible actor turn. Losing a
    /// batch to a crash costs a re-fetch: any survivor re-serves the blocks
    /// on the next catch-up - and, under the lock, the slots above the
    /// chain on disk stay in the lock file (`durable_head`, B-F1).
    pub(crate) fn persist_chain_now(&mut self) -> bool {
        let saved = self.write_current_chain();
        if saved {
            self.resume_after_chain_write();
        }
        saved
    }

    pub(super) fn write_current_chain(&mut self) -> bool {
        if let Some(base) = self.chain.pool_adopt_base.take() {
            self.adopt_ratified_relays(&base);
        }
        let durable = self.write_chain();
        self.chain.unsaved = !durable;
        if durable {
            // B-F1: the lock may now forget what this chain covers
            self.chain.lock.durable_head = self.chain.head.as_ref().map_or(0, |h| h.height);
            // The import floor may have been reached before this write.
            self.lock_amnesia_over();
        } else if !self.delivery.storage_behind {
            tracing::error!("the chain did not reach the disk - it is only in memory");
        }
        if !durable || self.delivery.storage_behind {
            self.note_log_state();
        }
        durable
    }

    fn write_chain(&self) -> bool {
        #[cfg(test)]
        CHAIN_PERSISTS.with(|c| c.set(c.get() + 1));
        #[cfg(test)]
        if self.chain.lock.fail_chain_writes {
            return false;
        }
        self.active.as_ref().map_or(true, |a| {
            a.handle.persist_chain_blocking(self.chain.checkpoint_blob.clone(), self.chain.blocks.clone())
        })
    }

    /// Retry the current files before F. A close gets one last try even just after a beat.
    pub(crate) fn save_chain_if_owed(&mut self, closing: bool) {
        if !closing && std::mem::take(&mut self.chain.disk_wait.snapshot) {
            self.snapshot_to_disk();
        }
        if self.active.is_none() || !(self.chain.unsaved || self.chain.branch.unsaved) {
            return;
        }
        let now = tokio::time::Instant::now();
        if !closing && self.chain.last_save_retry.is_some_and(|at| now.duration_since(at).as_secs() == 0) {
            return;
        }
        self.chain.last_save_retry = Some(now);
        if closing {
            // The closing snapshot carries unsigned decisions into the next open.
            self.chain.disk_wait.votes = false;
        }
        if self.chain.unsaved {
            self.persist_chain_now();
        }
        if self.chain.branch.unsaved {
            self.persist_branch();
        }
    }

    /// Verify a block as the extension of our chain, append it, and re-project
    /// state. Returns whether it was accepted. **Does not persist** — the
    /// caller does, once per batch ([`State::persist_chain_now`]).
    pub(super) fn append_committed_block(&mut self, block: ChainBlock) -> bool {
        let me = self.member();
        self.append_block_from(&me, block)
    }

    /// [`Self::append_committed_block`] for a block `from` delivered.
    pub(super) fn append_block_from(&mut self, from: &str, block: ChainBlock) -> bool {
        if self.refuses_beside_lost_final(from, &block) {
            return false;
        }
        let height = block.height;
        // verify BEFORE appending — the block only ever touches `self.chain.blocks`
        // once it has passed, so there is nothing to roll back
        match self.extend_own(&block) {
            Ok(head) => {
                self.chain_will_change();
                self.set_verified_head(head);
                self.chain.head_moved_at = self.presence_now();
                // an append only ADDS to the projection — no whole-chain refold
                self.project_one(&block);
                self.chain.blocks.push(block);
                self.unstash_own(height);
                self.bump_next_id_past_chain();
                true
            }
            Err(e) => {
                // routine, not an internal fault: a stale re-serve during
                // catch-up and a hostile peer both land here
                let rule = super::refusal_rule(&e);
                let hash = self.note_refused(from, &block, rule);
                tracing::warn!(height = block.height, %hash, %from, rule, error = %e, "refused a chain block");
                false
            }
        }
    }

    /// After a block is applied (by us or a peer): mark its proposal committed,
    /// emit, clear its collected signatures, and re-base every other pending
    /// proposal onto the new head (their old-height signatures are now stale).
    pub(super) fn after_block_applied(&mut self, block: &ChainBlock) {
        self.settle_block(block);
        self.rebase_pending_approvals();
        self.note_seat_restored_elsewhere();
    }

    /// [`Self::after_block_applied`] without the re-base: the block's own
    /// bookkeeping (cards, re-key, the cut).
    fn settle_block(&mut self, block: &ChainBlock) {
        match &block.change {
            ChainChange::Applied {
                proposal_id,
                surface,
                payload,
            } => {
                // a block for a proposal this node never heard of (lost
                // gossip, late join) still yields a full accepted card
                self.ensure_applied_record(*proposal_id, *surface, payload.clone());
                let me = self.member();
                let mut sealed_withdrawn = false;
                if let Some(p) = self.proposals.get_mut(proposal_id) {
                    // A1 guard: the card is that decision only if it carries
                    // that change - an own card under a colliding id must
                    // not read as a success it never had
                    if p.payload == *payload || p.by.is_empty() {
                        p.settle_applied();
                        // R7: the lock chose it before the withdrawal; the
                        // record keeps `withdrawn` (replay sets no flag either)
                        sealed_withdrawn = p.withdrawn && p.by == me;
                    } else {
                        tracing::warn!(id = proposal_id, "a block names an id whose local card is another change");
                    }
                }
                if sealed_withdrawn {
                    tracing::warn!(id = proposal_id, "sealed_after_withdrawal");
                    self.session.notice = format!("sealed-after-withdrawal:{proposal_id}");
                }
                // the Memory base moved: the supersede walk retires the
                // OTHER pending patches it left behind (deterministic - the
                // append, catch-up and rebuild paths all reach here). It
                // runs after the settle above, because the patch just
                // folded never applies to the tree that now contains it
                if *surface == Surface::Memory {
                    let moved = Self::wiki_payload_paths(payload);
                    self.note_wiki_change(moved.as_ref());
                    // the fold cache extends by this block HERE, not on the
                    // next read: the revision stamp on the card (§4.11) is
                    // a function of the chain, and the walk below returns
                    // early when nothing is open
                    self.refresh_wiki_cache();
                    self.supersede_stale_wiki(moved.as_ref());
                }
                if *surface == Surface::Quests {
                    self.board_wake_of(*proposal_id);
                    self.refresh_board_fold();
                }
                self.stash_voted(*proposal_id);
                self.chain.pending_sigs.remove(proposal_id);
                // a peer's block was stamped by the ingest before this runs;
                // our OWN seal records its envelope afterwards and is
                // backfilled by the `Committed` arm
                let at = self.chain.block_ts.get(&block.height).copied().unwrap_or(0);
                self.stamp_applied_at(*proposal_id, at);
                self.emit(Event::Applied {
                    id: ProposalId(*proposal_id),
                    surface: *surface,
                });
                if *surface == Surface::Organization {
                    self.after_org_applied();
                } else if *surface == Surface::Files {
                    self.after_files_applied(payload);
                } else if *surface == Surface::Vault {
                    self.after_vault_applied(*proposal_id, payload);
                } else if *surface == Surface::Wallet {
                    self.after_wallet_applied(*proposal_id, payload);
                } else if *surface == Surface::Consulate {
                    self.after_consulate_applied(*proposal_id);
                } else if *surface == Surface::Diplomacy {
                    self.after_diplomacy_applied(*proposal_id);
                }
            }
            // a re-admission committed: on EVERY node, a threshold-approved
            // recovery outranks the announce rate limit (the member's fresh
            // announce must never be swallowed by a cooldown stamped for its
            // previous life — e.g. a re-recovery within the window); if THIS
            // node coordinated it (holds the returning member's fresh
            // KeyPackage), it also drives the MLS re-key
            ChainChange::Membership {
                op: MembershipOp::Restored,
                member,
                nostr_pk,
                ..
            } => {
                // the approval surface (recovery approval design, 2026-08-08):
                // flip the visible membership record and drop the vote
                // bookkeeping on EVERY node. A Membership block carries no
                // proposal id, so match by content — the Checkpoint arm's
                // pattern (the committer also cleans by id upstream).
                self.settle_membership_records(&block.change);
                self.recovery.mesh_extension_at.remove(member);
                self.note_restored_block(member, nostr_pk.clone());
                // guard (i): an owed Welcome for another device is moot now
                self.drop_superseded_welcomes();
                // the record and the seat's flag reach the disk together
                self.snapshot_to_disk();
                // before the coordinator's seal adopts the welcomed device's
                self.forget_seat_caps(member, nostr_pk.as_deref().unwrap_or_default());
                // item 7: a device behind the chain's lock, block-v2 or rank
                // is not welcomed
                let unwelcomed = self.coordinates_restore(member, &block.change)
                    && self.recovery.pending.get(member).cloned().is_some_and(|p| self.restore_unwelcomed(member, &p));
                if unwelcomed {
                    self.recovery.pending.remove(member);
                } else if self.coordinates_restore(member, &block.change) && !self.seat_stopped() {
                    let member = member.clone();
                    self.seal_pending_restore(&member, block.height);
                }
            }
            ChainChange::Membership {
                op: MembershipOp::Joined,
                ..
            } => {
                self.settle_membership_records(&block.change);
            }
            // WP4b: a checkpoint sealed — on EVERY node, drop the matching
            // proposal bookkeeping (the committer also cleans by id in
            // adopt_committed_block; receivers find it by content). Local
            // block-dropping below `upto` is stage 4.
            ChainChange::Checkpoint { .. }
            | ChainChange::CheckpointFolded { .. }
            | ChainChange::CheckpointVault { .. } => {
                let Some((upto, _, kind)) = CutKind::of(&block.change) else {
                    return;
                };
                self.forget_votes_for(&block.change);
                // B-F2: drop the summarized history locally, automatically —
                // the vote just confirmed this summary is correct. The blob
                // becomes the holder's trust anchor; the chain keeps the
                // checkpoint block and everything after it.
                let anchor_height = block.height;
                // NOT persisted here: every caller of `after_block_applied`
                // writes the chain once after it (the seal, the tie-break,
                // the catch-up batch), and the cut is part of that write
                match self.own_cut_state(upto, kind) {
                    Ok(_) if !self.check_before_cut() => {
                        tracing::error!("checks=not_written action=keep_history");
                    }
                    Ok(_) if !self.latch_pruned_anchor(anchor_height) => {
                        tracing::error!("anchor=not_written action=keep_history");
                    }
                    // K6: the folded tree reaches the DISK before the
                    // patches that produce it are dropped. Losing that
                    // order once loses the wiki: the blocks are gone and
                    // the commitment names bytes nobody kept.
                    Ok((_, folded)) if folded.tree.as_ref().is_some_and(|t| !self.persist_wiki_base(Some(t))) => {
                        tracing::error!(
                            "the folded wiki base did not reach the disk - keeping full history"
                        );
                    }
                    // the vault base likewise (spec §9.3); the wiki base
                    // just written goes back, or it answers no commitment
                    Ok((_, folded)) if folded.vault.as_ref().is_some_and(|b| !self.persist_vault_base(Some(b))) => {
                        let wiki_back = folded.tree.is_none() || self.persist_wiki_base(self.chain.wiki_base.as_ref());
                        tracing::error!(wiki_restored = wiki_back, "vault_base=not_persisted action=keep_history");
                    }
                    Ok((blob, folded)) => {
                        if let Some(tree) = folded.tree {
                            self.chain.wiki_base = Some(tree);
                        }
                        if let Some(base) = folded.vault {
                            self.set_vault_base(Some(base));
                        }
                        self.set_checkpoint_blob(Some(blob));
                        self.chain.blocks.retain(|b| b.height >= anchor_height);
                        // only a returned (open) card's record outlives a cut
                        let open: Vec<u64> = self
                            .chain
                            .sealed_restores
                            .iter()
                            .map(|(id, _)| *id)
                            .filter(|id| self.proposals.get(id).is_some_and(|p| p.state == ProposalState::Proposed))
                            .collect();
                        self.chain.sealed_restores.retain(|(id, _)| open.contains(id));
                        self.apply_chain_to_state();
                        // A4: the cut re-based every open patch; it killed none
                        self.mark_open_wiki_patches_rebased();
                        self.emit(Event::CheckpointSealed {
                            height: anchor_height,
                            upto,
                        });
                        tracing::info!(height = anchor_height, upto, "checkpoint sealed - history below the cut dropped");
                    }
                    Err(e) => {
                        // keep full history rather than drop on a state we
                        // could not recompute (should be impossible: the
                        // verifier just matched this very state)
                        tracing::warn!(error = %e, "checkpoint sealed but the blob could not be built - keeping full history");
                    }
                }
            }
            _ => {}
        }
    }

    /// A membership block sealed — settle its approval surface on THIS node
    /// (recovery approval design, 2026-08-08): flip every open membership
    /// record that describes exactly this change to `Applied` and drop the
    /// matching vote bookkeeping. Content-matched (a Membership block carries
    /// no proposal id), so the sealer, every passive applier and a catch-up
    /// all settle identically. `true`: a record joined `sealed_restores`;
    /// the caller snapshots once its own bookkeeping is done.
    pub(super) fn settle_membership_records(&mut self, sealed: &ChainChange) -> bool {
        let ChainChange::Membership { op, member, .. } = sealed else {
            return false;
        };
        // R10: a new device behind a seat: everyone declares again for it
        self.mirror_audience_changed();
        let ids: Vec<u64> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.state == ProposalState::Proposed && is_membership_card(p, *op, member))
            .map(|(id, _)| *id)
            .collect();
        let before = self.chain.sealed_restores.len();
        let restored = *op == MembershipOp::Restored;
        for id in ids.iter().filter(|id| restored && self.chain.proposal_changes.get(*id) == Some(sealed)) {
            if !self.chain.sealed_restores.iter().any(|(i, c)| i == id && c == sealed) {
                self.chain.sealed_restores.push_back((*id, sealed.clone()));
            }
        }
        while self.chain.sealed_restores.len() > SEALED_RESTORES_KEPT {
            self.chain.sealed_restores.pop_front();
        }
        let recorded = self.chain.sealed_restores.len() != before;
        for id in ids {
            self.clear_waiting_votes(id);
            if let Some(p) = self.proposals.get_mut(&id) {
                p.settle_applied();
            }
            self.emit(Event::Applied {
                id: ProposalId(id),
                surface: Surface::Organization,
            });
        }
        self.forget_votes_for(sealed);
        recorded
    }

    /// Re-sign this node's standing approvals at the new head+1: an approval
    /// this node already gave (its signature is in the stale set) is a decision
    /// that still stands, only its position moved — so re-express it (the human
    /// is not asked again). Proposals this node did not approve are just cleared.
    pub(super) fn rebase_pending_approvals(&mut self) {
        let Some(at) = self.chain.head.as_ref().map(|h| h.height) else {
            return;
        };
        let target = at + 1;
        // T5: an own free signature at head+1 is marked before the re-sign
        // below can start a ballot (and a durable promise) there
        self.lock_mark_after_move(at);
        let stale: Vec<u64> = self
            .chain.pending_sigs
            .iter()
            .filter(|(_, p)| p.height < target || (p.height == target && self.bound_elsewhere(p, target)))
            .map(|(id, _)| *id)
            .collect();
        // sweep checkpoint entries that never made it into pending_sigs
        // (a proposer without self-cosign, a bailed sign): a cut below the
        // new head can never seal (upto == height-1 is enforced) and must
        // not linger as bookkeeping a late Approved could resurrect
        let head_height = at;
        let swept: Vec<u64> = self
            .chain.proposal_changes
            .iter()
            .filter(|(_, c)| {
                CutKind::of(c).is_some_and(|(upto, _, _)| upto < head_height)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in swept {
            self.chain.proposal_changes.remove(&id);
            self.chain.pending_sigs.remove(&id);
            self.release_id(id);
            // closure for the proposer/operator: this cut can never seal —
            // re-propose at the new head (the stale loop below can no
            // longer see these entries, so the emit lives HERE)
            self.emit(Event::CheckpointStale { id: ProposalId(id) });
        }
        for id in stale {
            // WP4b: a checkpoint's change is CUT-bound (upto == height - 1,
            // enforced by the verifier) — after the head moved, re-signing
            // the old cut could only seal an invalid block. Drop it; the
            // proposer re-proposes at the new head (doc §B.2).
            self.chain.pending_sigs.remove(&id);
        }
        // the LOCAL decision register, never the wire-collected set: a peer
        // can put junk under this node's name into `pending_sigs`, and
        // re-signing from there was a threshold bypass (2026-08-25)
        self.resign_standing_approvals();
        self.sweep_consented_restores();
        self.judge_parked_approvals();
        self.lock_on_head_moved();
    }

    pub(crate) fn waiting_signature(&self, id: u64, by: &str, via: &str, height: u64) -> Option<&ParkedApproval> {
        let key = (id, by.to_string());
        [&self.chain.parked_approvals, &self.chain.future_approvals].into_iter()
            .filter_map(|park| park.get(&key))
            .find(|p| p.height == height && p.via == via)
    }

    /// The sender and height are already in the envelope. Older readers see a stance only.
    pub(crate) fn waiting_context(&self, env: &molt_core::EventEnvelope, since: Option<u64>) -> Option<molt_storage::LocalVote> {
        let WorkspaceEvent::Approved { id, by, height, sig } = &env.body else { return None };
        if !sig.is_empty() || env.by == self.member() {
            return None;
        }
        let p = self.waiting_signature(id.0, by, &env.by, *height)?;
        Some(molt_storage::LocalVote::Waiting {
            sig: p.sig.clone(), since: since.unwrap_or(p.since), reported_head: p.reported_head,
            after_apply: self.waits_on_applied(id.0, *height),
        })
    }

    pub(crate) fn waiting_votes(&self) -> Vec<molt_core::WaitingVote> {
        self.chain.parked_approvals.iter().chain(&self.chain.future_approvals)
            .map(|((id, member), p)| molt_core::WaitingVote {
                vote: molt_core::DumpedVote {
                    id: *id, member: member.clone(), height: p.height, sig: p.sig.clone(),
                },
                via: p.via.clone(),
                since: p.since,
                reported_head: p.reported_head,
            })
            .collect()
    }

    /// The tail may have moved the head or closed the card. Never drive a seal during open.
    pub(crate) fn restore_waiting_votes(&mut self) {
        let Some(target) = self.chain.head.as_ref().map(|h| h.height + 1) else { return };
        let roster = self.roster();
        // Old catch-up votes may have been dropped without a log entry. Give later admissions first claim.
        let mut seen = std::collections::HashSet::new();
        for (saved, _) in std::mem::take(&mut self.chain.waiting_from_disk).into_iter().rev() {
            let molt_core::DumpedVote { id, member, height, sig } = saved.vote;
            if height < target || !self.plausible_wire_id(id) || !self.accepts_signature(id, &member, height)
                || !roster.contains(&saved.via) || !roster.contains(&member)
                || sig.len() != 128 || !sig.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            if !seen.insert((id, member.clone(), height == target, saved.reported_head.is_some())) {
                continue;
            }
            if height == target {
                let verified = self.approval_verifies(id, height, &member, &sig);
                // A collected vote from the tail is newer than the wait it superseded.
                let collected = self.chain.pending_sigs.get(&id).is_some_and(|p| {
                    p.height == height && p.sigs.iter().any(|a| a.member == member)
                });
                if verified || (!collected && self.proposal_change(id).is_none()) {
                    self.collect_sig_via(&saved.via, id, height, &member, &sig, verified);
                    if verified {
                        self.chain.seal_held.insert(id);
                    }
                }
            } else {
                let _ = self.park_approval(id, &member, ParkedApproval {
                    height, sig, via: saved.via, verified: false,
                    since: saved.since.min(self.presence_now()), reported_head: saved.reported_head, restored: true,
                });
            }
        }
    }

    pub(crate) fn waits_on_applied(&self, id: u64, height: u64) -> bool {
        self.chain.head.as_ref().is_some_and(|h| height > h.height + 1)
            && self.proposals.get(&id).is_some_and(|p| p.state == ProposalState::Applied)
    }

    fn accepts_signature(&self, id: u64, by: &str, height: u64) -> bool {
        !self.retired.contains(&id) && self.proposals.get(&id).map_or(true, |p| {
            (p.state == ProposalState::Proposed || self.waits_on_applied(id, height))
                && !p.decliners.iter().any(|d| d == by)
        })
    }

    // A later relay may correct an earlier one, never replace a direct vote.
    fn accepts_unverified(&self, id: u64, height: u64, by: &str, via: &str) -> bool {
        via == by || !self.chain.pending_sigs.get(&id).is_some_and(|p| {
            p.height == height && !p.relayed_by.contains_key(by) && p.sigs.iter().any(|a| a.member == by)
        })
    }

    fn park_approval(&mut self, id: u64, by: &str, mut entry: ParkedApproval) -> bool {
        match self.park_decision(id, by, &mut entry) {
            ParkDecision::Keep => return true,
            ParkDecision::Full | ParkDecision::Reject => return false,
            ParkDecision::Insert => {}
        }
        let park = if entry.reported_head.is_some() {
            &mut self.chain.future_approvals
        } else {
            &mut self.chain.parked_approvals
        };
        park.insert((id, by.to_string()), entry);
        true
    }

    /// The pre-accept check and insertion must agree on replacements and their sender charge.
    fn park_decision(&self, id: u64, by: &str, entry: &mut ParkedApproval) -> ParkDecision {
        let Some(head) = self.chain.head.as_ref() else { return ParkDecision::Reject };
        let Some(identity) = head.identities.iter().find(|i| i.member == by) else { return ParkDecision::Reject };
        let height = entry.height;
        if height > head.height + 2 && !entry.reported_head.is_some_and(|top| height <= top.saturating_add(1)) {
            return ParkDecision::Reject;
        }
        if entry.reported_head.is_none() && !prev_bound(head.block_v2_from, height) {
            if let Some(change) = self.proposal_change(id) {
                let bytes = approval_bytes(&self.republic_id(), height, &change);
                if !molt_storage::identity_verify(&identity.identity_pk, &bytes, &entry.sig) {
                    return ParkDecision::Reject;
                }
                entry.verified = true;
            }
        }
        let key = (id, by.to_string());
        let near = &self.chain.parked_approvals;
        let far = &self.chain.future_approvals;
        let future = entry.reported_head.is_some();
        let held = if future { far } else { near }.get(&key);
        if let Some(old) = held {
            let keep = if future {
                (old.via == by, old.height) >= (entry.via == by, height)
            } else {
                old.rank(by) > entry.rank(by) || (old.rank(by) == entry.rank(by) && entry.via != by)
            };
            if keep {
                return ParkDecision::Keep;
            }
        }
        // Taking over a relayed copy also takes over its charge.
        if !held.is_some_and(|p| p.via == entry.via)
            && near.values().chain(far.values()).filter(|p| p.via == entry.via).count() >= PARKED_PER_SENDER_MAX
        {
            return ParkDecision::Full;
        }
        if held.is_none() && near.len() + far.len() >= PARKED_APPROVALS_MAX {
            return ParkDecision::Full;
        }
        ParkDecision::Insert
    }

    /// An ordinary open still waits for reports. A claim's own fetch
    /// cannot add a second grace period after a matching majority.
    pub(crate) fn chain_behind(&self) -> bool {
        match self.head_lag() {
            HeadLag::Behind(..) | HeadLag::Checking(..) => true,
            HeadLag::Discounted(_) => false,
            HeadLag::Level => self.chain_asking(),
        }
    }

    /// The ask alone.
    pub(crate) fn chain_asking(&self) -> bool {
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        self.chain.catchup_from.is_some_and(|f| f > head)
            && self.presence_now().saturating_sub(self.chain.catchup_since) < 2 * super::sync::HEAD_ANSWER_SECS
            && !self.heard_below_since_ask(head + 1)
    }

    /// B6 (D3): the head moved - parked approvals for the new target count
    /// now, those still one ahead stay, the rest are stale.
    pub(super) fn judge_parked_approvals(&mut self) {
        if self.chain.parked_approvals.is_empty() && self.chain.future_approvals.is_empty() {
            return;
        }
        let Some(target) = self.chain.head.as_ref().map(|h| h.height + 1) else {
            return;
        };
        let mut due = Vec::new();
        let behind = self.chain_behind();
        for ((id, by), p) in std::mem::take(&mut self.chain.future_approvals) {
            if !self.accepts_signature(id, &by, p.height) {
                continue;
            }
            // Reopening forgets peer heights. Intermediate blocks do not end that wait.
            let catching_up = p.restored && p.height > target + 1
                && self.presence_now().saturating_sub(p.since) <= crate::proposals::PARKED_DECLINE_MAX_SECS;
            if behind || catching_up {
                // counted only once level: behind, its height may be a race
                // the others already passed
                if p.height >= target {
                    self.chain.future_approvals.insert((id, by), p);
                }
            } else if p.height == target {
                due.push((id, by, p));
            } else if p.height == target + 1 {
                self.park_approval(id, &by, ParkedApproval { reported_head: None, ..p });
            }
        }
        let parked = std::mem::take(&mut self.chain.parked_approvals);
        for ((id, by), p) in parked {
            if !self.accepts_signature(id, &by, p.height) {
                continue;
            }
            if p.height == target {
                due.push((id, by, p));
            } else if p.height == target + 1 {
                self.chain.parked_approvals.insert((id, by), p);
            }
        }
        for (id, by, p) in due {
            self.receive_approval_via(&p.via, id, &by, p.height, &p.sig);
        }
    }

    /// WP4b stage 4: verify a candidate chain in THIS holder's context —
    /// a full holder verifies from the genesis, a pruned holder from its
    /// checkpoint blob (`verify_suffix_chain`). The one entry every
    /// adopt/append/probe path routes through; a caller that moves the
    /// head stores the walk it got (`chain.walk`).
    pub(crate) fn walk_own(&self, blocks: &[ChainBlock]) -> Result<ChainWalk, String> {
        match &self.chain.checkpoint_blob {
            None => walk_chain(blocks),
            Some(blob) => walk_suffix_chain(blob, blocks, &self.republic_id(), self.held_bases()),
        }
    }

    /// Verify ONE block as the extension of the chain we already hold — the
    /// hot path, and the reason the walk is cached.
    ///
    /// Re-walking the whole chain per block made catching up N blocks cost
    /// `m·N(N+1)` signature verifications inside a single actor turn; a
    /// catching-up node then looked exactly like a dead one to its peers.
    /// This is the same verification, with the intermediate state kept
    /// instead of thrown away: the walk is driven by the identical
    /// [`ChainWalk::step`] the full verifiers use.
    ///
    /// The cache is never trusted on its word — it is used only while it
    /// still describes our chain, and rebuilt by a full walk otherwise. A
    /// **refused** block leaves it intact (`step` is atomic), so a peer
    /// spamming bad blocks cannot force a re-walk per block either.
    fn extend_own(&mut self, block: &ChainBlock) -> Result<ChainHead, String> {
        let mut walk = match self.chain.walk.take() {
            Some(w) if w.describes(&self.chain.blocks, self.chain.checkpoint_blob.as_ref()) => w,
            _ => self.walk_own(&self.chain.blocks)?,
        };
        // the base as this holder holds it NOW, not as the cached walk once
        // saw it (D9)
        let stepped = walk.step(block, self.held_bases());
        let head = walk.head.clone();
        self.chain.walk = Some(walk);
        stepped.map(|()| head)
    }

    /// The canonical state at `upto` from THIS holder's own material —
    /// genesis-rooted for a full holder, blob-based for a pruned one.
    /// What the propose/verify-before-sign paths hash.
    pub(crate) fn own_checkpoint_state(
        &self,
        upto: u64,
        folded: bool,
    ) -> Result<molt_core::CheckpointState, String> {
        Ok(self.own_cut_state(upto, self.cut_kind(folded))?.0)
    }

    /// A cut no seat could hand on to one that lacks it.
    fn is_cut_too_large(&self, change: &ChainChange) -> bool {
        let state = CutKind::of(change).and_then(|(upto, _, kind)| self.own_cut_state(upto, kind).ok());
        state.is_some_and(|(state, _)| !Self::can_serve(&state))
    }

    /// The cut this holder proposes or verifies: a vault republic's is
    /// always [`ChainChange::CheckpointVault`] (plan 1.3.6), `wiki` the
    /// wiki choice either way.
    pub(crate) fn cut_kind(&self, wiki: bool) -> CutKind {
        CutKind { wiki, vault: self.is_vault_prepared() }
    }

    /// The state hash this holder attests for a cut at `upto` - the value
    /// the propose announces and the co-sign compares against.
    ///
    /// # Errors
    /// See [`State::own_cut_state`].
    pub(crate) fn own_cut_hash(&self, upto: u64, kind: CutKind) -> Result<String, String> {
        Ok(self.own_cut_state(upto, kind)?.1.hash)
    }

    /// The cut's state, the tree a folded one commits to - the bytes this
    /// holder has to keep once the patches that produce them are dropped
    /// (K6) - and the state hash a signer attests.
    ///
    /// Every cut path (propose, co-sign, receive-verify, apply) reaches the
    /// fold through here and through [`super::wiki_base::fold_cut`], over
    /// the base this holder holds RIGHT NOW.
    ///
    /// # Errors
    /// The projection cannot be recomputed, or the fold needs a base this
    /// holder does not hold.
    pub(crate) fn own_cut_state(
        &self,
        upto: u64,
        kind: CutKind,
    ) -> Result<(molt_core::CheckpointState, FoldedCut), String> {
        let mut state = match &self.chain.checkpoint_blob {
            None => checkpoint_state(&self.chain.blocks, upto)?,
            // the anchor block in chain[0] is state-neutral for the fold
            Some(blob) => fold_state(blob.clone(), &self.chain.blocks, upto)?,
        };
        let folded = super::wiki_base::fold_cut(&mut state, kind, self.held_bases())?;
        Ok((state, folded))
    }

    /// Every base this holder keeps right now.
    pub(crate) fn held_bases(&self) -> Held<'_> {
        Held { wiki: self.chain.wiki_base.as_ref(), vault: self.vault_base_now() }
    }

    /// The wiki is folded into a commitment this node does not hold.
    pub(crate) fn wiki_base_pending(&self) -> bool {
        self.wiki_base_committed().is_some() && self.chain.wiki_base.is_none()
    }

    /// The ratified wiki tree this holder keeps for its blob's commitment
    /// (K6). `None` where there is nothing to hold - or where the tree is
    /// still being fetched, which is why a fold refuses rather than
    /// inventing an empty base.
    pub(crate) fn held_wiki_base(&self) -> Option<&WikiTree> {
        self.chain.wiki_base.as_ref()
    }

    /// L3: a peer-chosen proposal id far past the mint counter is garbage —
    /// registering it (or even bumping `next_id` for it) would poison every
    /// later local mint (a u64::MAX id would freeze proposing for good).
    /// Window shared with the decline park.
    pub(crate) fn plausible_wire_id(&self, id: u64) -> bool {
        id <= self
            .next_id
            .saturating_add(crate::proposals::PARKED_DECLINE_ID_WINDOW)
    }

    /// Whether no open card comes under `id` any more: a retired or decided
    /// one, or a chain change (a cut never has one).
    pub(crate) fn gets_no_card(&self, id: u64) -> bool {
        self.retired.contains(&id)
            || self.chain.proposal_changes.contains_key(&id)
            || self.chain.walk.as_ref().is_some_and(|w| w.seen.contains(&id))
    }

    /// `by`'s open cards that `by` delivered itself, membership records
    /// included: what a receiver charges to `by`'s cap.
    pub(crate) fn open_cards_by(&self, by: &str) -> usize {
        self.proposals
            .values()
            .filter(|p| p.state == ProposalState::Proposed && p.by == by && p.relayed_by.is_empty())
            .count()
    }

    /// Open cards `via` relayed for a seat that has not delivered them.
    fn open_relayed_by(&self, via: &str) -> usize {
        self.proposals
            .values()
            .filter(|p| p.state == ProposalState::Proposed && p.relayed_by == via)
            .count()
    }

    /// A relayer honestly carries at most every other seat's full cap.
    fn relay_budget(&self) -> usize {
        OPEN_CARDS_PER_PROPOSER_MAX * self.roster().len().saturating_sub(1).max(1)
    }

    /// A card belongs to its id's minting seat, on every node however it
    /// arrived. Until that seat delivers it itself, the wire sender `via`
    /// is kept as its relayer. Without a roster `via` is the proposer.
    pub(crate) fn attribute_card(&mut self, id: u64, via: &str) {
        let minter = self.minting_seat(id).unwrap_or_else(|| via.to_string());
        let Some(p) = self.proposals.get_mut(&id) else {
            return;
        };
        if via == minter {
            p.relayed_by.clear();
        } else if p.by != minter && p.relayed_by.is_empty() {
            p.relayed_by = std::mem::take(&mut p.by);
        }
        p.by = minter;
    }

    /// Own open cards, however they came back here: the sender counts at
    /// least what any receiver charges it.
    fn own_open(&self) -> usize {
        let me = self.member();
        self.proposals
            .values()
            .filter(|p| p.state == ProposalState::Proposed && p.by == me)
            .count()
    }

    /// The sender twin of the L3 cap: a card every peer would drop is
    /// never put up. Membership cards and cuts do not pass through it.
    pub(crate) fn open_cap_gate(&self) -> Result<(), molt_core::MoltError> {
        if self.own_open() >= OPEN_CARDS_PER_PROPOSER_MAX {
            return Err(molt_core::MoltError::OpenProposalsCap(OPEN_CARDS_PER_PROPOSER_MAX));
        }
        Ok(())
    }

    /// `(own open cards, the cap)` for `status`.
    pub(crate) fn own_open_cards(&self) -> (usize, usize) {
        (self.own_open(), OPEN_CARDS_PER_PROPOSER_MAX)
    }

    /// Inbound: a peer proposed something (gossip). Record it as pending so it
    /// shows up and can be approved here. `by` is the authenticated wire
    /// sender — the proposer on a direct delivery, the serving peer on a
    /// WP2 re-serve (a display hint, never an authorization input).
    /// Returns `true` only when the proposal was genuinely NEW here — a
    /// refused id collision or a deduplicated re-serve (WP2 catch-up
    /// re-wraps open proposals under the serving peer's name) returns
    /// `false`, and the caller must not announce it on the event stream.
    pub(crate) fn receive_proposed(
        &mut self,
        id: u64,
        surface: Surface,
        payload: serde_json::Value,
        by: &str,
    ) -> bool {
        if !self.plausible_wire_id(id) {
            tracing::warn!(%id, "refusing a proposal with an implausible id");
            return false;
        }
        // a decided card that aged out: a late re-serve must not reopen it
        if self.retired.contains(&id) {
            tracing::debug!(%id, "refusing a retired proposal");
            return false;
        }
        if !crate::proposals::whole_numbers(&payload) {
            tracing::warn!(%id, %by, "refusing a proposal with a non-integer number");
            return false;
        }
        if is_base_entry_op(&payload) {
            tracing::warn!(%id, %by, "refusing a proposal with a reserved op");
            return false;
        }
        if let Some(r) = self.vault_enable_refusal(surface, &payload) {
            tracing::warn!(%id, %by, refusal = %r, "refusing a set_features adding the vault");
            return false;
        }
        if surface == Surface::Vault {
            if let Err(e) = self.vault_wire_check(id, &payload).and_then(|()| self.check_rotation_transition(&payload)) {
                tracing::warn!(%id, %by, error = %e, "vault: refusing a proposal");
                return false;
            }
        }
        if surface == Surface::Wallet && !crate::wallet::purse_op_ok(&payload) {
            tracing::warn!(%id, %by, "wallet: refusing a malformed op");
            return false;
        }
        if surface == Surface::Consulate {
            if let Err(e) = molt_core::consulate::check(&payload) {
                tracing::warn!(%id, %by, error = %e, "consulate: refusing a malformed op");
                return false;
            }
        }
        if surface == Surface::Diplomacy {
            if let Err(e) = molt_core::diplomacy::check(&payload) {
                tracing::warn!(%id, %by, error = %e, "diplomacy: refusing a malformed op");
                return false;
            }
        }
        if let Some(e) = self.wallet_feature_refusal(surface, &payload) {
            tracing::warn!(%id, %by, error = %e, "refusing a set_features adding the wallet");
            return false;
        }
        // L3: a flooding proposer may only crowd ITSELF — the newest card
        // is refused (the WP2 re-serve re-earns an honest one later), and
        // another member's cards are never evicted
        // A relayed card (a re-serve, or a forgery in a third seat's id
        // stripe) is charged to the relayer's own relay budget, never to
        // the seat the id names
        if !self.proposals.contains_key(&id) {
            let minter = self.minting_seat(id);
            let full = if minter.as_deref().map_or(true, |m| m == by) {
                self.open_cards_by(by) >= OPEN_CARDS_PER_PROPOSER_MAX
            } else {
                self.open_relayed_by(by) >= self.relay_budget()
            };
            if full {
                tracing::warn!(%id, %by, "refusing a proposal beyond the per-proposer open cap");
                return false;
            }
        }
        self.next_id = self.next_id.max(id.saturating_add(1));
        // SECURITY (symmetric to receive_membership_proposal): an id already
        // registered in `proposal_changes` (a membership/checkpoint change)
        // must not also become a surface proposal — `proposal_change` would
        // keep resolving it to the chain change, so approvals of this
        // "surface proposal" would sign that change's bytes.
        if self.chain.proposal_changes.contains_key(&id) {
            tracing::warn!(%id, "refusing a surface proposal whose id names a chain change");
            return false;
        }
        // an id the verified chain already consumed (the walk's double-apply
        // guard, blob-seeded on a pruned holder) can only be a stale resend —
        // a fresh card would resurrect a decided vote. The reopen twin of
        // this guard is `settle_cards_against_chain`.
        if self.chain.walk.as_ref().is_some_and(|w| w.seen.contains(&id)) {
            tracing::debug!(%id, "refusing a proposal the chain already consumed");
            return false;
        }
        // A1 guard: the id is taken by ANOTHER change - a collision, not a
        // re-serve. The first card stands; the newcomer is refused and
        // remembered so the surfaces can say so (silently absorbing it is
        // how a seat once saw "applied 2/2" for a page that never landed).
        if let Some(existing) = self.proposals.get(&id) {
            if existing.surface != surface || existing.payload != payload {
                tracing::warn!(%id, %by, "refusing a proposal whose id names another change");
                if self.chain.id_collisions.len() < crate::proposals::ID_COLLISIONS_MAX
                    || self.chain.id_collisions.contains_key(&id)
                {
                    self.chain.id_collisions.insert(id, by.to_string());
                }
                return false;
            }
        }
        let mut inserted = false;
        self.proposals.entry(id).or_insert_with(|| {
            inserted = true;
            molt_core::ProposalRecord::new(surface, payload, by.to_string())
        });
        self.attribute_card(id, by);
        if inserted && surface == Surface::Vault {
            self.after_vault_proposed(id);
        }
        if inserted && surface == Surface::Memory {
            // registration-time check (shared_memory_real.md §4): a patch
            // learned LATE against an already-moved base registers
            // superseded right away — no zombie pending cards on rejoiners
            self.supersede_stale_wiki(None);
        }
        if inserted {
            // L2: signatures that OUTRAN this card become displayable now
            self.reverify_pending(id);
        }
        inserted
    }

    /// Inbound: a peer's signed approval (gossip). Collect + try to seal.
    /// `true` when it was dropped for a height beyond the next block.
    #[cfg(test)]
    pub(crate) fn receive_approval(&mut self, id: u64, by: &str, height: u64, sig: &str) -> bool {
        self.receive_approval_via(by, id, by, height, sig)
    }

    fn waiting_entry(&self, via: &str, height: u64, sig: &str) -> ParkedApproval {
        let ahead = self.chain.head.as_ref().is_some_and(|h| height > h.height + 2);
        let reported_head = if ahead {
            self.head_lag().blocker().map(|(_, height)| height)
        } else {
            None
        };
        ParkedApproval {
            height, sig: sig.to_string(), via: via.to_string(), verified: false,
            since: self.presence_now(), reported_head, restored: false,
        }
    }

    pub(crate) fn signature_would_shed(&self, id: u64, by: &str, height: u64, sig: &str) -> bool {
        if self.chain.parked_approvals.len() + self.chain.future_approvals.len() < PARKED_PER_SENDER_MAX
            || !self.chain.head.as_ref().is_some_and(|h| height > h.height + 1)
            || self.retired.contains(&id) || !self.plausible_wire_id(id)
            || sig.len() != 128 || !sig.bytes().all(|b| b.is_ascii_hexdigit())
            || self.proposals.get(&id).is_some_and(|p| p.state != ProposalState::Proposed && !self.accepts_signature(id, by, height))
        {
            return false;
        }
        let mut entry = self.waiting_entry(by, height, sig);
        matches!(self.park_decision(id, by, &mut entry), ParkDecision::Full)
    }

    /// Collect or park a vote from the wire sender `via`. A refusal returns true.
    pub(crate) fn receive_approval_via(&mut self, via: &str, id: u64, by: &str, height: u64, sig: &str) -> bool {
        if sig.is_empty() || !self.accepts_signature(id, by, height) {
            return false;
        }
        // L3: an approval may OUTRUN its card (collected, displayed once it
        // lands) - but only inside the same id window everything else uses,
        // or unknown-id entries grow without bound
        if !self.plausible_wire_id(id) {
            tracing::warn!(%id, "dropping an approval for an implausible proposal id");
            return false;
        }
        // SECURITY: `height` is peer-supplied. A legitimate approval can
        // only be for the current target (head + 1) or a value we already
        // hold; an out-of-range height (e.g. u64::MAX) would let collect_sig
        // adopt it, clear the real signatures, and — since rebase only
        // sweeps heights BELOW the target — never recover, permanently
        // freezing the proposal (governance-liveness DoS). Bound it here.
        let target = self.chain.head.as_ref().map(|h| h.height + 1);
        if target.is_some_and(|t| height > t) {
            if sig.len() != 128 || !sig.bytes().all(|b| b.is_ascii_hexdigit()) {
                return true;
            }
            let entry = self.waiting_entry(via, height, sig);
            if self.park_approval(id, by, entry) {
                return false;
            }
            if self.chain_behind() {
                tracing::debug!(%id, height, "dropping an approval for a future height while behind");
            } else {
                tracing::warn!(%id, height, "dropping an approval for an implausible future height");
            }
            return true;
        }
        let verified = self.approval_verifies(id, height, by, sig);
        if !verified && !self.accepts_unverified(id, height, by, via) {
            return false;
        }
        self.collect_sig_via(via, id, height, by, sig, verified);
        if verified {
            if let Some(p) = self.chain.pending_sigs.get_mut(&id) {
                p.verified.insert(by.to_string());
            }
            self.note_signer(by, height);
        }
        self.try_commit(id);
        // B7 §14: a verified free signature is evidence for the lock too
        if verified {
            self.lock_note_free(by, height);
        }
        false
    }

    /// A6: answer a dropped vote with the one fact its sender is missing -
    /// this node's head. Only for a member of the roster, never for our own
    /// signature, and once per voter per [`VOTE_REFUSAL_DEBOUNCE_SECS`]: every
    /// peer records and publishes the answer.
    pub(crate) fn tell_the_voter_it_was_dropped(&mut self, id: u64, voter: &str, height: u64) {
        let me = self.member();
        if voter == me || !self.roster().iter().any(|m| m == voter) {
            return;
        }
        // D4: catching up, this seat is the one behind - not the voter
        if self.chain.catchup_from.is_some() || self.head_lag().blocker().is_some() {
            return;
        }
        let now = self.presence_now();
        if self
            .chain
            .refused_at
            .get(voter)
            .is_some_and(|t| now.saturating_sub(*t) < VOTE_REFUSAL_DEBOUNCE_SECS)
        {
            return;
        }
        self.chain.refused_at.insert(voter.to_string(), now);
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let env = self.make_env(
            me,
            WorkspaceEvent::VoteRefused {
                id: ProposalId(id),
                voter: voter.to_string(),
                height,
                head,
                reason: String::new(),
            },
        );
        self.record(env);
    }

    /// INTERNAL (A6): a peer dropped a vote this seat cast. Surface it - the
    /// vote reply already reported this node's own head, and now the seat
    /// learns the republic's.
    pub(crate) fn cmd_net_vote_refused(
        &mut self,
        proposal: ProposalId,
        by: &str,
        head: u64,
    ) -> Result<molt_core::Reply, molt_core::MoltError> {
        let own = self.chain.head.as_ref().map_or(0, |h| h.height);
        tracing::warn!(proposal = proposal.0, peer = %by, peer_head = head, head = own, "vote=refused");
        self.session.notice = format!("vote-refused:{}:{by}:{head}", proposal.0);
        self.emit_session(crate::SessionScope::Full);
        Ok(molt_core::Reply::Ack)
    }

    /// D4: `peer`'s own vote counts here at the current height - it is
    /// level again, so its `vote-refused` notice goes.
    pub(crate) fn clear_vote_refused_by(&mut self, peer: &str, height: u64) {
        if self.chain.head.as_ref().map(|h| h.height + 1) != Some(height) {
            return;
        }
        let shows = self
            .session
            .notice
            .strip_prefix("vote-refused:")
            .and_then(|rest| rest.split(':').nth(1))
            .is_some_and(|p| p == peer);
        if shows {
            self.session.notice.clear();
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// The event bodies a catch-up answer re-gossips (WP2): per OPEN surface
    /// proposal a regular `Proposed` plus every already-collected `Approved`
    /// signature — verbatim and position-bound (`(id, by, height, sig)`),
    /// nothing is re-signed. Pure so the unit test pins the batch;
    /// [`State::serve_open_governance`] puts it on the wire. Membership
    /// proposals (recovery) are deliberately absent: their window is
    /// mesh-liveness-bound and their tickets are in-memory by design.
    pub(crate) fn open_governance_events(&self) -> Vec<WorkspaceEvent> {
        let mut events = Vec::new();
        let me = self.member();
        let mut open: Vec<(&u64, &molt_core::ProposalRecord)> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.state == ProposalState::Proposed)
            // membership records stay out (their window is liveness-bound, see
            // the doc above) — re-serving one as a plain `Proposed` would make
            // receivers register a SURFACE change under the membership id and
            // sign different bytes than everyone else
            .filter(|(id, _)| {
                !matches!(
                    self.chain.proposal_changes.get(id),
                    Some(ChainChange::Membership { .. })
                )
            })
            .collect();
        // deterministic order (the map is a HashMap): by id
        open.sort_by_key(|(id, _)| **id);
        for (id, p) in open {
            events.push(WorkspaceEvent::Proposed {
                id: ProposalId(*id),
                surface: p.surface,
                payload: p.payload.clone(),
            });
            if let Some(pending) = self.chain.pending_sigs.get(id) {
                // L2: only VERIFIED signatures are re-served — junk a peer
                // once gossiped must not be amplified to the next node
                // and never the own one this seat's decline took back: a peer
                // may have handed it in again, from here it would be our word
                let taken_back = p.decliners.contains(&me);
                for a in pending.sigs.iter().filter(|a| pending.verified.contains(&a.member) && !(taken_back && a.member == me)) {
                    events.push(WorkspaceEvent::Approved {
                        id: ProposalId(*id),
                        by: a.member.clone(),
                        height: pending.height,
                        sig: a.sig.clone(),
                    });
                }
            }
            // B7: the own intent, the only one this seat may speak for
            if self.chain.lock.intent_sent.contains(id) {
                events.push(WorkspaceEvent::Approved {
                    id: ProposalId(*id),
                    by: self.member(),
                    height: self.chain.head.as_ref().map_or(0, |h| h.height + 1),
                    sig: String::new(),
                });
            }
        }
        // the OWN declines, and only those: a decline carries no signature,
        // so the link identity is the only mouth it may come out of — a
        // foreign decline is never re-attested. Served for open cards, for
        // REJECTED cards (the terminal state is gossip-derived; a peer that
        // missed the vote would keep it open forever) and for parked voices
        // (the own log replayed a decline whose proposal is not back yet).
        // A receiver without the card parks the voice symmetrically.
        // the OWN withdraw re-serves like the own declines below: a peer
        // that was closed while the proposer pulled back must still learn
        // the verdict (same retention gate as the rejected declines)
        let cutoff = self.chat_retention_cutoff();
        let mut own_withdrawn: Vec<u64> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.withdrawn && p.by == me && p.declined_at >= cutoff)
            .map(|(id, _)| *id)
            .collect();
        own_withdrawn.sort_unstable();
        for id in own_withdrawn {
            events.push(WorkspaceEvent::Withdrawn {
                id: ProposalId(id),
                by: me.clone(),
            });
        }
        let mut declined: Vec<(u64, String)> = self
            .proposals
            .iter()
            .filter(|(id, p)| {
                // the same Membership exclusion as the Proposed loop above —
                // a membership id must never re-serve, in any clothing
                !matches!(
                    self.chain.proposal_changes.get(id),
                    Some(ChainChange::Membership { .. })
                ) && p.decliners.iter().any(|d| d == &me)
                    && match p.state {
                        ProposalState::Proposed => true,
                        // a rejected card re-serves only while some view
                        // still shows it: past the display retention it has
                        // no convergence audience, and the batch stays
                        // bounded instead of growing with the republic's
                        // whole rejected history
                        ProposalState::Rejected => !Self::aged_out_at(cutoff, p.declined_at),
                        _ => false,
                    }
            })
            // a registered voice recomputes its anchor from the own record;
            // a parked voice re-serves the hash it ARRIVED with (D1)
            .map(|(id, p)| (*id, crate::State::decline_payload_hash(&p.payload)))
            .chain(self.chain.pending_declines.iter().filter_map(|(id, parked)| {
                parked
                    .iter()
                    .find(|d| d.member == me)
                    .map(|d| (*id, d.hash.clone()))
            }))
            .collect();
        declined.sort_unstable();
        declined.dedup();
        for (id, hash) in declined {
            events.push(WorkspaceEvent::Declined {
                id: ProposalId(id),
                by: me.clone(),
                hash,
            });
        }
        // A2: a cut needs EVERY seat, so the seat that was away must still
        // be able to co-sign the one on the table - it lost the announce
        // with its RAM like any other open card. At most one entry: a cut
        // is registered only at the current head ("ONE cut per head").
        if let Some(head) = self.chain.head.as_ref() {
            for (id, change) in &self.chain.proposal_changes {
                let Some((upto, state_hash, kind)) = CutKind::of(change) else {
                    continue;
                };
                let folded = kind.wiki;
                if upto != head.height {
                    continue;
                }
                events.push(WorkspaceEvent::CheckpointProposed {
                    id: ProposalId(*id),
                    upto,
                    state_hash: state_hash.to_string(),
                    folded,
                });
            }
        }
        events
    }

    /// Answer a peer's catch-up request with the OPEN governance state, the
    /// ephemeral twin of [`State::serve_chain_from`]: a reopened member lost
    /// the Proposed/Approved gossip with its RAM (deliberately unpersisted —
    /// the chain's ephemeral-until-block boundary), so whoever serves the
    /// chain suffix re-serves the open proposals too. Re-gossip of identical
    /// events is idempotent on every receiver (`receive_proposed` or-inserts,
    /// `collect_sig` keeps one signature per member, `try_commit` refuses
    /// decided proposals), so several answering peers converge harmlessly.
    /// Re-send this seat's own signature for `id` (S5): the seat ahead may
    /// have missed it. Only the own one - re-sending all would multiply.
    fn reserve_signatures(&mut self, id: u64) {
        let me = self.member();
        let Some(pending) = self.chain.pending_sigs.get(&id) else {
            return;
        };
        let events: Vec<WorkspaceEvent> = pending
            .sigs
            .iter()
            .filter(|a| a.member == me && pending.verified.contains(&a.member))
            .map(|a| WorkspaceEvent::Approved {
                id: ProposalId(id),
                by: a.member.clone(),
                height: pending.height,
                sig: a.sig.clone(),
            })
            .collect();
        let me = self.member();
        for body in events {
            let env = self.make_env(me.clone(), body);
            self.record(env);
        }
    }

    /// Gap 26: the last governance broadcast, inside the serve debounce,
    /// already reached `peer` (heard before it went out, and every own
    /// tombstone it lacks was in it); its tombstones are then marked served.
    pub(crate) fn governance_reached(&mut self, peer: &str, now: u64) -> bool {
        let Some((at, ids)) = self.chain.governance_broadcast.clone() else {
            return false;
        };
        if now.saturating_sub(at) >= crate::net::CHAIN_SERVE_DEBOUNCE_SECS
            || !self.chain.heard_since.get(peer).is_some_and(|h| *h < at)
        {
            return false;
        }
        let served = self.chain.tombstones_served.get(peer).cloned().unwrap_or_default();
        let missing = self.open_governance_events().iter().any(|ev| {
            matches!(ev, WorkspaceEvent::Withdrawn { id, .. } if !served.contains(&id.0) && !ids.contains(&id.0))
        });
        if missing {
            return false;
        }
        self.chain.tombstones_served.entry(peer.to_string()).or_default().extend(ids);
        true
    }

    pub(crate) fn serve_open_governance(&mut self, peer: &str) {
        let mut events = self.open_governance_events();
        events.extend(self.branch_open_events());
        // Gap 26: a tombstone already re-served to `peer` stays out; one its
        // full withdraw park dropped is sent again after the peer's return
        let served = self.chain.tombstones_served.entry(peer.to_string()).or_default();
        events.retain(|ev| match ev {
            WorkspaceEvent::Withdrawn { id, .. } => served.insert(id.0),
            _ => true,
        });
        let ids = events.iter().filter_map(|ev| match ev {
            WorkspaceEvent::Withdrawn { id, .. } => Some(id.0),
            _ => None,
        });
        self.chain.governance_broadcast = Some((self.presence_now(), ids.collect()));
        let me = self.member();
        self.drop_seam
            .governance_served
            .fetch_add(u64::try_from(events.len()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::SeqCst);
        for body in events {
            let env = self.make_env(me.clone(), body);
            self.record(env);
        }
    }
}
