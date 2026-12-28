// SPDX-License-Identifier: GPL-3.0-or-later

//! **Checkpoints — log compaction** (`docs_archive/chain/log_compaction.md`,
//! WP4b): the self-proposing cut (`maybe_auto_checkpoint`), the co-equal
//! `propose_checkpoint` verb, the receive side's verify-before-sign, the
//! local cut once a checkpoint block sealed (the blob becomes the trust
//! anchor, history below it is dropped), and a lagging holder's re-anchor
//! on a served blob + suffix. The fold that produces the summarized state
//! is [`super::verify::checkpoint_state`] / `fold_state`.

use super::*;

/// Why a seat cannot sign a cut yet.
pub(crate) const CUT_BASE_LOADING: &str = "base loading";
/// A seat computes another state at the cut (5c).
pub(crate) const CUT_STATE_DIFFERS: &str = "state differs";
/// No seat could hand the cut's state to one that lacks it.
pub(crate) const CUT_TOO_LARGE: &str = "too large";

/// WP4b automation: the chain length (blocks held locally, anchor
/// included) at which the lowest-named member auto-proposes the next
/// compaction cut. Blocks are governance decisions — rare — so this is
/// months of activity for a small republic, and after each cut the local
/// chain shrinks back to the anchor + suffix. A constant, not a setting:
/// compaction is hygiene, not policy (`docs_archive/chain/log_compaction.md`).
pub(crate) const AUTO_CHECKPOINT_MIN_LEN: usize = 32;

/// 5e: rank r in the sealing line proposes once the chain holds
/// `AUTO_CHECKPOINT_MIN_LEN + r * CUT_RANK_STEP` blocks.
pub(crate) const CUT_RANK_STEP: usize = 8;

impl State {
    /// WP4b automation (product decision 2026-07-18): the compaction cut
    /// proposes ITSELF — the GUI button is gone; `propose_checkpoint`
    /// stays as the co-equal MCP verb (manual override). Collision-free
    /// and deterministic by construction:
    ///
    /// - only the alphabetically LOWEST-named roster member triggers
    ///   (one proposer — proposal ids are node-local, two simultaneous
    ///   auto-proposers would collide); if that member is offline no cut
    ///   happens, exactly like a manual proposer being away,
    /// - only right after THIS node itself sealed a block at the live
    ///   head (`adopt_committed_block`) — every member that just
    ///   co-signed is at the same head, which is what the receivers'
    ///   verify-before-sign recomputation needs. Passively applied
    ///   blocks (`apply_next_block`: catch-up serves, another sealer's
    ///   broadcast) never trigger — a catching-up node would propose at
    ///   a stale intermediate head (the `catchup_from`/`pending_blocks`
    ///   guard below is defense in depth only: the first served block
    ///   already clears `catchup_from`),
    /// - never while a vote is open (an interfering seal would stale
    ///   the cut; the commit resolving the last open vote re-fires
    ///   this check); under the rank only a card signed at head+1 counts,
    /// - a staled cut needs no timer or backoff: the very block that
    ///   staled it lands here again and re-proposes at the new head, so
    ///   there is at most one auto-propose per committed block.
    ///
    /// A seat that does not seal, or the lowest seat staying silent, is
    /// covered by [`Self::auto_checkpoint_tick`] (5e).
    pub(super) fn maybe_auto_checkpoint(&mut self) {
        let me = self.member();
        let lowest = self.chain.head.as_ref().and_then(|h| h.identities.iter().map(|i| i.member.as_str()).min());
        if lowest == Some(me.as_str()) {
            self.auto_cut(AUTO_CHECKPOINT_MIN_LEN);
        }
    }

    /// 5e, the delivery tick's half: rank r in the sealing line proposes
    /// once the chain holds `MIN_LEN + r * CUT_RANK_STEP` blocks and the
    /// head stood still for one pacing round plus r sealer graces, so a
    /// lower seat's cut arrives first. A cut is n-of-n: one at a stale head
    /// cannot seal, and two at one head carry the same change.
    pub(crate) fn auto_checkpoint_tick(&mut self) {
        let Some(height) = self.chain.head.as_ref().map(|h| h.height) else {
            return;
        };
        let rotation = self.vault_rotation_enabled() && self.vault_rotation_cut_due();
        if (!rotation && self.chain.blocks.len() < AUTO_CHECKPOINT_MIN_LEN) || self.chain.cut_tried_at == Some(height) {
            return;
        }
        if !self.is_chain_governed() || self.seat_stopped() || self.furthest_peer_ahead().is_some() {
            return;
        }
        // a seat not shown at this head could not sign it
        if !self.shown_by_all_at(height) {
            return;
        }
        let me = self.member();
        let line = self.sealing_line(height + 1);
        let rank = line.iter().position(|m| *m == me).unwrap_or(line.len());
        let turn = self
            .seal_pace_secs()
            .saturating_add(u64::try_from(rank).unwrap_or(u64::MAX).saturating_mul(self.lock_grace()));
        if self.presence_now().saturating_sub(self.chain.head_moved_at) < turn {
            return;
        }
        let min_len = if rotation { 0 } else { AUTO_CHECKPOINT_MIN_LEN.saturating_add(rank.saturating_mul(CUT_RANK_STEP)) };
        self.auto_cut(min_len);
    }

    fn auto_cut(&mut self, min_len: usize) {
        if self.chain.blocks.len() < min_len && !(self.vault_rotation_enabled() && self.vault_rotation_cut_due()) {
            return;
        }
        let Some(head) = self.chain.head.as_ref() else {
            return;
        };
        let height = head.height;
        // Only a buffered block ADJACENT to head pins the cut: it is about
        // to apply and would stale the checkpoint on arrival. A gap block
        // cannot apply next, and the buffer accepts claims up to head+4096
        // — gating on "any buffered block" let one plausible far-future
        // claim freeze compaction until a drain cleared it (known-debt
        // refinement, 2026-08-16 list).
        if self.chain.catchup_from.is_some() || self.chain.pending_blocks.contains_key(&(height + 1)) {
            return;
        }
        // a cut in flight, or a card that may take head+1 first. Under the
        // rank a cut wins that height, so only signatures at head+1 hold it
        // back; without the rank any open card does (a cut losing the tie
        // has dropped the history the heal needs).
        let ranked = self.rank_from().is_some_and(|h| height + 1 >= h);
        let vote_open = self.chain.proposal_changes.values().any(|c| CutKind::of(c).is_some())
            || if ranked {
                self.chain.pending_sigs.values().any(|p| p.height == height + 1)
            } else {
                !self.chain.pending_sigs.is_empty()
                    || self.proposals.values().any(|p| p.state == ProposalState::Proposed)
            };
        // B6: a cut drops the history a fork heals with
        if vote_open || self.vault_base_pending() || self.wiki_base_pending() || self.chain_unsettled() {
            return;
        }
        self.chain.cut_tried_at = Some(height);
        match self.cmd_propose_checkpoint() {
            Ok(_) => {
                tracing::info!(len = self.chain.blocks.len(), "auto-proposed a compaction checkpoint");
            }
            Err(e) => tracing::warn!(error = %e, "auto-checkpoint propose failed"),
        }
    }

    /// WP4b stage 3: the human verb — propose the compaction cut at the
    /// CURRENT head (`upto` = head height, B-F1). The engine computes the
    /// canonical state hash itself, announces it, and co-signs; every
    /// receiver recomputes before signing (`receive_checkpoint_proposal`).
    pub(crate) fn cmd_propose_checkpoint(
        &mut self,
    ) -> Result<molt_core::Reply, molt_core::MoltError> {
        if !self.is_chain_governed() {
            return Err(molt_core::MoltError::BadPayload(
                "checkpoints need a chain-governed republic".into(),
            ));
        }
        // plan 1.3.15: a node missing a base cannot fold it
        if self.vault_base_pending() {
            return Err(self.vault_base_pending_error());
        }
        if self.chain_unsettled() {
            return Err(molt_core::MoltError::BadPayload(super::governance::CUT_WAIT.into()));
        }
        let Some(head) = self.chain.head.as_ref() else {
            return Err(molt_core::MoltError::BadPayload("no chain head".into()));
        };
        let upto = head.height;
        let unfolded = self
            .own_checkpoint_state(upto, false)
            .map_err(molt_core::MoltError::BadPayload)?;
        // K6: a republic with a wiki folds it into one commitment; one
        // without has nothing to fold and keeps the legacy bytes
        let folded = super::wiki_base::FOLD_CUTS && super::wiki_base::worth_folding(&unfolded);
        // the SAME fold every co-signer and the receive path run (D9); a
        // vault republic's cut is always the vault variant (plan 1.3.6)
        let kind = self.cut_kind(folded);
        let (state, cut) = self.own_cut_state(upto, kind).map_err(molt_core::MoltError::BadPayload)?;
        if !Self::can_serve(&state) {
            return Err(molt_core::MoltError::BadPayload(CUT_TOO_LARGE.into()));
        }
        let state_hash = cut.hash;
        // a second id for the same cut would split its n signatures
        let open = kind.change(upto, state_hash.clone());
        if let Some(id) = self.chain.proposal_changes.iter().find(|(_, c)| **c == open).map(|(id, _)| *id) {
            if self.config.self_cosign && !self.own_signature_stands(id) {
                self.chain_sign_and_gossip_approval(id);
            }
            return Ok(molt_core::Reply::Proposed {
                id: ProposalId(id),
                warnings: self.cut_wait_warning(id),
                channel: molt_core::ChannelRef::Patch { id: ProposalId(id) },
                repaired: Vec::new(),
                minted: Vec::new(),
            });
        }
        let id = self.mint_proposal_id();
        self.chain.proposal_changes.insert(id, kind.change(upto, state_hash.clone()));
        let me = self.member();
        let env = self.make_env(
            me,
            WorkspaceEvent::CheckpointProposed {
                id: ProposalId(id),
                upto,
                state_hash,
                folded,
            },
        );
        self.record(env);
        if self.config.self_cosign {
            self.chain_sign_and_gossip_approval(id);
        }
        Ok(molt_core::Reply::Proposed {
            id: ProposalId(id),
            warnings: self.cut_wait_warning(id),
            channel: molt_core::ChannelRef::Patch { id: ProposalId(id) },
            repaired: Vec::new(),
            minted: Vec::new(),
        })
    }

    fn cut_wait_warning(&self, id: u64) -> Vec<String> {
        if self.chain.unsaved && self.chain.held_cuts.contains_key(&id) {
            vec![super::DISK_WAIT.to_owned()]
        } else {
            Vec::new()
        }
    }

    /// Keep the decision through a passing divergence. A cut must still match our projection.
    pub(crate) fn resume_held_cuts(&mut self) {
        let Some(head) = &self.chain.head else { return };
        if self.chain.held_cuts.is_empty() || self.identity_sk.is_none() || self.chain.unsaved
            || self.seat_stopped() || self.branch_abandoned()
            || self.chain_unsettled() || self.head_holds_signature(head.height + 1)
        {
            return;
        }
        for (id, change) in std::mem::take(&mut self.chain.held_cuts) {
            if let Some((upto, hash, kind)) = CutKind::of(&change) {
                self.receive_checkpoint_proposal(id, upto, hash, kind.wiki);
            }
        }
    }

    /// WP4b stage 3, receive side: verify BEFORE sign. Recompute the
    /// canonical state from OUR OWN chain at the proposed cut and co-sign
    /// only on an exact hash match — nobody ever signs a foreign blob. A
    /// cut that is not our current head is skipped and NOT buffered: a
    /// lagging node simply misses this cut (v1 liveness limit, stage-5
    /// pin in `docs_archive/chain/log_compaction.md`) — the proposer re-proposes
    /// at the then-current head; a stale cut dies on re-base anyway.
    pub(crate) fn receive_checkpoint_proposal(&mut self, id: u64, upto: u64, state_hash: &str, folded: bool) {
        self.receive_checkpoint_proposal_from("", id, upto, state_hash, folded);
    }

    /// [`Self::receive_checkpoint_proposal`] with the proposer: a cut this
    /// seat cannot recompute for a missing base waits for it (the newest
    /// per proposer) and the proposer is told why.
    pub(crate) fn receive_checkpoint_proposal_from(
        &mut self,
        from: &str,
        id: u64,
        upto: u64,
        state_hash: &str,
        folded: bool,
    ) {
        // L3: the guard runs BEFORE the bump — `id + 1` on u64::MAX was a
        // one-frame remote ABORT (overflow-checks + panic=abort), and an
        // in-range absurd id would poison the mint counter
        if !self.plausible_wire_id(id) {
            tracing::warn!(%id, "refusing a checkpoint proposal with an implausible id");
            return;
        }
        self.next_id = self.next_id.max(id.saturating_add(1));
        let Some(head) = self.chain.head.as_ref() else {
            return;
        };
        if head.height != upto {
            tracing::debug!(%id, upto, head = head.height, "ignoring a checkpoint cut that is not our head");
            return;
        }
        // B6: not registered either - a co-sign after the heal re-earns it
        if self.chain_unsettled() {
            tracing::info!(id, upto, "cut=refused reason=chain_diverged");
            return;
        }
        // the variant comes from OUR genesis; `folded` is the wiki choice
        let kind = self.cut_kind(folded);
        let (state, ours) = match self.own_cut_state(upto, kind) {
            Ok((state, cut)) => (state, cut.hash),
            Err(_) if self.wiki_base_pending() || self.vault_base_pending() => {
                self.chain.cut_waiting.insert(from.to_string(), (id, upto, state_hash.to_string(), folded));
                self.tell_the_proposer_why(id, upto, CUT_BASE_LOADING);
                return;
            }
            Err(e) => {
                tracing::warn!(%id, error = %e, "cannot recompute the proposed checkpoint state");
                return;
            }
        };
        if ours != state_hash {
            tracing::warn!(%id, "refusing to co-sign a checkpoint that does not match our own projection");
            self.tell_the_proposer_once(from, id, upto, CUT_STATE_DIFFERS);
            return;
        }
        if !Self::can_serve(&state) {
            tracing::warn!(id, upto, "cut=refused reason=too_large");
            self.tell_the_proposer_once(from, id, upto, CUT_TOO_LARGE);
            return;
        }
        // NO id-collision signing (review finding): the peer chose the id,
        // and chain_sign_and_gossip_approval signs whatever change the id
        // RESOLVES to — an id that already names a surface or membership
        // proposal would turn this auto-cosign into an unattended approval
        // of a human-decision change (or let human approvals of that
        // proposal silently sign checkpoint bytes). Refuse any occupied id
        // that is not this exact checkpoint.
        let this = kind.change(upto, state_hash.to_string());
        if !self.id_free_for(id, &this) {
            tracing::warn!(%id, "refusing a checkpoint proposal whose id names a different change");
            return;
        }
        // L3: ONE cut per head — the identical (upto, state_hash) under a
        // second id would mint one registry entry + one signed Approved
        // per frame (1:1 outbound amplification); the first id IS the cut
        let mut moved = None;
        if let Some(other) = self.chain.proposal_changes.iter().find(|(o, c)| **o != id && **c == this).map(|(o, _)| *o) {
            // 5e: several proposers at one head - every seat settles on the
            // lowest id, moved once per (head, proposer)
            self.chain.cut_switched.retain(|(u, _)| *u == upto);
            if id > other || !self.chain.cut_switched.insert((upto, from.to_string())) {
                tracing::debug!(%id, upto, "ignoring a duplicate checkpoint cut under a fresh id");
                return;
            }
            self.chain.proposal_changes.remove(&other);
            self.release_id(other);
            moved = self.chain.pending_sigs.remove(&other);
        }
        self.chain.proposal_changes.insert(id, this);
        // the signed bytes carry no id: the others' verified signatures hold
        if let Some(p) = moved {
            let me = self.member();
            for a in p.sigs.iter().filter(|a| a.member != me && p.verified.contains(&a.member)) {
                self.collect_sig(id, p.height, &a.member, &a.sig, true);
                if let Some(q) = self.chain.pending_sigs.get_mut(&id) {
                    q.verified.insert(a.member.clone());
                }
            }
        }
        // replay guard: one signature per member per cut
        if self.own_signature_stands(id) {
            return;
        }
        // correctness attestation, not a product decision: co-sign directly
        self.chain_sign_and_gossip_approval(id);
    }

    /// A missing base arrived: judge again each cut that waited for it at
    /// the head it was proposed for; a stale one gives way to a fresh cut
    /// by the usual rule.
    pub(crate) fn rejudge_waiting_cuts(&mut self) {
        if self.wiki_base_pending() || self.vault_base_pending() {
            return;
        }
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let waiting = std::mem::take(&mut self.chain.cut_waiting);
        self.chain.cut_refused_sent.clear();
        for (from, (id, upto, hash, folded)) in waiting {
            if upto == head {
                self.receive_checkpoint_proposal_from(&from, id, upto, &hash, folded);
            }
        }
    }

    /// Tell the proposer this seat cannot sign cut `id` and why: a
    /// `VoteRefused` naming this seat, which an older build ignores.
    fn tell_the_proposer_why(&mut self, id: u64, upto: u64, reason: &str) {
        let waiting: std::collections::BTreeSet<u64> = self.chain.cut_waiting.values().map(|w| w.0).collect();
        self.chain.cut_refused_sent.retain(|(i, _)| waiting.contains(i));
        if !self.chain.cut_refused_sent.insert((id, reason.to_string())) {
            return;
        }
        tracing::info!(%id, upto, reason, "cut=waiting");
        self.send_cut_refusal(id, upto, reason);
    }

    /// 5c: once per proposer at this head, so fresh ids cannot turn a
    /// mismatch into a frame stream.
    fn tell_the_proposer_once(&mut self, from: &str, id: u64, upto: u64, reason: &str) {
        self.chain.cut_differs_sent.retain(|(u, _)| *u == upto);
        if !self.chain.cut_differs_sent.insert((upto, from.to_string())) {
            return;
        }
        self.send_cut_refusal(id, upto, reason);
    }

    fn send_cut_refusal(&mut self, id: u64, upto: u64, reason: &str) {
        let me = self.member();
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let env = self.make_env(
            me.clone(),
            WorkspaceEvent::VoteRefused { id: ProposalId(id), voter: me, height: upto + 1, head, reason: reason.to_string() },
        );
        self.record(env);
    }

    /// A peer said why it cannot sign cut `id`.
    pub(crate) fn note_cut_refusal(&mut self, id: u64, seat: &str, reason: &str) {
        let open = self.chain.proposal_changes.get(&id).is_some_and(|c| CutKind::of(c).is_some());
        if !open {
            return;
        }
        let reason = [CUT_BASE_LOADING, CUT_STATE_DIFFERS, CUT_TOO_LARGE].into_iter().find(|r| *r == reason).unwrap_or("unknown");
        self.chain.cut_refusals.retain(|(i, _), _| self.chain.proposal_changes.contains_key(i));
        self.chain.cut_refusals.insert((id, seat.to_string()), reason.to_string());
    }

    /// `status.chain_sync.cut_wait`: the seats the open cut waits for.
    pub(crate) fn cut_wait(&self) -> Vec<molt_core::CutWait> {
        let Some(id) = self.chain.proposal_changes.iter().find(|(_, c)| CutKind::of(c).is_some()).map(|(id, _)| *id) else {
            return Vec::new();
        };
        let me = self.member();
        let signed = self.chain.pending_sigs.get(&id).map(|p| p.verified.clone()).unwrap_or_default();
        let unseen = self.unseen_seats();
        self.roster()
            .into_iter()
            .filter(|m| !signed.contains(m))
            .map(|m| {
                let reason = if m == me {
                    if self.wiki_base_pending() || self.vault_base_pending() { CUT_BASE_LOADING } else { "unknown" }.to_string()
                } else if let Some(r) = self.chain.cut_refusals.get(&(id, m.clone())) {
                    r.clone()
                } else if unseen.contains(&m) {
                    "offline".to_string()
                } else {
                    "unknown".to_string()
                };
                molt_core::CutWait { seat: m, reason }
            })
            .collect()
    }

    /// K6: take the bytes read from `wiki_base.bin` as this holder's
    /// folded base - only if they answer the commitment the chain carries.
    /// Anything else is deleted: the tree is a cache of threshold-signed
    /// content, so damaged bytes mean "fetch again", never a refused
    /// workspace (§4.9.9).
    pub(crate) fn adopt_wiki_base(&mut self, bytes: Option<Vec<u8>>) {
        self.chain.wiki_base = None;
        let Some(bytes) = bytes else { return };
        let Some((want, _)) = self.wiki_base_committed() else {
            // nothing commits to a base any more - the file is residue
            self.persist_wiki_base(None);
            return;
        };
        let have = molt_storage::content_hash(&bytes);
        let tree = molt_core::wiki_fold::wiki_base_from_canonical_bytes(&bytes);
        match tree {
            Ok(tree) if have == want => {
                self.chain.wiki_base = Some(tree);
                self.rejudge_waiting_cuts();
            }
            Ok(_) => {
                tracing::warn!(%have, %want, "the stored wiki base is not the committed one - dropping it");
                self.persist_wiki_base(None);
            }
            Err(e) => {
                tracing::warn!(error = %e, "the stored wiki base does not parse - dropping it");
                self.persist_wiki_base(None);
            }
        }
        // R2: every walk that ran while the base was pending was a no-op
        // (§4.9.6 demands it), so a reopen left patches the base had long
        // invalidated sitting open forever. Re-check the moment it answers.
        if self.chain.wiki_base.is_some() {
            self.supersede_stale_wiki(None);
        }
    }

    /// Forget a held tree the projection no longer commits to - the fetch
    /// tick then gets the right one. Silent by design: a re-anchor onto a
    /// newer cut is the normal way here.
    pub(crate) fn drop_a_stale_wiki_base(&mut self) {
        let want = self.wiki_base_committed().map(|(h, _)| h);
        let stale = self
            .held_wiki_base()
            .is_some_and(|t| Some(super::wiki_base::commitment(t).0) != want);
        if stale {
            self.chain.wiki_base = None;
        }
    }

    /// The base commitment this holder's own projection carries (K6).
    pub(crate) fn wiki_base_committed(&self) -> Option<(String, u64)> {
        self.applied_payloads(Surface::Memory)
            .find_map(super::wiki_base::base_commitment_of)
    }

    /// Write the folded base to disk (`None` drops it). Returns whether it
    /// is durable - a cut must not forget the patches it folded away while
    /// the tree is only in memory.
    pub(crate) fn persist_wiki_base(&self, tree: Option<&std::collections::BTreeMap<String, String>>) -> bool {
        let Some(active) = &self.active else {
            return true;
        };
        let bytes = tree.map(molt_core::wiki_fold::wiki_base_canonical_bytes);
        active.handle.persist_wiki_base_blocking(bytes)
    }

    /// WP4b: a served blob arrives ahead of its anchor. Stash it (runtime
    /// only) after the cheap forgery check — the REAL verification happens
    /// in [`State::try_adopt_from_blob`] once the anchor block is here.
    /// One blob per roster member, its newest: nobody's blob stands in the
    /// way of another's.
    pub(crate) fn receive_checkpoint_blob(&mut self, from: &str, blob: molt_core::CheckpointState) {
        // only useful when we are strictly BEHIND the served cut (head ==
        // upto means only the anchor is missing — the normal apply path
        // covers that without the full-state blob)
        let behind = match &self.chain.head {
            None => true,
            Some(head) => head.height < blob.upto,
        };
        // no block can anchor past the last height
        if !behind || blob.upto == u64::MAX || !self.roster().iter().any(|m| m == from) {
            return;
        }
        let rid = molt_storage::republic_id(
            &blob.founding_name,
            blob.rule_m,
            blob.rule_n,
            &blob.founding_identities,
        );
        if rid != self.republic_id() || rid != blob.republic_id {
            tracing::warn!("dropping a served checkpoint blob that does not recompute to this republic");
            return;
        }
        // honest seats serve the same bytes: hold them once
        let same = self.chain.served_blobs.values().find(|held| ***held == blob).cloned();
        self.chain.served_blobs.insert(from.to_string(), same.unwrap_or_else(|| std::sync::Arc::new(blob)));
        self.try_adopt_from_blob();
    }

    /// Adopt blob + buffered anchor/suffix once both are here: build the
    /// longest consecutive candidate from the buffer and run the FULL
    /// suffix verification — all-or-nothing, nothing is trusted from the
    /// stash until it passes.
    /// Every blob whose anchor is buffered is tried, the newest cut first;
    /// one that fails is dropped alone.
    pub(crate) fn try_adopt_from_blob(&mut self) {
        // the chain advanced past a cut through the normal apply path — its
        // blob is dead weight now; one no block can anchor never adopts
        let head = self.chain.head.as_ref().map(|h| h.height);
        self.chain.served_blobs.retain(|_, b| b.upto != u64::MAX && head.map_or(true, |h| h <= b.upto));
        let pending = &self.chain.pending_blocks;
        let mut ready: Vec<_> = self
            .chain
            .served_blobs
            .values()
            .filter(|b| pending.contains_key(&b.upto.saturating_add(1)))
            .cloned()
            .collect();
        ready.sort_by_key(|b| std::cmp::Reverse(b.upto));
        ready.dedup_by(|a, b| std::sync::Arc::ptr_eq(a, b));
        for blob in ready {
            if self.adopt_from_blob(blob) {
                return;
            }
        }
    }

    /// `true` = the chain is re-anchored on `blob`.
    fn adopt_from_blob(&mut self, blob: std::sync::Arc<molt_core::CheckpointState>) -> bool {
        let anchor_height = blob.upto.saturating_add(1);
        let mut candidate = Vec::new();
        let mut h = anchor_height;
        while let Some(b) = self.chain.pending_blocks.get(&h) {
            candidate.push(b.clone());
            let Some(next) = h.checked_add(1) else { break };
            h = next;
        }
        match walk_suffix_chain(&blob, &candidate, &self.republic_id(), self.held_bases()).map(|w| w.head) {
            Ok(_) if self.cut_lacks_final(&blob) => {
                self.chain.served_blobs.retain(|_, b| !std::sync::Arc::ptr_eq(b, &blob));
                let from = self.chain.pending_from.get(&anchor_height).cloned().unwrap_or_default();
                let since = self.final_height();
                self.refuse_final(&from, None, &candidate[0], since);
                false
            }
            // tried again with the next block
            Ok(_) if !self.check_before_cut() => {
                tracing::error!("checks=not_written action=keep_history");
                false
            }
            Ok(_) if !self.latch_pruned_anchor(anchor_height) => {
                tracing::error!("anchor=not_written action=keep_history");
                false
            }
            Ok(head) => {
                let new_height = head.height;
                self.chain.served_blobs.clear();
                self.set_checkpoint_blob(Some(std::sync::Arc::unwrap_or_clone(blob)));
                self.chain_will_change();
                self.chain.blocks = candidate.clone();
                self.chain.fresh_memo.take();
                self.set_verified_head(head);
                self.chain.pending_blocks.retain(|h, _| *h > new_height);
                self.drop_unsigned_pending();
                // another branch's fold order: its stamps are not this one's
                self.forget_wiki_stamps();
                self.apply_chain_to_state();
                // the re-anchor may commit to a DIFFERENT tree than the one
                // held here; keeping that one would leave a base answering
                // no commitment (D9) where a fetch belongs
                self.drop_a_stale_wiki_base();
                self.drop_a_stale_vault_base();
                // The cards are settled: `apply_chain_to_state` folded the
                // blob's consumed ids (else they zombie as Proposed and the
                // re-base re-signs them into dead gossip — review finding)
                // and every suffix block's card through
                // `settle_cards_against_chain` — terminal state, stashed
                // voters, dropped signatures. What the block-by-block path
                // (`after_block_applied`) still owes per block: the Applied
                // event, the org refresh and a Restored seat's stale
                // announce-cooldown; stale signatures re-base once at the end.
                let mut org_touched = false;
                let mut boards = Vec::new();
                for block in &candidate {
                    match &block.change {
                        ChainChange::Applied {
                            proposal_id,
                            surface,
                            payload,
                        } => {
                            self.emit(Event::Applied {
                                id: ProposalId(*proposal_id),
                                surface: *surface,
                            });
                            if *surface == Surface::Organization {
                                org_touched = true;
                            } else if *surface == Surface::Files {
                                self.after_files_applied(payload);
                            } else if *surface == Surface::Vault {
                                self.after_vault_applied(*proposal_id, payload);
                            } else if *surface == Surface::Quests {
                                boards.push(*proposal_id);
                            } else if *surface == Surface::Consulate {
                                self.after_consulate_applied(*proposal_id);
                            } else if *surface == Surface::Diplomacy {
                                self.after_diplomacy_applied(*proposal_id);
                            }
                        }
                        ChainChange::Membership {
                            op: MembershipOp::Restored,
                            member,
                            ..
                        } => {
                            self.recovery.mesh_extension_at.remove(member);
                        }
                        _ => {}
                    }
                }
                if org_touched {
                    self.after_org_applied();
                }
                if !boards.is_empty() {
                    // each suffix package wakes as it would have applied live
                    for id in boards {
                        self.board_wake_of(id);
                    }
                    self.refresh_board_fold();
                }
                // never a start here (§3.3): only the purse's commit
                self.wallet_on_commit();
                self.rebase_pending_approvals();
                self.persist_chain_now();
                if self.chain.catchup_from.is_some_and(|f| f <= new_height) {
                    self.chain.catchup_from = None;
                }
                tracing::info!(height = new_height, "re-anchored on a served checkpoint");
                true
            }
            Err(e) => {
                // drop THIS blob; its sender's next serve takes the slot
                self.chain.served_blobs.retain(|_, b| !std::sync::Arc::ptr_eq(b, &blob));
                tracing::warn!(error = %e, "served checkpoint blob + suffix do not verify - blob dropped");
                false
            }
        }
    }
}
