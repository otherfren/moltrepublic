// SPDX-License-Identifier: GPL-3.0-or-later

//! The event applier — milestone S0 of concept-workspace-storage.md.
//!
//! Every handler follows one shape: **validate → build a
//! [`WorkspaceEvent`] → [`State::apply`]**. `apply` is the *only* thing that
//! mutates workspace state (chat, surface logs, proposals, roster), and it
//! reads nothing but the envelope — timestamps and identities come from the
//! envelope, clocks run only at event creation. That makes replaying a
//! persisted log byte-for-byte equivalent to having executed the commands
//! live, which is what the keystone determinism test pins.

use molt_core::{
    EngineStateDump, EventEnvelope, MemberId, MoltError, ProposalRecord, ProposalState, Reply, Surface,
    WorkspaceEvent, WorkspaceSnapshot,
};
use sha2::{Digest, Sha256};

use crate::check::shares::SHARE_FAILED;
use crate::{now_secs, ReplicaState, State};

/// Write a snapshot every N events (plus one on clean close). Snapshots are
/// an optimization; the log holds the truth.
const SNAPSHOT_EVERY: u64 = 1000;

/// Domain-separation tag of the P4 legacy-id synthesis (chat bus). The
/// formula is a **cross-node contract** — every node must derive the same
/// id for the same legacy message, or id-addressed events stop converging:
/// `sha256(TAG ‖ le64(sender_ordinal) ‖ from ‖ le64(ts) ‖ body)[..16]`.
/// Pinned by literals in `legacy_log_replay_synthesizes_stable_ids`.
const LEGACY_ID_TAG: &[u8] = b"molt-chat-legacy-id\0";

/// Synthesize the stable id of a legacy (pre-chat-bus, nil-id) chat message
/// from its **per-sender ordinal** — how many messages from the same `from`
/// preceded it at insertion. Pre-chat-bus delivery is in-order **per sender
/// only**, so the GLOBAL log position of a cross-sender interleaving differs
/// between nodes and must never enter the hash; the per-sender ordinal is
/// identical everywhere. Both ingest choke points — [`State::apply`]'s
/// `Chat` arm and [`State::restore_dump`] — count the same prefix, so full
/// replay and snapshot+tail agree on every id (the determinism keystone).
fn legacy_message_id(ordinal: usize, from: &str, ts: u64, body: &str) -> molt_core::MessageId {
    let mut h = Sha256::new();
    h.update(LEGACY_ID_TAG);
    h.update(u64::try_from(ordinal).unwrap_or(u64::MAX).to_le_bytes());
    h.update(from.as_bytes());
    h.update(ts.to_le_bytes());
    h.update(body.as_bytes());
    let digest = h.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    molt_core::MessageId(id)
}

impl State {
    /// Stamp the next envelope: seq from the workspace's monotonic counter,
    /// ts from the engine clock — the one place a clock runs. An envelope
    /// this node AUTHORS also carries the in-order chain (G7): `prev_seq` =
    /// the seq of our previous own ackable envelope, so a receiver can hold
    /// it until the predecessor landed. Re-recorded PEER events (the wire
    /// receive path) stay unstamped — they are never fanned out, and a zero
    /// serializes away (byte-identical legacy log frames).
    pub(crate) fn make_env(&mut self, by: MemberId, body: WorkspaceEvent) -> EventEnvelope {
        let ts = now_secs();
        self.make_env_at(by, ts, body)
    }

    /// [`Self::make_env`] at a GIVEN stamp — for re-authoring a peer's
    /// event into the own log: a ts-derived verdict (`declined_at`) has to
    /// replay to the value the live wire path produced.
    pub(crate) fn make_env_at(
        &mut self,
        by: MemberId,
        ts: u64,
        body: WorkspaceEvent,
    ) -> EventEnvelope {
        let prev_seq = if by == self.member() { self.delivery.last_own_ackable } else { 0 };
        let env = EventEnvelope {
            seq: self.next_seq,
            ts,
            by,
            body,
            prev_seq,
        };
        self.next_seq += 1;
        env
    }

    /// Apply one envelope, hand it to the open workspace's writer (if
    /// any), and wake the transport. The reply waits for neither the disk
    /// nor the network: the writer group-commits on its own clock, and the
    /// net wakeup carries no data (the log/feed is the outbox — transport
    /// concept §2). A lagging or failing writer surfaces honestly in the
    /// session notice.
    pub(crate) fn record(&mut self, env: EventEnvelope) {
        self.record_with(env, None);
    }

    /// [`Self::record`], appending `env` together with an MLS snapshot in
    /// one writer step when `mls` is given; `true` when that pair is
    /// durable (always `false` without a snapshot).
    pub(crate) fn record_with(&mut self, env: EventEnvelope, mls: Option<Vec<u8>>) -> bool {
        self.record_with_welcomes(env, mls, None)
    }

    /// [`Self::record_with`]; `welcomes` replaces the owed re-key Welcomes
    /// in the same writer step as `mls`.
    pub(crate) fn record_with_welcomes(
        &mut self,
        env: EventEnvelope,
        mls: Option<Vec<u8>>,
        welcomes: Option<Vec<molt_core::PendingRekeyWelcome>>,
    ) -> bool {
        let seq = env.seq;
        let durable = self.append_recorded(env, mls, welcomes);
        // an envelope made but not yet recorded must keep its place in the log
        if seq.saturating_add(1) == self.next_seq {
            self.keepalive_if_due();
        }
        durable
    }

    fn append_recorded(
        &mut self,
        env: EventEnvelope,
        mls: Option<Vec<u8>>,
        welcomes: Option<Vec<molt_core::PendingRekeyWelcome>>,
    ) -> bool {
        #[cfg(test)]
        match &env.body {
            WorkspaceEvent::Committed(b) => {
                crate::chain::RECORDED_CHAIN.with(|r| r.borrow_mut().push(("committed", b.height)));
            }
            WorkspaceEvent::Approved { height, .. } => {
                crate::chain::RECORDED_CHAIN.with(|r| r.borrow_mut().push(("approved", *height)));
            }
            _ => {}
        }
        #[cfg(test)]
        if env.by == self.member() && crate::net::crosses_wire(&env.body) {
            self.chain.lock.outbox.push(env.clone());
        }
        self.apply(&env);
        if env.by == self.member() && is_vote(&env.body) {
            self.vote_unsynced = true;
        }
        // the demo mesh mirrors + wakes now; every other outbox reads the
        // storage log and is woken by its writer once the event is synced
        if let Some(net) = &self.net {
            net.publish(&env);
        }
        let plain = mls.is_none();
        let windows = if welcomes.is_some() {
            Some(self.storable_windows())
        } else {
            mls.as_ref().and_then(|_| self.windows_with_ratchet())
        };
        let paired = windows.is_some();
        let Some(active) = &self.active else {
            return false;
        };
        let seq = env.seq;
        #[cfg(test)]
        {
            // every seq taken reaches the writer, in order
            let expected = self.delivery.logged.unwrap_or(active.handle.synced_seq() + 1);
            assert_eq!(seq, expected, "the log misses a seq: {:?}", env.body);
            self.delivery.logged = Some(seq + 1);
        }
        let durable = match (mls, welcomes) {
            (Some(mls), Some(w)) => active.handle.append_rekey_blocking(env, mls, windows, w),
            (Some(mls), None) => active.handle.append_with_mls_blocking(env, mls, windows),
            (None, _) => {
                let local = self.local_vote(&env);
                if !active.handle.append_local(env, local) {
                    self.session.notice = "storage-lagging".to_string();
                }
                false
            }
        };
        let failed = active.handle.failed();
        if paired && durable {
            self.windows_queued();
        }
        // delivery guarantee §4.6: the debounced live ratchet persist rides
        // RECORD (traffic-coupled), because the presence tick is a 30 s beat
        // — a hard kill between ticks would otherwise regress the ratchet by
        // a whole burst. Early-outs on the debounce; cheap in the hot path.
        // Not inside a delivery: that frame is consumed but not logged yet,
        // the 1 s delivery tick takes it.
        // After the append: the persist may drain a re-key, which records.
        if plain && self.delivery.landing.is_empty() {
            self.persist_mls_if_due(self.presence_now());
        }
        if failed {
            self.delivery.storage_behind = true;
            self.session.notice = "storage-failed".to_string();
        } else if seq % SNAPSHOT_EVERY == 0 {
            self.snapshot_to_disk();
        }
        durable
    }

    /// Sync before confirming an operator vote. An explicit disk wait
    /// leaves the decision unconfirmed (`persistent_chain.md` §7.1).
    pub(crate) fn sync_votes(&mut self, res: Result<Reply, MoltError>) -> Option<Result<Reply, MoltError>> {
        let flush_log = std::mem::take(&mut self.vote_unsynced);
        let snapshot = self.vote_snapshot.take();
        if !flush_log && snapshot.is_none() {
            return Some(res);
        }
        let Some(handle) = self.active.as_ref().map(|a| a.handle.clone()) else {
            return Some(res);
        };
        let reply = self.deferred_reply.take();
        tokio::task::spawn_blocking(move || {
            // The explicit wait reports a decision still in memory.
            let waiting = match &res {
                Ok(Reply::Vote { held: Some(s), .. }) => s == crate::chain::DISK_WAIT,
                Ok(Reply::Proposed { warnings, .. }) => warnings.iter().any(|w| w == crate::chain::DISK_WAIT),
                _ => false,
            };
            let saved = (!flush_log || handle.flush_blocking())
                && snapshot.map_or(true, |s| s.blocking_recv().unwrap_or(false));
            let res = if saved || waiting {
                res
            } else {
                tracing::error!("votes=unsynced");
                res.and(Err(MoltError::Storage("vote not confirmed on disk".to_string())))
            };
            if let Some(reply) = reply {
                let _ = reply.send(res);
            }
        });
        None
    }

    /// Write a snapshot now: for state the log cannot rebuild.
    pub(crate) fn snapshot_to_disk(&self) {
        if let Some(active) = &self.active {
            active.handle.snapshot(self.snapshot_now());
        }
    }

    /// **The only mutator of workspace state.** No clock, no config, no
    /// randomness — everything it needs is in the envelope, so replay is
    /// deterministic. Validation happened before the event was created;
    /// an envelope that no longer matches (e.g. an out-of-range index from
    /// a corrupted log) is ignored rather than panicking.
    pub(crate) fn apply(&mut self, env: &EventEnvelope) {
        self.apply_local(env, None);
    }

    pub(crate) fn apply_local(&mut self, env: &EventEnvelope, local: Option<&molt_storage::LocalVote>) {
        use molt_storage::LocalVote;
        let received = match local {
            Some(LocalVote::ParkedAt(since) | LocalVote::Waiting { since, .. }) => Some((*since).min(self.presence_now())),
            _ => None,
        };
        match &env.body {
            WorkspaceEvent::Founded {
                name,
                rule_m,
                rule_n: _,
                member,
                roster,
                identities,
                attestations: _,
                republic_id,
                // the ratified charter lives in the genesis frame (immutable);
                // the ratified charter, surfaced by the Constitution surface
                agenda,
                // read by verifiers recomputing the signed bytes from the log,
                // not by the applier — the live pool comes from transport.state
                relays: _,
                features,
            } => {
                self.replica = Some(ReplicaState {
                    name: name.clone(),
                    member: member.clone(),
                    roster: roster.clone(),
                    rule_m: *rule_m,
                    identities: identities.clone(),
                    agenda: agenda.clone(),
                    features: features.clone(),
                    republic_id: republic_id.clone(),
                    founded_ts: env.ts,
                });
            }
            WorkspaceEvent::MemberJoined { member } => {
                if let Some(r) = &mut self.replica {
                    if !r.roster.contains(member) {
                        r.roster.push(member.clone());
                    }
                }
            }
            WorkspaceEvent::Chat(msg) => {
                let mut msg = msg.clone();
                // P4: a legacy message (pre-chat-bus, nil id) gets its
                // stable id synthesized deterministically from its
                // PER-SENDER ordinal (cross-node stable — global positions
                // are not) — the same formula as restore_dump, so replay
                // and snapshot+tail agree. After this line no message in
                // state carries a nil id, and chat_pos indexes the whole
                // log (the pre-B1 nil-skip is obsolete).
                if msg.id.is_nil() {
                    let ordinal = self.sender_ordinal(&msg.from, self.chat.len());
                    msg.id = legacy_message_id(ordinal, &msg.from, msg.ts, &msg.body);
                }
                // a legacy numeric quote resolves to the (possibly just
                // synthesized) id of the message it pointed at — the index
                // is still well-defined at apply time; the legacy field
                // itself stays readable and is never written by new code
                // (WP4a: not on a node that has physically pruned — the
                // positions moved, so resolving would attribute the quote to
                // an innocent surviving message. It stays unresolved instead.)
                if msg.quote_id.is_none() && !self.chat_pruned {
                    if let Some(q) = msg.quote {
                        msg.quote_id = usize::try_from(q)
                            .ok()
                            .and_then(|i| self.chat.get(i))
                            .map(|m| m.id);
                    }
                }
                self.chat_pos.insert(msg.id, self.chat.len());
                self.chat.push(msg);
            }
            WorkspaceEvent::ChatReacted {
                index,
                id,
                emoji,
                by,
                op,
            } => {
                // A peer's local copy carries its wire seq in prev_seq, as for stances.
                if let Some(id) = id.filter(|_| env.prev_seq != 0 && env.by != self.member()) {
                    self.reaction_seqs.entry(id).or_default().insert(by.clone(), (env.seq, env.prev_seq));
                }
                let Some(msg) = self.chat_target(id, *index) else {
                    return;
                };
                // a reaction never lands on a tombstone (delete clears
                // reactions) — otherwise a concurrent react/delete pair
                // would converge differently per arrival order
                if msg.deleted_by.is_some() {
                    return;
                }
                let has_this = msg.reactions.get(emoji).is_some_and(|who| who.contains(by));
                // `Some(op)` is an idempotent set/unset — the SENDER already
                // resolved the toggle, so a redelivered duplicate is a
                // no-op. `None` is a legacy (pre-op) event and replays with
                // the original toggle semantics, bit-identically.
                let want_this = match op {
                    Some(molt_core::ReactOp::Add) => true,
                    Some(molt_core::ReactOp::Remove) => false,
                    None => !has_this,
                };
                if want_this == has_this {
                    return;
                }
                // one reaction per member: any previous emoji of theirs goes
                for who in msg.reactions.values_mut() {
                    who.retain(|w| w != by);
                }
                msg.reactions.retain(|_, who| !who.is_empty());
                if want_this {
                    msg.reactions.entry(emoji.clone()).or_default().push(by.clone());
                }
            }
            WorkspaceEvent::ChatDeleted { index, id, by } => {
                let Some(msg) = self.chat_target(id, *index) else {
                    return;
                };
                msg.body.clear();
                msg.reactions.clear();
                // a tombstone carries no read receipts either (the read/delete
                // pair commutes: a receipt arriving after the delete is
                // dropped by the ChatRead arm's tombstone guard)
                msg.read_by.clear();
                // deleting the message drops a file share with it
                msg.file = None;
                msg.deleted_by = Some(by.clone());
            }
            WorkspaceEvent::FileRemoved { index, id, .. } => {
                if let Some(file) = self.chat_target(id, *index).and_then(|m| m.file.as_mut()) {
                    file.available = false;
                }
            }
            WorkspaceEvent::ChatRead { ids, by } => {
                // read receipts address purely by stable id (post-chat-bus).
                // An unknown id is ignored here — the wire arm parks it until
                // the message arrives, then drains it back through here.
                for id in ids {
                    let Some(msg) = self.chat_target(&Some(*id), 0) else {
                        continue;
                    };
                    // never on a tombstone (delete clears read_by → commute),
                    // and the author never receipts their own message
                    if msg.deleted_by.is_some() || &msg.from == by {
                        continue;
                    }
                    // monotonic idempotent insert — at-least-once redelivery
                    // is a harmless no-op
                    msg.read_by.insert(by.clone());
                }
            }
            WorkspaceEvent::TaskMarked { task, mark, n } => {
                use molt_core::board_marks::{arrived, set_mark, set_own_mark, AHEAD_MS};
                self.marks_live = true;
                // the envelope's stamp is this node's clock at arrival: replay agrees
                let now = env.ts.saturating_mul(1000);
                let e = arrived(*mark, *n, now);
                if env.by == self.member() {
                    set_own_mark(&mut self.board_marks, task, &env.by, e, now);
                    if *n > self.own_mark_n || self.own_mark_n > now.saturating_add(AHEAD_MS) {
                        self.own_mark_n = *n;
                    }
                } else {
                    set_mark(&mut self.board_marks, task, &env.by, e);
                }
            }
            WorkspaceEvent::Proposed {
                id,
                surface,
                payload,
            } => {
                self.wake.proposed_at.entry(id.0).or_insert(env.ts);
                // OR-insert, like `receive_proposed`: a re-serve of an id
                // this node already tracks (WP2 answers RECORD the served
                // Proposed envelopes) must not clobber the live record —
                // an unconditional insert wiped the collected decliners on
                // every answered ChainRequest (review 2026-08-09)
                if let Some(p) = self.proposals.get(&id.0) {
                    if p.surface != *surface || p.payload != *payload {
                        tracing::warn!(id = id.0, "replaying a Proposed whose id names another change");
                    }
                }
                // the same attribution the live wire path runs, from the
                // recording envelope's author, so replay stays deterministic
                self.proposals
                    .entry(id.0)
                    .or_insert_with(|| ProposalRecord::new(*surface, payload.clone(), env.by.clone()));
                if self.proposals.get(&id.0).is_some_and(|p| p.surface == *surface && p.payload == *payload) {
                    self.attribute_card(id.0, &env.by);
                }
                self.next_id = self.next_id.max(id.0.saturating_add(1));
                // The adopted wiki tree is not available during tail replay.
                if *surface == Surface::Memory {
                    if matches!(local, Some(LocalVote::WikiConflict)) {
                        self.supersede_as_conflict(id.0);
                    } else {
                        self.supersede_stale_wiki(None);
                    }
                }
                let _ = self.register_parked_withdrawal(id.0);
                let _ = self.register_parked_declines(id.0);
            }
            // A wait on an applied card carries no stance or lock intent.
            WorkspaceEvent::Approved { id, height, .. } if env.by != self.member()
                && (matches!(local, Some(LocalVote::Waiting { after_apply: true, .. }))
                    || self.waits_on_applied(id.0, *height)) => {}
            WorkspaceEvent::Approved { id, by, height, sig } => {
                // the OWN decision register is ephemeral: an own Approved in
                // the own log means this node signed, so a restart rebuilds
                // it here — else the next re-base drops the standing
                // decision. Both sides must be us: since the ingest keeps a
                // peer's vote in the own log, a re-serve carrying OUR name
                // in the body is that peer's claim, not our decision.
                let own = *by == self.member() && env.by == self.member();
                // the card precedes its approval in the own log: an id that
                // names nothing yet was a cut's
                let mine = own && self.replay_own_approval(id.0);
                // B7: a vote its own author recorded is a standing intent
                if env.by == *by {
                    self.lock_note_intent(id.0, by);
                    if own && sig.is_empty() {
                        self.chain.lock.intent_sent.insert(id.0);
                        self.chain.lock.intent_at.entry(id.0).or_insert(*height);
                    }
                }
                // R12: the signature collection is ephemeral too, and the
                // reopen rebuilds it from here. An own-authored own
                // signature is genuine by construction (nothing else writes
                // one into this log); every other one waits for
                // `reverify_all_pending`, run once the chain is adopted.
                // only an own vote dates the card on THIS seat - a B7
                // intent carries the head+1 it was cast at, like a signature
                if mine && self.chain.adoption_pending && (*height > 0 || !sig.is_empty()) {
                    self.note_replay_held(id.0, *height);
                }
                if !sig.is_empty() {
                    self.collect_sig_via(&env.by, id.0, *height, by, sig, mine);
                    // `collect_sig` only CLEARS the old verdict — the
                    // verified mark is the caller's, as in every signing path
                    if mine {
                        if let Some(p) = self.chain.pending_sigs.get_mut(&id.0) {
                            p.verified.insert(by.clone());
                        }
                    }
                }
                // the live arm's stance mark, rebuilt from the kept stamp and seq
                if env.by == *by {
                    let since = received.unwrap_or_else(|| self.presence_now());
                    self.newer_approval_at(id.0, by, env.ts, env.prev_seq, since);
                }
                // D2 replay twin of the live clears: the newest stance wins
                // — an own log that recorded decline-then-approve must
                // reconstruct the approve as the standing one. Only the
                // voter's own frame: a relayed signature may be older. No
                // look at the mark: the live gate let no older frame in, and
                // logs from before the marks count in their order
                if let Some(p) = self.proposals.get_mut(&id.0).filter(|_| env.by == *by) {
                    if p.state == ProposalState::Proposed {
                        p.decliners.retain(|d| d != by);
                    }
                }
                // Replay projection, deliberately a plain count: live
                // approvals are already deduplicated at their source
                // (`cmd_approve` refuses a second local approval; the chain
                // collects distinct signatures and ignores this counter), so
                // this arm only reconstructs what a log recorded — including
                // legacy pre-chain logs whose counter once simulated peers.
                if let Some(p) = self.proposals.get_mut(&id.0) {
                    if p.state == ProposalState::Proposed {
                        p.approvals += 1;
                    }
                }
            }
            WorkspaceEvent::Withdrawn { id, by } => {
                // the proposer's retraction — all rules in
                // [`State::register_withdraw`]; emit-free on replay
                let _ = self.register_withdraw(id.0, by, env.ts);
            }
            WorkspaceEvent::Declined { id, by, hash } => {
                // a decline is ONE member's voice, not a veto: the proposal
                // turns Rejected only when approval can no longer reach the
                // threshold (declines > n − m; pre-ritual keeps the
                // single-operator semantics — one decline is the exit). An
                // own-log decline whose FOREIGN proposal is not registered
                // yet parks instead of vanishing — the WP2 re-serve brings
                // the proposal back, and the vote must still be standing.
                // All in [`State::register_decline`]; the outcome is
                // ignored here, replay must not ring frontends.
                let wire_seq = match self.stance_mark(id.0, by) {
                    _ if env.by == self.member() => 0,
                    // logged without its seq by a build before v0.2.3: within
                    // one second the log's order counts
                    Some((ts, seq)) if env.prev_seq == 0 && ts == env.ts => seq.saturating_add(1),
                    _ => env.prev_seq,
                };
                let since = received.unwrap_or_else(|| self.presence_now());
                self.register_decline_at(id.0, by, env.ts, wire_seq, hash, since);
            }
            WorkspaceEvent::Applied { id } => {
                if let Some(p) = self.proposals.get_mut(&id.0) {
                    if p.state == ProposalState::Proposed {
                        p.settle_applied();
                        p.applied_at = env.ts;
                        let payload = p.payload.clone();
                        let surface = p.surface;
                        let moved = Self::wiki_payload_paths(&payload);
                        self.applied.entry(surface).or_default().push((Some(id.0), payload));
                        if surface == Surface::Memory {
                            // the base moved — the supersede walk runs in
                            // the legacy apply path too (§4 determinism)
                            self.note_wiki_change(moved.as_ref());
                            self.supersede_stale_wiki(moved.as_ref());
                        }
                    }
                }
            }
            WorkspaceEvent::MemberSeen { .. } => {
                // presence is runtime state owned by the transport; the
                // variant exists so checkpoints have a schema slot
            }
            WorkspaceEvent::MembershipProposed { id, op, member, consent, .. } => {
                // the approval surface (recovery approval design, 2026-08-08):
                // the gossip that makes every member sign the SAME change also
                // creates the HUMAN-facing record — one applier for the
                // proposer, every receiver and replay. Idempotent (`entry`):
                // a re-gossip must not reset collected votes. The CHAIN-side
                // registration stays in the net ingest — the chain is not
                // rebuilt from the log — and `proposal_change` refuses to
                // resolve a membership record without it, so a half-restored
                // state can never sign fabricated bytes.
                self.proposals.entry(id.0).or_insert_with(|| ProposalRecord::new(Surface::Organization, serde_json::json!({
                        "op": match op {
                            molt_core::MembershipOp::Restored => "restore_member",
                            molt_core::MembershipOp::Joined => "add_member",
                        },
                        "member": member,
                    }), env.by.clone()));
                // within the wire id window only: a pre-gate log entry (or a
                // hostile replay) must not poison the counter on rebuild
                if self.plausible_wire_id(id.0) {
                    self.next_id = self.next_id.max(id.0.saturating_add(1));
                }
                if let Some(consent) = consent {
                    self.note_restore_consent(id.0, member, consent);
                }
                // the live order: a withdrawn card takes no declines
                let _ = self.register_parked_withdrawal(id.0);
                let _ = self.register_parked_declines(id.0);
            }
            // this node's OWN announcement: the series stamp survives a
            // restart through the replay, so a later want re-announces
            // instead of re-queuing the whole series (mirroring §3.2)
            WorkspaceEvent::FileServed { id, at } if env.by == self.member() => {
                let stamp = self.files.series.entry(*id).or_insert(*at);
                // A later announcement can follow a clock correction. Replay uses its own envelope time.
                let latest = env.ts.saturating_add(crate::net::WIRE_STAMP_SKEW_SECS);
                if *at <= latest && (*stamp > latest || *at > *stamp) {
                    *stamp = *at;
                }
            }
            // D4: the block's DISPLAY stamp - the chain carries none, and
            // the replay refills this from the same envelopes
            WorkspaceEvent::Committed(block) => {
                let slot = self.chain.block_ts.entry(block.height).or_insert(env.ts);
                *slot = (*slot).min(env.ts);
                let at = *slot;
                // …and the applied card's stamp with it: our OWN seal records
                // this envelope only AFTER `after_block_applied` ran, so this
                // is the sealer's only chance to stamp the card
                if let molt_core::ChainChange::Applied { proposal_id, .. } = &block.change {
                    self.stamp_applied_at(*proposal_id, at);
                }
            }
            WorkspaceEvent::VoteRefused { .. }
            | WorkspaceEvent::ChainRequest { .. }
            | WorkspaceEvent::CheckpointProposed { .. }
            | WorkspaceEvent::CheckpointServed { .. }
            | WorkspaceEvent::CheckpointServedPart { .. }
            | WorkspaceEvent::MlsCommit { .. }
            | WorkspaceEvent::MeshAnnounced { .. }
            | WorkspaceEvent::FileRequested { .. }
            | WorkspaceEvent::FileWanted { .. }
            | WorkspaceEvent::FileServed { .. }
            | WorkspaceEvent::LockPrepare { .. }
            | WorkspaceEvent::LockPromise { .. }
            | WorkspaceEvent::LockAccept { .. }
            | WorkspaceEvent::LockAccepted { .. }
            | WorkspaceEvent::LockNack { .. }
            | WorkspaceEvent::LockAmnesiaAsk { .. }
            | WorkspaceEvent::LockAmnesiaReply { .. }
            | WorkspaceEvent::BranchChoiceProposed { .. }
            | WorkspaceEvent::BranchChoiceApproved { .. } => {
                // chain transport/coordination frames (a catch-up request, a
                // raw MLS re-key commit, a relayed mesh announce, a file
                // fetch request) ride the log only to reach
                // the outbox; the chain lives in chain.state, the MLS ratchet
                // in the group, the mesh in transport.state and a file
                // transfer on its dedicated queue, none rebuilt from the log,
                // so apply/replay is a deliberate no-op (MembershipProposed
                // left this group: its RECORD is log state, see its arm)
            }
        }
        // G7 in-order chain bookkeeping: our own ackable envelopes form the
        // `prev_seq` chain the receivers order on. Derived HERE (the one
        // place both live records and the open-time replay pass through), and
        // AFTER the match so the founder's own `Founded` — which sets the
        // replica this check reads — joins its chain. `MlsCommit`s are
        // excluded: they never reach a peer's engine, so a chain through one
        // would wedge every successor at the receiver.
        if env.seq > self.delivery.last_own_ackable
            && env.by == self.member()
            && !molt_core::unowed_on_the_wire(&env.body)
            && !self.keepalive_seam_skips()
        {
            self.delivery.last_own_ackable = env.seq;
        }
        // not in the dump: a replayed tail yields the exact value or 0 (unknown)
        if env.by == self.member() && crate::net::is_chain_frame(&env.body) {
            self.delivery.own_chain_seq = self.delivery.own_chain_seq.max(env.seq);
        }
    }

    #[cfg(test)]
    fn keepalive_seam_skips(&self) -> bool {
        self.delivery.keepalive_unowned && self.delivery.keepalive_busy
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn keepalive_seam_skips(&self) -> bool {
        false
    }

    /// The **sender ordinal** the legacy id formula hashes: how many messages
    /// from `from` this node has ever ingested before position `upto` —
    /// the ones still in the log, PLUS the ones compaction physically dropped
    /// ([`EngineStateDump::chat_pruned_counts`]). Without the pruned part a
    /// compacted node would restart the count and synthesize different ids
    /// than its peers for the very same message (WP4a keystone).
    fn sender_ordinal(&self, from: &str, upto: usize) -> usize {
        let live = self.chat.iter().take(upto).filter(|p| p.from == from).count();
        let pruned = self
            .chat_pruned_counts
            .get(from)
            .copied()
            .unwrap_or(0);
        live.saturating_add(usize::try_from(pruned).unwrap_or(usize::MAX))
    }

    /// Resolve a chat event's target message: **prefer the stable id**
    /// (chat bus) and fall back to the legacy position only when the event
    /// predates ids (`id == None`). An id that is present but unknown means
    /// the target is missing here — the event is ignored (never re-routed
    /// through the untrusted index; B1 adds wire-side parking).
    fn chat_target(
        &mut self,
        id: &Option<molt_core::MessageId>,
        index: u64,
    ) -> Option<&mut molt_core::ChatMessage> {
        let pos = match id {
            Some(id) => *self.chat_pos.get(id)?,
            // WP4a: once expired content has been physically dropped, a
            // position no longer identifies the message the sender meant —
            // every entry below it moved up. An id-less (pre-chat-bus) op is
            // therefore ignored on a pruned node rather than mis-addressed
            // onto an innocent surviving message.
            None if self.chat_pruned => return None,
            None => usize::try_from(index).ok()?,
        };
        self.chat.get_mut(pos)
    }

    /// The recovery books as the disk may hold them: a merge whose ratchet
    /// is not queued yet is inverted, so no proof lands ahead of it (C.10).
    #[allow(clippy::type_complexity)]
    fn durable_recovery_books(
        &self,
    ) -> (
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
        std::collections::BTreeMap<(String, String), bool>,
        std::collections::BTreeSet<String>,
        std::collections::BTreeMap<String, crate::OwedRekeys>,
        std::collections::VecDeque<(String, String)>,
    ) {
        let r = &self.recovery;
        let mut b = (
            r.unfinished.clone(),
            r.rekey_ahead.clone(),
            r.rekey_ahead_for.clone(),
            r.rekey_provisional.clone(),
            r.owed.clone(),
            r.rekeyed_anchors.clone(),
        );
        let mut view = crate::net::recovery::SeatBooks {
            unfinished: &mut b.0,
            ahead: &mut b.1,
            ahead_for: &mut b.2,
            provisional: &mut b.3,
            owed: &mut b.4,
            proofs: &mut b.5,
        };
        // newest first: each step inverts onto what came after it
        for (step, _) in r.merge_steps.values().flat_map(|s| s.iter().rev()).filter(|(_, durable)| !durable) {
            view.invert(step);
        }
        b
    }

    /// Serialize the actor's workspace state — the snapshot payload.
    pub(crate) fn dump(&self) -> EngineStateDump {
        let books = self.durable_recovery_books();
        let replica = self.replica.clone().unwrap_or_default();
        EngineStateDump {
            name: replica.name,
            member: replica.member,
            rule_m: replica.rule_m,
            roster: replica.roster,
            identities: replica.identities,
            agenda: replica.agenda,
            features: replica.features,
            republic_id: replica.republic_id,
            founded_ts: replica.founded_ts,
            chat: self.chat.clone(),
            reaction_seqs: self.reaction_seqs.clone(),
            applied: self
                .applied
                .iter()
                .filter(|(_, log)| !log.is_empty())
                .map(|(s, log)| {
                    (
                        s.as_str().to_string(),
                        log.iter().map(|(_, v)| v.clone()).collect(),
                    )
                })
                .collect(),
            applied_ids: self
                .applied
                .iter()
                .filter(|(_, log)| !log.is_empty())
                .map(|(s, log)| {
                    (
                        s.as_str().to_string(),
                        log.iter().map(|(id, _)| *id).collect(),
                    )
                })
                .collect(),
            proposals: self
                .proposals
                .iter()
                .map(|(id, p)| (*id, p.clone()))
                .collect(),
            next_proposal_id: self.next_id,
            chat_pruned: self.chat_pruned,
            chat_pruned_counts: self.chat_pruned_counts.clone(),
            // the vote collection the covered `Approved` frames built: a
            // snapshot that dropped it lost every open vote at each clean
            // close (field report v0.0.11)
            votes: self
                .chain
                .pending_sigs
                .iter()
                .flat_map(|(id, p)| {
                    p.sigs.iter().map(move |a| molt_core::DumpedVote {
                        id: *id,
                        height: p.height,
                        member: a.member.clone(),
                        sig: a.sig.clone(),
                    })
                })
                .collect(),
            vote_relays: self.chain.pending_sigs.iter()
                .filter(|(_, p)| !p.relayed_by.is_empty())
                .map(|(id, p)| (*id, p.relayed_by.clone()))
                .collect(),
            own_approvals: self.chain.own_approvals.keys().copied().collect(),
            own_approval_digests: self.chain.own_approvals.iter().filter_map(|(id, d)| Some((*id, d.clone()?))).collect(),
            held_memberships: self.chain.proposal_changes.iter()
                .filter(|(id, c)| matches!(c, molt_core::ChainChange::Membership { .. }) && self.standing_unsigned(**id))
                .chain(&self.chain.held_cuts)
                .map(|(id, c)| (*id, c.clone()))
                .collect(),
            held_branches: self.chain.disk_wait.branches.clone(),
            heal_loops: self.chain.heal_loops.clone(),
            retired_proposals: self.retired.iter().copied().collect(),
            anchor_first_seats: {
                let mut v: Vec<(String, String)> = self.recovery.anchor_first_seats.iter().cloned().collect();
                v.sort();
                v
            },
            minted_tickets: self.recovery.attempts.minted.iter().cloned().collect(),
            spent_attempts: self.recovery.attempts.spent.iter().cloned().collect(),
            answered_attempts: self.recovery.attempts.answered.iter().cloned().collect(),
            restore_cards: self
                .recovery
                .restore_cards
                .iter()
                .map(|(id, (seat, consent))| (*id, seat.clone(), consent.clone()))
                .collect(),
            refused_restores: self.recovery.refused_restores.clone(),
            restore_unfinished: books.0.iter().cloned().collect(),
            rekey_ahead: books.1.iter().cloned().collect(),
            rekey_ahead_for: books.2.iter().map(|((m, a), h)| (m.clone(), a.clone(), *h)).collect(),
            rekey_provisional: books.3.iter().cloned().collect(),
            restore_interrupted: self.recovery.interrupted.iter().map(|(m, a)| (m.clone(), a.clone())).collect(),
            seal_first_seats: {
                let mut v: Vec<(String, String)> = self.recovery.seal_first_seats.iter().cloned().collect();
                v.sort();
                v
            },
            anchor_repushes: self.recovery.repushes.iter().map(|((m, a), (n, _))| (m.clone(), a.clone(), *n)).collect(),
            intents: self.lock_dumped_intents(),
            parked_withdrawals: {
                let mut v: Vec<(u64, String, u64)> =
                    self.chain.pending_withdrawals.iter().map(|(id, (by, ts))| (*id, by.clone(), *ts)).collect();
                v.sort();
                v
            },
            waiting_votes: self.waiting_votes(),
            parked_stances: self.parked_stances(),
            sealed_restores: self.chain.sealed_restores.iter().cloned().collect(),
            rekeyed_anchors: books.5.iter().cloned().collect(),
            rekeyed_before_join: self.recovery.rekeyed_before_join.clone().into_iter().collect(),
            restore_owed: books
                .4
                .iter()
                .map(|(m, o)| (m.clone(), o.count, o.anchors.iter().cloned().collect(), o.tainted))
                .collect(),
            merge_steps: self.recovery.merge_steps.values().flatten().filter(|(_, d)| *d).map(|(s, _)| s.clone()).collect(),
            sealed_runs: self.dump_sealed_runs(),
            last_own_ackable: self.delivery.last_own_ackable,
            board_marks: self.board_marks.clone(),
            own_mark_n: self.own_mark_n,
            marks_live: self.marks_live,
            block_ts: {
                let base = self.chain.blocks.first().map_or(0, |b| b.height);
                self.chain.block_ts.iter().filter(|(h, _)| **h >= base).map(|(h, at)| (*h, *at)).collect()
            },
            file_series: self.own_series(),
            proposed_at: self.wake.proposed_at.iter().filter(|(id, _)| self.proposals.contains_key(id)).map(|(id, at)| (*id, *at)).collect(),
        }
    }

    /// The stamps of this seat's own shares, as the replay reads them: it asks
    /// anew for any other.
    fn own_series(&self) -> Vec<(molt_core::MessageId, u64)> {
        if self.files.series.is_empty() {
            return Vec::new();
        }
        let (me, files) = (self.member(), self.files_state());
        let own = |id: &molt_core::MessageId| {
            self.chat_by_id(id).is_ok_and(|(_, m)| m.from == me && m.file.is_some()) || files.get(id).is_some_and(|f| f.identity().by == me)
        };
        let mut out: Vec<_> = self.files.series.iter().filter(|(id, _)| own(id)).map(|(id, at)| (*id, *at)).collect();
        out.sort_unstable();
        out
    }

    /// A snapshot of the current state at the last recorded seq.
    pub(crate) fn snapshot_now(&self) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            version: molt_core::STORAGE_VERSION,
            at_seq: self.next_seq.saturating_sub(1),
            state: self.dump(),
            chain_height: self.chain.head.as_ref().map(|h| h.height),
        }
    }

    /// Load a snapshot dump back into the actor (the open path; the log
    /// tail is then replayed through [`State::apply`]).
    pub(crate) fn restore_dump(&mut self, dump: EngineStateDump) {
        // sticky: a workspace that once pruned can never trust chat positions
        // again (WP4a). Restoring an older, un-pruned snapshot must not clear
        // it either — hence `|=`.
        self.chat_pruned |= dump.chat_pruned;
        for (from, n) in &dump.chat_pruned_counts {
            let slot = self.chat_pruned_counts.entry(from.clone()).or_insert(0);
            *slot = (*slot).max(*n);
        }
        self.replica = Some(ReplicaState {
            name: dump.name,
            member: dump.member,
            roster: dump.roster,
            rule_m: dump.rule_m,
            identities: dump.identities,
            agenda: dump.agenda,
            features: dump.features,
            republic_id: dump.republic_id,
            founded_ts: dump.founded_ts,
        });
        self.chat = dump.chat;
        self.reaction_seqs = dump.reaction_seqs;
        // P4, the second ingest choke point: a LEGACY snapshot (written by
        // pre-chat-bus code) may still carry nil-id messages and unresolved
        // numeric quotes — synthesize/resolve exactly like apply's Chat arm,
        // over the same per-sender ordinals (the count of earlier messages
        // from the same sender — what apply saw at insertion), so
        // snapshot+tail equals full replay. (Snapshots written after B1
        // already carry the synthesized ids and pass through untouched. One
        // inherent legacy edge: a pre-chat-bus snapshot of an
        // already-deleted legacy message hashes the wiped body, so such a
        // tombstone's id can differ from the full-replay id — bounded to
        // unaddressable legacy tombstones. `from` survives deletion, so
        // tombstones still count toward later ordinals, exactly as at
        // apply time.)
        for i in 0..self.chat.len() {
            if self.chat.get(i).is_some_and(|m| m.id.is_nil()) {
                let ordinal = self
                    .chat
                    .get(i)
                    .map(|m| m.from.clone())
                    .map(|from| self.sender_ordinal(&from, i));
                let id = self
                    .chat
                    .get(i)
                    .zip(ordinal)
                    .map(|(m, o)| legacy_message_id(o, &m.from, m.ts, &m.body));
                if let (Some(m), Some(id)) = (self.chat.get_mut(i), id) {
                    m.id = id;
                }
            }
            // (WP4a: a pruned node never resolves a position again — see the
            // same guard in `apply`'s Chat arm.)
            let unresolved_quote = self
                .chat
                .get(i)
                .filter(|_| !self.chat_pruned)
                .filter(|m| m.quote_id.is_none())
                .and_then(|m| m.quote);
            if let Some(q) = unresolved_quote {
                // apply resolved against the log BEFORE this message, so
                // only a backward reference (j < i) resolves here too
                let qid = usize::try_from(q)
                    .ok()
                    .filter(|&j| j < i)
                    .and_then(|j| self.chat.get(j))
                    .map(|m| m.id);
                if let Some(m) = self.chat.get_mut(i) {
                    m.quote_id = qid;
                }
            }
        }
        // the id→position map is derived state — rebuilt, never persisted;
        // after the synthesis above every message has a non-nil id
        self.chat_pos = self
            .chat
            .iter()
            .enumerate()
            .map(|(i, m)| (m.id, i))
            .collect();
        self.applied.clear();
        self.bump_applied_epoch();
        // the pending-patch parse cache is keyed by proposal id, and the
        // proposals below are replaced wholesale: a surviving entry would
        // judge a card against a patch it no longer carries
        self.wiki_pending.clear();
        for s in Surface::ALL {
            self.applied.insert(s, Vec::new());
        }
        for (name, log) in dump.applied {
            if let Some(s) = Surface::parse(&name) {
                // re-join the payloads with their id track (additive dump
                // field): a pre-id dump — or a short/absent id vec — yields
                // `None` (origin unknown), payloads untouched
                let ids = dump.applied_ids.get(&name).cloned().unwrap_or_default();
                let mut ids = ids.into_iter();
                self.applied.insert(
                    s,
                    log.into_iter()
                        .map(|v| (ids.next().unwrap_or(None), v))
                        .collect(),
                );
            }
        }
        self.proposals = dump.proposals.into_iter().collect();
        self.retired = dump.retired_proposals.into_iter().collect();
        // a store written before the block outranked the walk carries
        // verdicts on applied cards; an applied card carries none
        let healed = self
            .proposals
            .values_mut()
            .filter(|p| p.state == ProposalState::Applied && (p.superseded || p.superseded_kind.is_some()))
            .map(ProposalRecord::settle_applied)
            .count();
        if healed > 0 {
            tracing::warn!(healed, "applied cards carried a supersede verdict - cleared");
        }
        self.next_id = dump.next_proposal_id.max(1);
        // the votes the snapshot covers, rebuilt exactly like the replay's
        // `Approved` arm: an own signature is genuine by construction (only
        // the own decision register vouches for it), every other one waits
        // for `reverify_all_pending` after the chain adoption
        let digests = &dump.own_approval_digests;
        self.chain.own_approvals.extend(dump.own_approvals.iter().map(|id| (*id, digests.get(id).cloned())));
        for (id, change) in dump.held_memberships {
            if matches!(change, molt_core::ChainChange::Membership { .. })
                && self.proposals.get(&id).is_some_and(|p| p.state == ProposalState::Proposed)
                && digests.get(&id) == Some(&Self::approval_digest(&change))
            {
                self.chain.proposal_changes.insert(id, change);
            } else if crate::chain::CutKind::of(&change).is_some() {
                self.chain.held_cuts.insert(id, change);
            }
        }
        self.chain.disk_wait.branches = dump.held_branches;
        self.restore_heal_loops(&dump.heal_loops);
        self.recovery.anchor_first_seats.extend(dump.anchor_first_seats.iter().cloned());
        self.recovery.seal_first_seats.extend(dump.seal_first_seats.iter().cloned());
        self.recovery.unfinished.extend(dump.restore_unfinished.iter().cloned());
        self.recovery.rekey_ahead.extend(dump.rekey_ahead.iter().cloned());
        self.recovery.rekey_ahead_for.extend(dump.rekey_ahead_for.iter().map(|(m, a, h)| ((m.clone(), a.clone()), *h)));
        self.recovery.rekey_provisional.extend(dump.rekey_provisional.iter().cloned());
        self.recovery.rekeyed_anchors.extend(dump.rekeyed_anchors.iter().cloned());
        self.recovery.rekeyed_before_join.extend(dump.rekeyed_before_join.iter().cloned());
        for (m, count, anchors, tainted) in &dump.restore_owed {
            let anchors = anchors.iter().cloned().collect();
            self.recovery.owed.insert(m.clone(), crate::OwedRekeys { count: *count, anchors, tainted: *tainted });
        }
        for s in &dump.merge_steps {
            self.recovery.merge_steps.insert(s.member.clone(), vec![(s.clone(), true)]);
        }
        let flagged: Vec<String> = self.recovery.unfinished.iter().cloned().collect();
        for m in flagged {
            self.taint_unowned_flag(&m);
        }
        self.recovery.interrupted.extend(dump.restore_interrupted.iter().cloned());
        let roster = self.roster();
        self.load_sealed_runs(&dump.sealed_runs, &roster);
        self.delivery.last_own_ackable = self.delivery.last_own_ackable.max(dump.last_own_ackable);
        self.board_marks = dump.board_marks;
        self.chain.block_ts.extend(dump.block_ts);
        self.files.series.extend(dump.file_series);
        self.wake.proposed_at.extend(dump.proposed_at);
        self.own_mark_n = self.own_mark_n.max(dump.own_mark_n);
        self.marks_live |= dump.marks_live;
        for (m, a, n) in &dump.anchor_repushes {
            self.recovery.repushes.insert((m.clone(), a.clone()), (*n, 0));
        }
        self.chain.sealed_restores.extend(dump.sealed_restores.iter().cloned());
        // C.10: a returned card's change is re-served by nobody
        for (id, change) in &dump.sealed_restores {
            if self.proposals.get(id).is_some_and(|p| p.state == ProposalState::Proposed) {
                self.chain.proposal_changes.insert(*id, change.clone());
            }
        }
        for (id, by, ts) in dump.parked_withdrawals.iter().take(crate::proposals::PARKED_DECLINE_IDS_MAX) {
            self.chain.pending_withdrawals.insert(*id, (by.clone(), *ts));
        }
        self.restore_parked_stances(dump.parked_stances);
        self.chain.waiting_from_disk = dump.waiting_votes.into_iter().map(|v| (v, false)).collect();
        for (id, seat, consent) in &dump.restore_cards {
            self.recovery.restore_cards.insert(*id, (seat.clone(), consent.clone()));
        }
        self.recovery.refused_restores.extend(dump.refused_restores.iter().cloned());
        self.recovery.attempts.minted = dump
            .minted_tickets
            .iter()
            .rev()
            .take(crate::chain::MINTED_TICKETS)
            .rev()
            .cloned()
            .collect();
        let newest = |ids: &[String]| ids.iter().rev().take(crate::chain::SPENT_ATTEMPTS).rev().cloned().collect();
        self.recovery.attempts.spent = newest(&dump.spent_attempts);
        self.recovery.attempts.answered = newest(&dump.answered_attempts);
        self.lock_restore_intents(&dump.intents);
        let me = self.member();
        for v in dump.votes {
            let mine = v.member == me && self.chain.own_approvals.contains_key(&v.id);
            if mine && self.chain.adoption_pending {
                self.note_replay_held(v.id, v.height);
            }
            let via = dump.vote_relays.get(&v.id).and_then(|m| m.get(&v.member)).unwrap_or(&v.member);
            self.collect_sig_via(via, v.id, v.height, &v.member, &v.sig, mine);
            // an unproven one waits for `reverify_all_pending`
            if mine && self.approves(v.id) {
                if let Some(p) = self.chain.pending_sigs.get_mut(&v.id) {
                    p.verified.insert(v.member.clone());
                }
            }
        }
    }

    /// Drop all workspace state (close path). The next open starts clean.
    pub(crate) fn reset_workspace_state(&mut self) {
        // the workspace scope advances: outstanding recovery recv loops and
        // mesh-extension tasks of the OLD workspace die at this boundary
        // (their commands carry the old scope) — a mere mesh rebuild within
        // one workspace deliberately does not pass through here
        self.net_scope += 1;
        self.recovery.tickets.clear();
        // F1: the link's ticket dies here, and the link is a bearer secret
        if self.session.notice.starts_with("recovery-link:") || self.session.notice.starts_with(SHARE_FAILED) {
            self.session.notice.clear();
        }
        if let Some(s) = &mut self.ui_state {
            s.toast.clear();
        }
        self.recovery.mesh_window.clear();
        self.recovery.mesh_extension_at.clear();
        self.presence.poke_at.clear();
        self.wake.reset_workspace();
        self.check.reset_workspace();
        self.board_draft.clear();
        self.board_marks.clear();
        self.own_mark_n = 0;
        self.marks_live = false;
        self.wiki_draft.clear();
        // the accept windows belong to the OLD workspace's senders — leaking
        // them would dedup-drop the NEXT workspace's fresh envelopes
        self.delivery.accepted.clear();
        self.delivery.marks_served.clear();
        self.delivery.accepted_dirty = false;
        self.delivery.reset_unsaved = false;
        self.delivery.accepted_saved_at = 0;
        self.delivery.mls_persisted_at = 0;
        self.delivery.ack_due.clear();
        #[cfg(test)]
        {
            self.delivery.logged = None;
        }
        self.delivery.storage_behind = false;
        self.delivery.ack_wait = None;
        self.delivery.unstored_commits.clear();
        self.delivery.last_own_ackable = 0;
        self.delivery.own_chain_seq = 0;
        self.delivery.own_marks.clear();
        self.delivery.inbound.clear();
        self.delivery.probed.clear();
        self.delivery.behind.clear();
        self.delivery.gap_asked.clear();
        self.delivery.resend_held = None;
        self.delivery.ack_floors = molt_net::group_runtime::AckFloors::default();
        self.delivery.dups.clear();
        self.delivery.seen_high.clear();
        self.delivery.chain_high.clear();
        self.delivery.chain_advertised.clear();
        // send-failure presence pins belong to the OLD workspace's mesh —
        // dropping them stops a same-named member showing offline in the next
        self.delivery.unreachable.clear();
        self.delivery.link_down.clear();
        self.delivery.send_stuck.clear();
        // …as does the transport-kind affordance flag (§10.7/§6.5)
        self.session.transport = String::new();
        // …and the read cursors, which belong to the OLD workspace (B2)
        self.read_cursors.clear();
        self.forgotten_threads.clear();
        self.delivery.mls_persisted_moves = None;
        self.delivery.evicted = false;
        self.delivery.restored_elsewhere = false;
        self.delivery.anchor_final.clear();
        self.delivery.stop_held_at = 0;
        self.delivery.link_coordinator.clear();
        self.delivery.link_coordinator_unsaved = false;
        self.delivery.locked_out_noted = false;
        self.final_reached.borrow_mut().take();
        self.final_below.borrow_mut().take();
        self.final_loaded.set(false);
        self.final_unsaved.set(false);
        self.recovery.held_approvals.clear();
        self.recovery.held_seals.clear();
        self.recovery.overrides.clear();
        self.recovery.override_tickets.clear();
        // a runtime-derived Degraded belongs to the mesh that just ended —
        // it resets with its backing maps (a Down verdict is the open/config
        // path's and stays until the next resolve)
        if matches!(self.session.net_health, molt_core::NetHealth::Degraded { .. }) {
            self.session.net_health = molt_core::NetHealth::Ok;
        }
        self.replica = None;
        self.identity_sk = None;
        self.vault_seed = None;
        self.vault_rx = crate::vault::receipts::ReceiptRuntime::default();
        self.ext = Default::default();
        self.ext_bots = Default::default();
        self.dao = Default::default();
        self.dip = Default::default();
        // consents and a waiting init name the OLD workspace; the daemon height is the node's
        self.purse.consent.clear();
        self.purse.run = crate::wallet_run::RunRt::default();
        self.purse.seat = crate::wallet_seat::SeatRt::default();
        // the scanner only reads: aborting drops nothing in flight
        self.purse.scan.reset();
        self.cancel_wallet_init();
        self.transport_kind = None;
        self.nostr = None;
        // the recovery inboxes are INBOUND-only (they subscribe and read), so
        // aborting is safe — there is no outbound frame in flight to drop,
        // which is the one case the delivery guarantee forbids aborting
        for task in self.recovery.inboxes.drain(..) {
            task.abort();
        }
        // owed to the workspace being left; its outbox re-offers the commit
        for task in self.recovery.rekey_deliveries.drain(..).filter_map(|d| d.task) {
            task.abort();
        }
        // on disk; the next open of that workspace re-sends them
        self.recovery.rekey_welcomes.clear();
        self.recovery.owed_wait_since = None;
        self.recovery.owed_held_since.clear();
        if let Some(task) = self.recovery.seat_inbox.take() {
            task.abort();
        }
        // …and so are the relay-plane file fetches (FP3): private inbound
        // subscriptions; their landing write runs inside spawn_blocking,
        // which an abort never interrupts mid-file
        for fetch in self.files.fetches.drain(..) {
            fetch.abort();
        }
        // the group runtime's OUTBOX is DRAINED, not aborted: a frame between
        // seal and relay-OK would otherwise vanish silently. The drain awaits,
        // and the actor never awaits — so it rides a spawned task, the same
        // pattern every other off-actor teardown uses.
        if let Some(group) = self.group_net.take() {
            tokio::spawn(async move { group.handle.shutdown().await });
        }
        self.group_mls_parked = None;
        self.chain.blocks.clear();
        self.chain.fresh_memo.take();
        self.chain.block_ts.clear();
        self.chain.head = None;
        self.chain.adoption_pending = false;
        self.chain.replay_held_at.clear();
        self.set_checkpoint_blob(None);
        self.chain.served_blobs.clear();
        self.chain.blob_parts = Default::default();
        self.chain.applied.clear();
        self.chain.consulate = Default::default();
        self.consulate_keys = Default::default();
        self.chain.diplomacy = Default::default();
        // vault S5: the old workspace's base and its fetch
        self.set_vault_base(None);
        if let Some(h) = self.files.vault_base.fetch.take() {
            h.abort();
        }
        self.files.vault_base = crate::net::vault_base::VaultBasePlane::default();
        self.chain.pending_sigs.clear();
        self.chain.own_approvals.clear();
        self.chain.lock = crate::chain::LockRuntime::default();
        self.chain.served_at.clear();
        self.chain.tombstones_served.clear();
        self.chain.governance_claim.clear();
        self.chain.heard_since.clear();
        self.chain.governance_broadcast = None;
        self.chain.refused_at.clear();
        // the chain PROJECTIONS too (review E5): a chainless workspace opened
        // next has nothing to refold them from, so they bled across
        self.chain.applied_sigs.clear();
        self.chain.anchors.clear();
        self.chain.member_relays.clear();
        self.chain.split_noted.clear();
        self.delivery.last_group_ack = None;
        self.delivery.ack_lost = false;
        self.chain.pending_declines.clear();
        self.chain.early_approvals.clear();
        self.chain.pending_withdrawals.clear();
        self.files.series.clear();
        self.files.pending.clear();
        self.files.serving.clear();
        self.files.announced.clear();
        self.files.wants_heard.clear();
        self.files.mirror = molt_core::MirrorState::default();
        self.files.mirror_decl_sent = 0;
        self.files.mirror_status_sent = 0;
        self.files.mirror_status_due = false;
        self.files.mirror_status_last.clear();
        self.files.mirror_who_answered = 0;
        self.files.mirror_who_asked = false;
        self.files.mirror_decl_due = false;
        self.files.caps_at.clear();
        self.files.caps_forgotten.clear();
        self.seat_reports.clear();
        self.files.mirror_caps_ask_at = 0;
        self.files.mirror_caps_backoff = 0;
        for (_, fetch) in self.files.mirror_fetches.drain() {
            fetch.abort();
        }
        self.files.mirror_pending.clear();
        self.files.piece_wants.clear();
        self.files.mirror_planned_at = 0;
        self.files.mirror_orphans.clear();
        self.files.mirror_quota_noted = false;
        self.files.mirror_progress.clear();
        self.files.mirror_pages.clear();
        self.files.mirror_failed.clear();
        self.chain.proposal_changes.clear();
        self.chain.held_cuts.clear();
        self.chain.cut_waiting.clear();
        self.chain.cut_refusals.clear();
        self.chain.cut_refused_sent.clear();
        self.chain.cut_differs_sent.clear();
        self.chain.cut_tried_at = None;
        self.chain.cut_switched.clear();
        self.chain.sealed_restores.clear();
        self.files.base_fetch_logged = None;
        self.chain.pending_blocks.clear();
        self.clear_fork_candidates();
        self.chain.lost_final_since = 0;
        self.chain.wait_asked_at = 0;
        self.chain.catchup_from = None;
        self.chain.catchup_since = 0;
        self.chain.catchup_unheld = 0;
        self.chain.fork_decisions = 0;
        self.chain.last_fork = None;
        self.chain.resent_at.clear();
        self.chain.refusals.clear();
        self.chain.heal_loops.clear();
        self.chain.final_refused = Default::default();
        self.chain.final_claims.clear();
        self.chain.disk_wait = Default::default();
        self.chain.unsaved = false;
        self.chain.branch = Default::default();
        self.chain.last_save_retry = None;
        self.chain.final_kept.clear();
        self.chain.peer_on_branch.clear();
        self.chain.peer_on_branch_floor.clear();
        self.chain.pending_from.clear();
        self.chain.log_gate.clear();
        self.chain.round_marks.clear();
        self.chain.request_seq.clear();
        self.chain.heal_since = 0;
        self.chain.peer_heights.clear();
        self.chain.height_claims = Default::default();
        self.chain.peer_head_at.clear();
        self.chain.peer_head_n.clear();
        self.chain.head_reports = 0;
        self.chain.catchup_mark = 0;
        self.chain.peer_claim_seq.clear();
        self.chain.applied_at.clear();
        self.chain.feedback_emitted_at = 0;
        self.session.catchup = molt_core::CatchUp::default();
        self.chain.candidates_since = 0;
        self.chain.heal_escalated = false;
        self.chain.heal_next_at = 0;
        self.chain.heal_backoff = 0;
        self.chain.beacon_at = 0;
        self.chain.stated_head = None;
        self.chain.head_report_since = 0;
        self.chain.answered_last = 0;
        self.chain.answer_due = 0;
        self.recovery.repushes.clear();
        self.recovery.seal_first_seats.clear();
        self.recovery.opened_at = 0;
        self.recovery.reopened = None;
        self.recovery.frame_heard.clear();
        self.chain.repush_check_at = 0;
        self.chain.ready_at.clear();
        self.chain.turn_wait = None;
        self.chain.waiting_from_disk.clear();
        self.chain.parked_approvals.clear();
        self.chain.future_approvals.clear();
        self.recovery.pending.clear();
        for (_, attempt) in self.recovery.anchor_first.drain() {
            attempt.abort();
        }
        self.recovery.spent_tickets.clear();
        self.recovery.anchor_first_seats.clear();
        self.recovery.unfinished.clear();
        self.recovery.rekey_ahead.clear();
        self.recovery.rekey_ahead_for.clear();
        self.recovery.rekey_provisional.clear();
        self.recovery.rekeyed_anchors.clear();
        self.recovery.rekeyed_before_join.clear();
        self.recovery.owed.clear();
        self.recovery.merge_steps.clear();
        self.recovery.interrupted.clear();
        self.recovery.swept.clear();
        self.recovery.relinkable.clear();
        self.recovery.relink_spent.clear();
        self.recovery.last_rekey = None;
        self.recovery.rekeys_lost.clear();
        self.recovery.held_rekeys.clear();
        self.recovery.sealed_reports.clear();
        self.recovery.printed.clear();
        self.recovery.rekey_waits.clear();
        self.recovery.spoke_since_proof.clear();
        self.recovery.run_started.clear();
        self.recovery.rejoiner_caps.clear();
        self.recovery.restore_cards.clear();
        self.recovery.refused_restores.clear();
        self.recovery.withdrawn.clear();
        self.recovery.links.clear();
        self.recovery.attempts = crate::chain::AttemptBook::default();
        self.chat.clear();
        self.chat_pos.clear();
        self.reaction_seqs.clear();
        // the compaction state belongs to the workspace we are leaving:
        // carrying `chat_pruned` over would make the NEXT workspace refuse
        // legacy index-addressed ops it can still resolve, and carrying the
        // per-sender counts over would synthesize WRONG legacy ids there
        // (the ordinal would start above zero) — cross-workspace divergence
        self.chat_pruned = false;
        self.chat_pruned_counts.clear();
        self.compacted_at = 0;
        self.compaction_task = None;
        self.parked.clear();
        self.files.share_paths.clear();
        self.files.share_stamps.clear();
        self.files.downloads.clear();
        self.files.dl_samples.clear();
        self.files.dl_cancel.clear();
        self.files.download_writers = Default::default();
        self.files.mirror_writers = Default::default();
        self.files.serve_remote.clear();
        self.files.serving_sent.clear();
        self.files.await_mirror.clear();
        self.applied.clear();
        self.bump_applied_epoch();
        self.wiki_pending.clear();
        for s in Surface::ALL {
            self.applied.insert(s, Vec::new());
        }
        self.proposals.clear();
        self.retired.clear();
        self.next_id = 1;
        self.next_seq = 1;
    }
}

/// A governance act of this seat: synced before the command answers.
fn is_vote(body: &WorkspaceEvent) -> bool {
    matches!(
        body,
        WorkspaceEvent::Proposed { .. }
            | WorkspaceEvent::Approved { .. }
            | WorkspaceEvent::Declined { .. }
            | WorkspaceEvent::Withdrawn { .. }
            | WorkspaceEvent::MembershipProposed { .. }
            | WorkspaceEvent::BranchChoiceProposed { .. }
            | WorkspaceEvent::BranchChoiceApproved { .. }
    )
}

#[cfg(test)]
mod tests {
    use molt_core::{ChatMessage, EventEnvelope, ProposalId, WorkspaceEvent};
    use serde_json::json;

    use crate::tests::plain_state;

    fn envs() -> Vec<EventEnvelope> {
        let e = |seq: u64, by: &str, body: WorkspaceEvent| EventEnvelope { prev_seq: 0,
            seq,
            ts: 100 + seq,
            by: by.to_string(),
            body,
        };
        // legacy-shaped messages (nil id, no channel): the keystones pin
        // that pre-chat-bus logs keep replaying identically, index fallback
        // included
        let msg = |from: &str, body: &str, ts: u64| {
            ChatMessage {
                id: molt_core::MessageId::NIL,
                from: from.to_string(),
                body: body.to_string(),
                ts,
                quote: None,
                quote_id: None,
                channel: molt_core::ChannelRef::Group,
                kind: molt_core::ChatKind::User,
                reactions: Default::default(),
                read_by: Default::default(),
                deleted_by: None,
                file: None,
                thread_op: None,
                operator: None,
            }
        };
        vec![
            e(
                1,
                "petra",
                WorkspaceEvent::Founded {
                    name: "Chess Club".to_string(),
                    rule_m: 2,
                    rule_n: 3,
                    member: "petra".to_string(),
                    roster: vec!["petra".to_string(), "walter".to_string()],
                    identities: Vec::new(),
                    attestations: Vec::new(),
                    republic_id: String::new(),
                    agenda: String::new(),
                    relays: Vec::new(),
                    features: None,
                },
            ),
            e(2, "petra", WorkspaceEvent::Chat(msg("petra", "gm", 102))),
            e(
                3,
                "walter",
                WorkspaceEvent::ChatReacted {
                    index: 0,
                    id: None,
                    emoji: "👍".to_string(),
                    by: "walter".to_string(),
                    op: None,
                },
            ),
            e(
                4,
                "petra",
                WorkspaceEvent::Proposed {
                    id: ProposalId(1),
                    surface: molt_core::Surface::Memory,
                    payload: json!({"op":"add_note","title":"t"}),
                },
            ),
            e(
                5,
                "petra",
                WorkspaceEvent::Approved {
                    id: ProposalId(1),
                    by: "petra".to_string(),
                    height: 0,
                    sig: String::new(),
                },
            ),
            e(
                6,
                "walter",
                WorkspaceEvent::Approved {
                    id: ProposalId(1),
                    by: "walter".to_string(),
                    height: 0,
                    sig: String::new(),
                },
            ),
            e(7, "walter", WorkspaceEvent::Applied { id: ProposalId(1) }),
            e(
                8,
                "petra",
                WorkspaceEvent::ChatDeleted {
                    index: 0,
                    id: None,
                    by: "petra".to_string(),
                },
            ),
            e(9, "petra", {
                let mut share = msg("petra", "", 109);
                share.file = Some(molt_core::FileMeta {
                    name: "charter.pdf".to_string(),
                    size: 48_000,
                    kind: "PDF".to_string(),
                    modified: 100,
                    available: true,
                    // legacy fixture: pre-transfer shares carry no checksum
                    checksum: String::new(),
                    key_b64: String::new(),
                    pieces: 0,
                    root: String::new(),
                });
                WorkspaceEvent::Chat(share)
            }),
            e(
                10,
                "petra",
                WorkspaceEvent::FileRemoved {
                    index: 1,
                    id: None,
                    by: "petra".to_string(),
                },
            ),
        ]
    }

    /// A decline is one member's voice, not a veto: in a 2-of-3 republic ONE
    /// decline leaves the threshold reachable (two other members can still
    /// approve), so the proposal stays pending; only when approval becomes
    /// impossible (declines > n − m) does it turn Rejected. A repeated
    /// decline by the same member stays one voice (at-least-once delivery).
    #[test]
    fn a_single_decline_in_two_of_three_is_not_a_veto() {
        let mut st = plain_state();
        let e = |seq: u64, by: &str, body: WorkspaceEvent| EventEnvelope { prev_seq: 0,
            seq,
            ts: 100 + seq,
            by: by.to_string(),
            body,
        };
        st.apply(&e(
            1,
            "petra",
            WorkspaceEvent::Founded {
                name: "Trio".to_string(),
                rule_m: 2,
                rule_n: 3,
                member: "petra".to_string(),
                roster: vec!["petra".to_string(), "walter".to_string(), "ida".to_string()],
                identities: Vec::new(),
                attestations: Vec::new(),
                republic_id: String::new(),
                agenda: String::new(),
                relays: Vec::new(),
                features: None,
            },
        ));
        st.apply(&e(
            2,
            "petra",
            WorkspaceEvent::Proposed {
                id: ProposalId(1),
                surface: molt_core::Surface::Organization,
                payload: json!({"op":"set_image"}),
            },
        ));
        // one decline: the threshold (2) is still reachable via petra + ida
        st.apply(&e(
            3,
            "walter",
            WorkspaceEvent::Declined {
                id: ProposalId(1),
                by: "walter".to_string(),
                hash: String::new(),
            },
        ));
        assert_eq!(
            st.dump().proposals[&1].state,
            molt_core::ProposalState::Proposed,
            "one decline in 2-of-3 must not reject"
        );
        // the same member declining again stays ONE voice
        st.apply(&e(
            4,
            "walter",
            WorkspaceEvent::Declined {
                id: ProposalId(1),
                by: "walter".to_string(),
                hash: String::new(),
            },
        ));
        assert_eq!(
            st.dump().proposals[&1].state,
            molt_core::ProposalState::Proposed,
            "a repeated decline is not a second voice"
        );
        // the second DISTINCT decline makes approval impossible → rejected
        st.apply(&e(
            5,
            "ida",
            WorkspaceEvent::Declined {
                id: ProposalId(1),
                by: "ida".to_string(),
                hash: String::new(),
            },
        ));
        let d = st.dump();
        assert_eq!(d.proposals[&1].state, molt_core::ProposalState::Rejected);
        assert_eq!(
            d.proposals[&1].declined_by, "ida",
            "the tipping decliner is the recorded one"
        );
    }

    /// The keystone: replaying the same envelope stream twice produces the
    /// same dump — `apply` reads nothing but the envelope.
    #[test]
    fn replay_is_deterministic() {
        let run = || {
            let mut st = plain_state();
            for env in envs() {
                st.apply(&env);
            }
            st.dump()
        };
        let a = run();
        let b = run();
        assert_eq!(a, b);
        assert_eq!(a.name, "Chess Club");
        assert_eq!(a.roster, vec!["petra", "walter"]);
        assert_eq!(a.chat.len(), 2);
        assert_eq!(a.chat[0].deleted_by.as_deref(), Some("petra"));
        assert!(a.chat[0].reactions.is_empty());
        let file = a.chat[1].file.as_ref().expect("share survives replay");
        assert_eq!(file.name, "charter.pdf");
        assert!(!file.available, "the removal replays too");
        assert_eq!(a.applied["memory"].len(), 1);
        assert_eq!(a.proposals[&1].approvals, 2);
        assert_eq!(a.next_proposal_id, 2);
    }

    /// A reopen from a dump keeps the own `prev_seq` chain: the next own
    /// envelope names the last own ackable seq, not 0 (a v0.1.5 receiver
    /// lifts its frontier over a hole on a 0). An older dump without the
    /// field opens with today's fallback.
    #[test]
    fn a_restored_dump_keeps_the_own_chain_for_the_next_envelope() {
        let mut st = plain_state();
        for env in &envs() {
            st.apply(env);
        }
        let last = st.delivery.last_own_ackable;
        assert!(last > 0, "the fixture has own ackable envelopes");
        let mut st2 = plain_state();
        st2.restore_dump(st.dump());
        assert_eq!(st2.delivery.last_own_ackable, last);
        let next = st2.make_env("petra".to_string(), WorkspaceEvent::chain_request(1, Vec::new()));
        assert_eq!(next.prev_seq, last);

        let mut v = serde_json::to_value(st.dump()).expect("dump serializes");
        v.as_object_mut().expect("a JSON object").remove("last_own_ackable");
        let old: molt_core::EngineStateDump = serde_json::from_value(v).expect("an older dump deserializes");
        let mut st3 = plain_state();
        st3.restore_dump(old);
        assert_eq!(st3.delivery.last_own_ackable, 0);
    }

    /// `replay(log) == replay(snapshot at k) + replay(tail)` for every k.
    #[test]
    fn snapshot_at_every_k_plus_tail_equals_full_replay() {
        let all = envs();
        let full = {
            let mut st = plain_state();
            for env in &all {
                st.apply(env);
            }
            st.dump()
        };
        for k in 0..all.len() {
            let mut st = plain_state();
            for env in &all[..k] {
                st.apply(env);
            }
            let snap = st.dump();
            let mut st2 = plain_state();
            st2.restore_dump(snap);
            for env in &all[k..] {
                st2.apply(env);
            }
            assert_eq!(st2.dump(), full, "diverged at k={k}");
        }
    }

    /// A pre-chat-bus log, committed as **JSON literals in the exact wire
    /// shape old nodes wrote** (no `id`/`channel`/`quote_id`, a numeric
    /// `quote`, index-addressed reactions/deletes) — the old-log
    /// compatibility contract, pinned forever. Never regenerate these with
    /// current code: the test proves old bytes, not current serialization.
    const LEGACY_LOG: [&str; 7] = [
        r#"{"seq":1,"ts":101,"by":"petra","body":{"type":"founded","name":"Chess Club","rule_m":2,"rule_n":3,"member":"petra","roster":["petra","walter"]}}"#,
        r#"{"seq":2,"ts":102,"by":"petra","body":{"type":"chat","from":"petra","body":"gm","ts":102}}"#,
        r#"{"seq":3,"ts":103,"by":"walter","body":{"type":"chat","from":"walter","body":"re: gm","ts":103,"quote":0}}"#,
        r#"{"seq":4,"ts":104,"by":"walter","body":{"type":"chat_reacted","index":0,"emoji":"👍","by":"walter"}}"#,
        r#"{"seq":5,"ts":105,"by":"petra","body":{"type":"chat","from":"petra","body":"","ts":105,"file":{"name":"charter.pdf","size":48000,"kind":"PDF","modified":100,"available":true}}}"#,
        r#"{"seq":6,"ts":106,"by":"petra","body":{"type":"file_removed","index":2,"by":"petra"}}"#,
        r#"{"seq":7,"ts":107,"by":"petra","body":{"type":"chat_deleted","index":0,"by":"petra"}}"#,
    ];

    /// The legacy log above plus new-style (chat-bus) events on top — the
    /// mixed history a long-lived workspace actually has.
    fn mixed_envs() -> Vec<EventEnvelope> {
        let mut all: Vec<EventEnvelope> = LEGACY_LOG
            .iter()
            .map(|s| serde_json::from_str(s).expect("legacy envelope decodes"))
            .collect();
        let new_id = molt_core::MessageId([0x42; 16]);
        let mut msg = ChatMessage::text(new_id, "walter", "new era", 108).with_channel(
            molt_core::ChannelRef::Topic {
                name: "budget".to_string(),
            },
        );
        msg.quote_id = None;
        all.push(EventEnvelope { prev_seq: 0,
            seq: 8,
            ts: 108,
            by: "walter".to_string(),
            body: WorkspaceEvent::Chat(msg),
        });
        all.push(EventEnvelope { prev_seq: 0,
            seq: 9,
            ts: 109,
            by: "petra".to_string(),
            body: WorkspaceEvent::ChatReacted {
                index: 3,
                id: Some(new_id),
                emoji: "🔥".to_string(),
                by: "petra".to_string(),
                op: None,
            },
        });
        all
    }

    /// P4: replaying a pre-chat-bus log synthesizes a **stable, non-nil id
    /// for every legacy message** (identical across replays and across the
    /// snapshot+tail path), resolves the legacy numeric quote to the right
    /// `quote_id`, and leaves `chat_pos` indexing the whole log.
    #[test]
    fn legacy_log_replay_synthesizes_stable_ids() {
        let run = || {
            let mut st = plain_state();
            for env in mixed_envs() {
                st.apply(&env);
            }
            st
        };
        // deterministic: two replays, identical dumps
        assert_eq!(run().dump(), run().dump());

        let st = run();
        assert_eq!(st.chat.len(), 4);
        for (i, m) in st.chat.iter().enumerate() {
            assert!(!m.id.is_nil(), "message {i} kept a nil id after ingest");
            assert_eq!(st.chat_pos.get(&m.id), Some(&i), "chat_pos indexes message {i}");
        }
        // the P4 formula is a cross-node contract: pin the synthesized ids as
        // literals so a formula change can never slip through silently.
        // Message 0: petra's FIRST message (sender ordinal 0, ts 102, "gm").
        assert_eq!(st.chat[0].id.to_string(), LEGACY_ID_OF_MSG_0);
        // Message 1: walter's FIRST message (sender ordinal 0 — NOT its
        // global position 1, which differs between nodes; ts 103, "re: gm").
        assert_eq!(st.chat[1].id.to_string(), LEGACY_ID_OF_MSG_1);
        // the legacy numeric quote resolved to message 0's synthesized id;
        // the legacy field itself stays readable, untouched
        assert_eq!(st.chat[1].quote_id, Some(st.chat[0].id));
        assert_eq!(st.chat[1].quote, Some(0));
        // the index-addressed legacy events replayed as before
        assert_eq!(st.chat[0].deleted_by.as_deref(), Some("petra"));
        assert!(st.chat[0].reactions.is_empty(), "delete drops reactions");
        assert!(
            !st.chat[2].file.as_ref().expect("share survives").available,
            "the legacy file removal replays"
        );
        // the new-style events landed by id
        assert_eq!(
            st.chat[3].channel,
            molt_core::ChannelRef::Topic {
                name: "budget".to_string()
            }
        );
        assert_eq!(st.chat[3].reactions["🔥"], vec!["petra".to_string()]);

        // the determinism keystone over the MIXED log: snapshot at every k
        // plus tail equals full replay — both ingest choke points synthesize
        // the same ids
        let all = mixed_envs();
        let full = run().dump();
        for k in 0..all.len() {
            let mut st = plain_state();
            for env in &all[..k] {
                st.apply(env);
            }
            let snap = st.dump();
            let mut st2 = plain_state();
            st2.restore_dump(snap);
            for env in &all[k..] {
                st2.apply(env);
            }
            assert_eq!(st2.dump(), full, "diverged at k={k}");
        }
    }

    /// **WP4a keystone (F9): a PRUNED snapshot + continued replay must not
    /// disturb what the log still means.** This is the proof the compaction
    /// design stands on (`docs_archive/chain/log_compaction.md` §A.5/F9) — it runs
    /// BEFORE any compactor code, and a red run is a design stop, not a bug to
    /// patch.
    ///
    /// The compactor cuts at the HEAD (it writes the trimmed state as the
    /// snapshot the log continues from), so the events that follow a prune are
    /// the ones still to come. Over several retention cutoffs this pins:
    /// 1. **Nothing inside the window is lost, everything past it is gone.**
    /// 2. **Surviving messages are byte-identical** to the same id on a node
    ///    that never pruned — the two legacy POSITIONAL fields may degrade to
    ///    "unresolved" (a position cannot be re-resolved once a prefix is
    ///    dropped) but never to a DIFFERENT value, which would be
    ///    mis-attribution.
    /// 3. **Ids synthesized after a prune still match the peers'.** A legacy
    ///    id hashes a per-sender ordinal; the pruned node carries the dropped
    ///    count forward, so the very next legacy message from that sender gets
    ///    the same id everywhere. This is the property that made pruning
    ///    dangerous, and the one `chat_pruned_counts` exists for.
    /// 4. **`chat_pos` stays consistent** with the shortened log.
    #[test]
    fn a_pruned_snapshot_plus_replay_keeps_every_surviving_message_identical() {
        let all = mixed_envs();
        // what still happens AFTER the compaction: an id-addressed reaction on
        // a surviving message, and a LEGACY (nil-id) message from a sender
        // whose earlier messages were pruned — its synthesized id must match
        // the never-pruned node's
        let after = |from_seq: u64| -> Vec<EventEnvelope> {
            let mut legacy = ChatMessage::text(molt_core::MessageId::NIL, "petra", "later", 200);
            legacy.id = molt_core::MessageId::NIL;
            vec![
                EventEnvelope { prev_seq: 0,
                    seq: from_seq,
                    ts: 200,
                    by: "petra".to_string(),
                    body: WorkspaceEvent::Chat(legacy),
                },
                EventEnvelope { prev_seq: 0,
                    seq: from_seq + 1,
                    ts: 201,
                    by: "petra".to_string(),
                    body: WorkspaceEvent::ChatReacted {
                        index: 0,
                        id: Some(molt_core::MessageId([0x42; 16])),
                        emoji: "🎉".to_string(),
                        by: "petra".to_string(),
                        op: Some(molt_core::ReactOp::Add),
                    },
                },
            ]
        };
        let full = {
            let mut st = plain_state();
            for env in all.iter().chain(after(10).iter()) {
                st.apply(env);
            }
            st.dump()
        };

        for cutoff in [103u64, 105, 108, 109] {
            let mut st = plain_state();
            for env in &all {
                st.apply(env);
            }
            let mut snap = st.dump();
            let dropped = snap.prune_chat_before(cutoff);
            assert!(
                snap.chat.iter().all(|m| !(m.ts != 0 && m.ts < cutoff)),
                "pruning left expired content behind (cutoff {cutoff})"
            );
            if dropped > 0 {
                assert!(snap.chat_pruned, "a prune marks the dump as pruned");
                assert_eq!(
                    snap.chat_pruned_counts.values().sum::<u64>(),
                    u64::try_from(dropped).expect("dropped count fits u64"),
                    "every dropped message is carried in the per-sender counts"
                );
            }
            let mut st2 = plain_state();
            st2.restore_dump(snap);
            for env in &after(10) {
                st2.apply(env);
            }
            let got = st2.dump();

            // 1. the window boundary held in both directions
            for f in full.chat.iter().filter(|f| f.ts == 0 || f.ts >= cutoff) {
                assert!(
                    got.chat.iter().any(|m| m.id == f.id),
                    "message {} inside the window was lost (cutoff {cutoff})",
                    f.id
                );
            }
            assert!(
                got.chat.iter().all(|m| m.ts == 0 || m.ts >= cutoff),
                "expired content came back (cutoff {cutoff})"
            );
            // 2. + 3. every message both nodes hold is identical, INCLUDING
            //    the legacy message ingested after the prune (its id proves
            //    the sender ordinal survived the compaction)
            for m in &got.chat {
                let same = full
                    .chat
                    .iter()
                    .find(|f| f.id == m.id)
                    .unwrap_or_else(|| panic!("invented message {} (cutoff {cutoff})", m.id));
                let mut normalized = m.clone();
                if m.quote.is_none() {
                    normalized.quote = same.quote;
                }
                if m.quote_id.is_none() {
                    normalized.quote_id = same.quote_id;
                }
                assert_eq!(
                    &normalized, same,
                    "message {} diverged from the never-pruned node (cutoff {cutoff})",
                    m.id
                );
            }
            assert!(
                got.chat.iter().any(|m| m.body == "later"),
                "the legacy message ingested after the prune kept the peers' id (cutoff {cutoff})"
            );
            // 4. the id→position map matches the shortened log
            for (i, m) in got.chat.iter().enumerate() {
                assert_eq!(
                    st2.chat_pos.get(&m.id),
                    Some(&i),
                    "chat_pos lost message {} (cutoff {cutoff})",
                    m.id
                );
            }
        }

        // the cross-node id contract, spelled out: a node that pruned before
        // ts 105 no longer HAS the two pinned legacy messages, and the ones it
        // keeps are untouched
        let mut st = plain_state();
        for env in &all {
            st.apply(env);
        }
        let mut snap = st.dump();
        assert_eq!(snap.prune_chat_before(105), 2, "gm + re: gm age out at 105");
        assert!(
            snap.chat.iter().all(|m| m.id.to_string() != LEGACY_ID_OF_MSG_0
                && m.id.to_string() != LEGACY_ID_OF_MSG_1),
            "the expired legacy messages are physically gone"
        );
        let mut st2 = plain_state();
        st2.restore_dump(snap);
        assert_eq!(st2.chat.len(), 2, "the share + the new-era message survive");
        assert_eq!(st2.chat[1].id, molt_core::MessageId([0x42; 16]));
    }

    /// **The compaction state must not cross the workspace boundary.** It
    /// describes ONE workspace's log: carrying `chat_pruned` into the next
    /// would refuse legacy index-addressed ops it can still resolve, and
    /// carrying the per-sender counts would start that workspace's legacy
    /// ordinals above zero — synthesizing ids no peer agrees with.
    #[test]
    fn closing_a_workspace_clears_its_compaction_state() {
        let mut st = plain_state();
        for env in &mixed_envs() {
            st.apply(env);
        }
        let mut snap = st.dump();
        assert!(snap.prune_chat_before(105) > 0, "something was dropped");
        st.restore_dump(snap);
        assert!(st.chat_pruned);
        assert!(!st.chat_pruned_counts.is_empty());

        st.reset_workspace_state();
        assert!(!st.chat_pruned, "the next workspace starts unpruned");
        assert!(st.chat_pruned_counts.is_empty(), "and with no carried ordinals");

        // proof it matters: the SAME legacy log now synthesizes the SAME ids
        // as on a node that never pruned anything
        for env in &mixed_envs() {
            st.apply(env);
        }
        assert_eq!(st.chat[0].id.to_string(), LEGACY_ID_OF_MSG_0);
        assert_eq!(st.chat[1].id.to_string(), LEGACY_ID_OF_MSG_1);
    }

    /// **A legacy INDEX-addressed op must be ignored once this node pruned.**
    /// Positions move when content is dropped, so honouring the index would
    /// react on / delete / un-share an innocent SURVIVING message — silent
    /// corruption. Dropping the op is the honest outcome (it addresses a
    /// message this node no longer has); an id-addressed op is unaffected.
    /// The same rule covers the legacy numeric `quote`, which would otherwise
    /// attribute a reply to the wrong message.
    #[test]
    fn legacy_index_addressed_ops_are_ignored_once_pruned() {
        let mut st = plain_state();
        for env in &mixed_envs() {
            st.apply(env);
        }
        let mut snap = st.dump();
        assert_eq!(snap.prune_chat_before(105), 2, "the two oldest go");
        let mut st = plain_state();
        st.restore_dump(snap);
        let survivor = st.chat[0].id;
        let before = st.chat.clone();

        // an index-addressed reaction/delete/file-removal at position 0 —
        // which USED to mean petra's "gm" and now would hit the share
        for body in [
            WorkspaceEvent::ChatReacted {
                index: 0,
                id: None,
                emoji: "👍".to_string(),
                by: "walter".to_string(),
                op: None,
            },
            WorkspaceEvent::ChatDeleted {
                index: 0,
                id: None,
                by: "walter".to_string(),
            },
            WorkspaceEvent::FileRemoved {
                index: 0,
                id: None,
                by: "walter".to_string(),
            },
        ] {
            st.apply(&EventEnvelope { prev_seq: 0,
                seq: 20,
                ts: 210,
                by: "walter".to_string(),
                body,
            });
        }
        assert_eq!(st.chat, before, "no id-less op touched a surviving message");

        // …while the SAME ops addressed by id still land
        st.apply(&EventEnvelope { prev_seq: 0,
            seq: 21,
            ts: 211,
            by: "walter".to_string(),
            body: WorkspaceEvent::ChatReacted {
                index: 999,
                id: Some(survivor),
                emoji: "👍".to_string(),
                by: "walter".to_string(),
                op: Some(molt_core::ReactOp::Add),
            },
        });
        assert_eq!(
            st.chat[0].reactions["👍"],
            vec!["walter".to_string()],
            "an id-addressed op is unaffected by pruning"
        );

        // a legacy numeric quote is no longer resolved by position
        let mut quoting = ChatMessage::text(molt_core::MessageId([0x77; 16]), "walter", "re", 212);
        quoting.quote = Some(0);
        st.apply(&EventEnvelope { prev_seq: 0,
            seq: 22,
            ts: 212,
            by: "walter".to_string(),
            body: WorkspaceEvent::Chat(quoting),
        });
        let posted = st.chat.last().expect("the quoting message landed");
        assert_eq!(
            posted.quote_id, None,
            "a positional quote stays unresolved on a pruned node instead of pointing at the wrong message"
        );
    }

    /// A dump that still carries a **nil-id (pre-chat-bus) message** must not
    /// be pruned at all: the legacy id is synthesized from the per-sender
    /// ordinal counted over the dump, so dropping a prefix before synthesis
    /// would hand this node DIFFERENT ids than its peers — silent divergence.
    /// The compactor skips such a dump instead (it materializes on the next
    /// open, and the round after prunes normally).
    #[test]
    fn a_dump_with_unsynthesized_legacy_ids_refuses_to_prune() {
        let mut dump = plain_state().dump();
        let mut legacy = ChatMessage::text(molt_core::MessageId([1u8; 16]), "petra", "old", 100);
        legacy.id = molt_core::MessageId::NIL;
        dump.chat = vec![
            legacy,
            ChatMessage::text(molt_core::MessageId([7u8; 16]), "petra", "new", 200),
        ];
        assert_eq!(dump.prune_chat_before(150), 0, "nothing is dropped");
        assert_eq!(dump.chat.len(), 2, "the dump is left exactly as it was");
        assert!(!dump.chat_pruned, "and it is not marked pruned");
    }

    /// The P4 pins for `legacy_log_replay_synthesizes_stable_ids` — the
    /// hashed ordinal is the **per-sender** one (cross-node stable), so both
    /// pins hash `le64(0)`:
    /// `sha256("molt-chat-legacy-id\0" ‖ le64(0) ‖ "petra" ‖ le64(102) ‖ "gm")[..16]`.
    const LEGACY_ID_OF_MSG_0: &str = "bbb7bc990b87cf10ecf6ed59f31e8ce2";
    /// `sha256("molt-chat-legacy-id\0" ‖ le64(0) ‖ "walter" ‖ le64(103) ‖ "re: gm")[..16]`.
    const LEGACY_ID_OF_MSG_1: &str = "a69dfac27e835b034302877efee908ea";

    /// Explicit react ops are **idempotent** (an at-least-once transport
    /// may deliver the same frame twice — the transport redelivers un-acked
    /// frames after a hard crash, the MLS path has no wire-seq cursor), while a
    /// legacy op-less event keeps its original toggle semantics on replay.
    #[test]
    fn explicit_react_ops_are_idempotent_but_legacy_toggles() {
        let mut st = plain_state();
        let id = molt_core::MessageId([9u8; 16]);
        st.apply(&EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 101,
            by: "petra".to_string(),
            body: WorkspaceEvent::Chat(ChatMessage::text(id, "petra", "hi", 101)),
        });
        let mut seq = 1u64;
        let mut react = |st: &mut crate::State, emoji: &str, op: Option<molt_core::ReactOp>| {
            seq += 1;
            st.apply(&EventEnvelope { prev_seq: 0,
                seq,
                ts: 100 + seq,
                by: "walter".to_string(),
                body: WorkspaceEvent::ChatReacted {
                    index: 0,
                    id: Some(id),
                    emoji: emoji.to_string(),
                    by: "walter".to_string(),
                    op,
                },
            });
        };

        // a duplicated Add must NOT invert the state
        react(&mut st, "👍", Some(molt_core::ReactOp::Add));
        react(&mut st, "👍", Some(molt_core::ReactOp::Add));
        assert_eq!(
            st.chat[0].reactions["👍"],
            vec!["walter".to_string()],
            "Add twice stays reacted once"
        );
        // Add of another emoji switches (one reaction per member)
        react(&mut st, "🔥", Some(molt_core::ReactOp::Add));
        assert!(!st.chat[0].reactions.contains_key("👍"), "the old emoji is gone");
        assert_eq!(st.chat[0].reactions["🔥"], vec!["walter".to_string()]);
        // a duplicated Remove must NOT re-add anything
        react(&mut st, "🔥", Some(molt_core::ReactOp::Remove));
        react(&mut st, "🔥", Some(molt_core::ReactOp::Remove));
        assert!(
            st.chat[0].reactions.is_empty(),
            "Remove twice stays removed: {:?}",
            st.chat[0].reactions
        );
        // a LEGACY op-less event still toggles: on, then off again
        react(&mut st, "🎉", None);
        assert_eq!(st.chat[0].reactions["🎉"], vec!["walter".to_string()]);
        react(&mut st, "🎉", None);
        assert!(st.chat[0].reactions.is_empty(), "the legacy toggle un-reacts");
    }

    /// A concurrent react/delete pair must **commute**: whichever order the
    /// two events arrive in, both nodes end on the identical tombstone
    /// without reactions (a reaction never lands on a tombstone).
    #[test]
    fn react_and_delete_commute_to_a_tombstone_without_reactions() {
        let id = molt_core::MessageId([0x0bu8; 16]);
        let chat = EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 101,
            by: "petra".to_string(),
            body: WorkspaceEvent::Chat(ChatMessage::text(id, "petra", "fleeting", 101)),
        };
        let react = EventEnvelope { prev_seq: 0,
            seq: 2,
            ts: 102,
            by: "walter".to_string(),
            body: WorkspaceEvent::ChatReacted {
                index: 0,
                id: Some(id),
                emoji: "👍".to_string(),
                by: "walter".to_string(),
                op: Some(molt_core::ReactOp::Add),
            },
        };
        let delete = EventEnvelope { prev_seq: 0,
            seq: 3,
            ts: 103,
            by: "petra".to_string(),
            body: WorkspaceEvent::ChatDeleted {
                index: 0,
                id: Some(id),
                by: "petra".to_string(),
            },
        };
        let run = |order: [&EventEnvelope; 3]| {
            let mut st = plain_state();
            for env in order {
                st.apply(env);
            }
            st.dump()
        };
        let react_then_delete = run([&chat, &react, &delete]);
        let delete_then_react = run([&chat, &delete, &react]);
        assert_eq!(
            react_then_delete, delete_then_react,
            "the pair must converge independent of arrival order"
        );
        assert_eq!(react_then_delete.chat[0].deleted_by.as_deref(), Some("petra"));
        assert!(
            react_then_delete.chat[0].reactions.is_empty(),
            "no reaction survives on the tombstone"
        );
    }

    /// P4 across NODES: pre-chat-bus delivery is in-order **per sender
    /// only**, so two nodes hold the same legacy messages at different
    /// global positions. The id synthesis must still agree — it hashes the
    /// per-sender ordinal, which IS identical everywhere.
    #[test]
    fn legacy_ids_are_stable_across_cross_sender_interleavings() {
        let msg = |from: &str, body: &str, ts: u64| ChatMessage {
            id: molt_core::MessageId::NIL,
            from: from.to_string(),
            body: body.to_string(),
            ts,
            quote: None,
            quote_id: None,
            channel: molt_core::ChannelRef::Group,
            kind: molt_core::ChatKind::User,
            reactions: Default::default(),
            read_by: Default::default(),
            deleted_by: None,
            file: None,
            thread_op: None,
            operator: None,
        };
        let env = |seq: u64, m: &ChatMessage| EventEnvelope { prev_seq: 0,
            seq,
            ts: m.ts,
            by: m.from.clone(),
            body: WorkspaceEvent::Chat(m.clone()),
        };
        let p1 = msg("petra", "p first", 101);
        let p2 = msg("petra", "p second", 102);
        let w1 = msg("walter", "w first", 103);
        let w2 = msg("walter", "w second", 104);
        let run = |order: [&ChatMessage; 4]| {
            let mut st = plain_state();
            for (i, m) in order.iter().enumerate() {
                st.apply(&env(u64::try_from(i).expect("tiny") + 1, m));
            }
            st.chat
                .iter()
                .map(|m| ((m.from.clone(), m.body.clone()), m.id))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        // node A interleaves the senders; node B sees petra's burst first —
        // both respect the per-sender order (p1<p2, w1<w2)
        let node_a = run([&p1, &w1, &p2, &w2]);
        let node_b = run([&p1, &p2, &w1, &w2]);
        assert_eq!(
            node_a, node_b,
            "the same legacy message must synthesize the same id on every node"
        );
        let distinct: std::collections::BTreeSet<_> = node_a.values().collect();
        assert_eq!(distinct.len(), 4, "all synthesized ids stay distinct");
    }

    /// Envelopes that no longer match the state (corrupted log) are ignored,
    /// never a panic.
    #[test]
    fn out_of_range_events_are_ignored() {
        let mut st = plain_state();
        st.apply(&EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 1,
            by: "x".to_string(),
            body: WorkspaceEvent::ChatDeleted {
                index: 99,
                id: None,
                by: "x".to_string(),
            },
        });
        st.apply(&EventEnvelope { prev_seq: 0,
            seq: 2,
            ts: 2,
            by: "x".to_string(),
            body: WorkspaceEvent::Applied { id: ProposalId(9) },
        });
        assert!(st.dump().chat.is_empty());
        assert!(st.dump().applied.is_empty());
    }
}
