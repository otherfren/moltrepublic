// SPDX-License-Identifier: GPL-3.0-or-later

//! Ingest of an accepted wire envelope: `deliver_gated` is the one match
//! over every `WorkspaceEvent` kind that crosses the wire - chat and its
//! id-addressed verbs, the governance gossip, the chain catch-up frames,
//! the relay file plane's announcements - each arm validating what the
//! link identity may claim before anything is recorded.

use super::*;
use super::delivery::early::{EarlyPlan, here};

/// How far ahead of this node's clock a peer's stamp may claim to be
/// (`FileServed` and wire chat): clock skew, not a licence to date a
/// message into a retention-proof future.
pub(crate) const WIRE_STAMP_SKEW_SECS: u64 = 900;

/// One requester is served a chain catch-up at most this often (review C3).
pub(crate) const CHAIN_SERVE_DEBOUNCE_SECS: u64 = 30;

/// Unknown read-receipt targets one `ChatRead` frame may park: a frame of
/// random ids would otherwise sweep the whole P6 parking buffer (review E6).
pub(crate) const PARKED_READS_PER_FRAME: usize = 16;


impl State {
    /// Tell the operator a peer's proposal was dropped here. Once per
    /// distinct drop: a re-served card must not re-notify on every pass.
    fn note_dropped_proposal(&mut self, from: &str, why: &str) {
        if !self.dropped_noted.insert(format!("{from}:{why}")) {
            return;
        }
        // never over a notice the operator has not seen yet
        if self.session.notice.is_empty() {
            self.session.notice = format!("proposal-dropped:{from}:{why}");
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// R12: keep a peer's accepted governance event in the OWN log, under
    /// the peer's name and at the wire stamp (`declined_at` is ts-derived
    /// and must replay to the same value). Governance gossip used to live
    /// in RAM alone, so a restart rebuilt it from whatever a catch-up
    /// re-serve happened to carry. Never re-broadcast: the outbox only
    /// wants events this node authored.
    /// Keep a peer's event in the own log at its wire stamp. It is never
    /// published, so its `prev_seq` carries the sender's wire seq instead -
    /// what orders two stances of one second on the replay.
    fn keep_peer_event(&mut self, by: MemberId, ts: u64, wire_seq: u64, body: WorkspaceEvent) {
        let mut env = self.make_env_at(by, ts, body);
        env.prev_seq = wire_seq;
        self.record(env);
    }

    /// D10: is this the DECISION LINE of the proposal its channel names?
    /// `post_decision_summary` mints the id deterministically, so every
    /// seat that tips posts the same id under its own name — the
    /// duplicate-id drop is the mechanism, not a finding. Recomputed, not
    /// trusted: a foreign id in a patch channel stays an audit trail.
    pub(crate) fn is_decision_summary(&self, msg: &molt_core::ChatMessage) -> bool {
        let molt_core::ChannelRef::Patch { id } = msg.channel else {
            return false;
        };
        let republic = self.replica.as_ref().map(|r| r.republic_id.clone()).unwrap_or_default();
        [true, false]
            .iter()
            .any(|declined| crate::chat::decision_summary_id(&republic, id.0, *declined) == msg.id)
    }

    /// Record and announce an admitted wire chat message.
    pub(super) fn land_wire_chat(&mut self, from: MemberId, msg: molt_core::ChatMessage) {
        let id = msg.id;
        let channel = msg.channel.clone();
        let body = msg.body.clone();
        let env = self.make_env(from.clone(), WorkspaceEvent::Chat(msg));
        self.record(env);
        self.emit(molt_core::Event::Chat {
            id,
            from,
            body,
            channel,
        });
        // P6 drain: refs that outran this message were parked under
        // its id — the appliers re-evaluate the P5 rules NOW,
        // against the just-landed link-authenticated message
        // (delete only from its author, file-removal only from its
        // sharer, a reaction always — `by` was forced to the link
        // at park time), through the very same record/emit path a
        // live arrival takes.
        for r in self.parked.drain(&id) {
            let (by, seq) = match &r {
                PendingRef::React { by, seq, .. } | PendingRef::Delete { by, seq }
                | PendingRef::FileRemove { by, seq } | PendingRef::Read { by, seq } => (by.clone(), *seq),
            };
            match r {
                PendingRef::React { by, emoji, op, seq } => self.wire_react(id, by, emoji, op, seq),
                PendingRef::Delete { by, seq } => self.wire_delete(id, by, seq),
                PendingRef::FileRemove { by, seq } => self.wire_file_remove(id, by, seq),
                PendingRef::Read { by, seq } => self.wire_read(id, by, seq),
            }
            self.ref_target_landed(&by, seq);
        }
    }

    /// [`Self::land_gated`], with the frame kept out of every window stored
    /// before it is logged.
    pub(super) fn deliver_gated(&mut self, from: MemberId, envelope: EventEnvelope) -> Result<Reply, MoltError> {
        self.deliver_with_range(from, envelope, None)
    }

    pub(super) fn deliver_with_range(
        &mut self,
        from: MemberId,
        envelope: EventEnvelope,
        early: Option<EarlyPlan>,
    ) -> Result<Reply, MoltError> {
        let evidence = if let (Some(plan), WorkspaceEvent::Chat(m)) = (early, &envelope.body) {
            // Use the same reserved-id check as ingest, even in a misplaced channel.
            if let Some((proposal, declined)) = self.decision_id_owner(&m.id) {
                if !matches!(self.decision_line_verdict(m, proposal, declined), super::decision_line::Verdict::Genuine) {
                    self.hold_envelope(&from, envelope, self.presence_now());
                    return Ok(Reply::Ack);
                }
            }
            Some((plan, m.id))
        } else {
            None
        };
        let mut before = self.delivery.accepted.get(&from).cloned();
        if let (Some(w), Some(hold)) = (&mut before, self.delivery.inbound.get(&from)) {
            w.pending_refs = hold.saved_refs();
        }
        self.delivery.landing.push(Some((from.clone(), before)));
        let reply = self.land_gated(from.clone(), envelope, evidence.is_some());
        // A rejection or a memory-only park must never become evidence of delivery.
        if let Some((plan, id)) = evidence {
            if self.chat_pos.contains_key(&id) {
                self.note_early(&from, plan);
            }
        }
        self.delivery.landing.pop();
        reply
    }

    /// The post-gate delivery body (the accept point + the kind match) —
    /// called for direct arrivals and for drained G7 park entries alike.
    fn land_gated(
        &mut self,
        from: MemberId,
        envelope: EventEnvelope,
        early: bool,
    ) -> Result<Reply, MoltError> {
        // Admission and ordinary drains check log capacity before taking a frame.
        // A re-key must finish the bounded old hold: that device cannot resend.
        // A relay can serve the vote again. Even a direct retry must let catch-up through.
        if let WorkspaceEvent::Declined { id, by, .. } | WorkspaceEvent::Approved { id, by, .. } = &envelope.body {
            if by == &from && !self.held_above_cap(&from) {
                if self.decline_would_shed(id.0, by) {
                    return Ok(Reply::Ack);
                }
                if let WorkspaceEvent::Approved { height, sig, .. } = &envelope.body {
                    if self.signature_would_shed(id.0, by, *height, sig) {
                        return Ok(Reply::Ack);
                    }
                }
            }
        }
        // A fresh early frame gets local evidence only. Both paths use
        // the same landing guard and the same kind-specific checks.
        self.seed_chain_high(&from);
        // A retry can recover a lost park. Count distinct targets only up to
        // the per-frame limit plus one, since the rest need another offer.
        let pending = match &envelope.body {
            WorkspaceEvent::ChatReacted { id: Some(id), emoji, .. } => {
                usize::from(!self.chat_pos.contains_key(id) && crate::chat::sanitize_emoji(emoji).is_some())
            }
            WorkspaceEvent::ChatDeleted { id: Some(id), .. } | WorkspaceEvent::FileRemoved { id: Some(id), .. } => {
                usize::from(!self.chat_pos.contains_key(id))
            }
            WorkspaceEvent::ChatRead { ids, .. } => {
                let mut missing = std::collections::BTreeSet::new();
                for id in ids {
                    if !self.chat_pos.contains_key(id) && missing.insert(id) && missing.len() > PARKED_READS_PER_FRAME {
                        break;
                    }
                }
                missing.len()
            }
            _ => 0,
        };
        let fresh = if early {
            true
        } else if !molt_core::unowed_on_the_wire(&envelope.body)
            && self.delivery.accepted.get(&from).is_some_and(|w| here(w, envelope.seq))
        {
            false
        } else if pending > 0 && self.wait_for_refs(&from, &envelope, pending) {
            true
        } else {
            self.accept_envelope(&from, envelope.seq)
        };
        #[cfg(test)]
        if self.delivery.save_mid_delivery {
            self.save_accepted_now();
        }
        self.note_frame_heard(&from, envelope.ts);
        // fresh OR duplicate, the sender is owed a (debounced) ACK: a dup
        // usually means our previous ack was lost or lags, and re-acking is
        // what stops its resend loop (§4.3). `or_insert` keeps the earliest
        // deadline of a burst — one ack answers all of it.
        let due = self.presence_now() + ACK_DEBOUNCE_SECS;
        self.delivery.ack_due.entry(from.clone()).or_insert(due);
        if !fresh {
            tracing::debug!(%from, seq = envelope.seq, "dropping an already-accepted envelope (duplicate/resend)");
            self.note_dup(&from, envelope.seq);
            return Ok(Reply::Ack);
        }
        self.note_fresh(&from);
        self.note_seen(&from, envelope.seq);
        self.note_chain_frame(&from, envelope.seq, &envelope.body);
        if super::delivery::is_chain_frame(&envelope.body) && !self.current_chain_frame(&from, envelope.seq) {
            let chain_high = self.chain_high(&from);
            tracing::debug!(%from, seq = envelope.seq, chain_high, "chain_frame=superseded");
        }
        match envelope.body {
            WorkspaceEvent::Chat(mut msg) => {
                msg.from = from.clone(); // defense in depth: the link decides
                // a wake notice never leaves its node: a peer's is speech
                if msg.kind == molt_core::ChatKind::Wake {
                    msg.kind = molt_core::ChatKind::User;
                }
                msg.quote = None; // sender-local LEGACY index — does not transfer
                                  // (`quote_id`/`channel` are global refs and stay)
                // The channel tag is a CLAIM, not a fact (display routing,
                // never a boundary — nothing engine-side trusts it): run it
                // through the same normalization a local send gets, and
                // COERCE an unnormalizable claim (empty/oversized topic
                // name) to the all-hands `Group` channel instead of
                // dropping the message — a peer's mangled tag must not
                // suppress content anyone was meant to see, and the log
                // keeps its "every stored topic name is normalized"
                // invariant.
                msg.channel = msg
                    .channel
                    .normalized()
                    .unwrap_or(molt_core::ChannelRef::Group);
                // a FRESH message carries no stances: reactions, receipts
                // and the tombstone travel as their own link-authenticated
                // events, so inside a body they can only be forged
                // attributions to other members. The stamp is the sender's
                // claim: bound it like `FileServed` (no future beyond the
                // skew window, no "unknown age" that retention never
                // reaches) — reads add the retention to it
                msg.reactions.clear();
                msg.read_by.clear();
                msg.deleted_by = None;
                // a thread verb is only one on a SYSTEM line in a TOPIC
                // (`docs_archive/chat/chat_threads_lifecycle.md` §4): elsewhere it is a
                // claim with no meaning, and stored it would still fold
                // wherever a reader skipped the kind check
                let is_topic = matches!(msg.channel, molt_core::ChannelRef::Topic { .. });
                if msg.kind != molt_core::ChatKind::System || !is_topic {
                    msg.thread_op = None;
                }
                let now = self.presence_now();
                if msg.ts == 0 || msg.ts > now.saturating_add(WIRE_STAMP_SKEW_SECS) {
                    msg.ts = now;
                }
                // P5: the wire admits each message exactly once, by stable
                // id — a nil id (pre-chat-bus sender) or an already-known
                // id (duplicate / replay / mesh-rebuild resend) is dropped
                if msg.id.is_nil() {
                    tracing::warn!(%from, "dropping a wire chat message without a stable id");
                    return Ok(Reply::Ack);
                }
                if let Some(pos) = self.chat_pos.get(&msg.id) {
                    let held_by = self.chat.get(*pos).map(|stored| stored.from.clone());
                    match held_by {
                        // documented v1 limitation ("id squatting"): whoever
                        // lands an id first keeps it — but a cross-AUTHOR
                        // collision is either a bug or an attempt to occupy
                        // a foreign id, so leave an audit trail at WARN.
                        // D10: unless it is the DECISION LINE, whose id every
                        // tipping seat mints identically by design.
                        Some(author) if author != from && !self.is_decision_summary(&msg) => tracing::warn!(
                            %from,
                            stored_author = %author,
                            id = %msg.id,
                            "dropping a wire chat message whose duplicate id belongs to another author"
                        ),
                        _ => tracing::debug!(%from, id = %msg.id, "dropping a wire chat message with a duplicate id"),
                    }
                    return Ok(Reply::Ack);
                }
                if self.chat_squats_voted_share(&msg) {
                    tracing::warn!(%from, id = %msg.id, "dropping a wire chat message that squats a voted share id");
                    return Ok(Reply::Ack);
                }
                if let Some((proposal, declined)) = self.decision_id_owner(&msg.id) {
                    match self.decision_line_verdict(&msg, proposal, declined) {
                        super::decision_line::Verdict::Genuine => {}
                        super::decision_line::Verdict::Pending => {
                            self.hold_decision_line(from, msg);
                            return Ok(Reply::Ack);
                        }
                        super::decision_line::Verdict::Forged => {
                            tracing::warn!(%from, id = %msg.id, proposal, "dropping a forged decision line");
                            return Ok(Reply::Ack);
                        }
                        super::decision_line::Verdict::OtherBranch => {
                            tracing::info!(%from, id = %msg.id, proposal, "dropping a decision line from another branch");
                            return Ok(Reply::Ack);
                        }
                    }
                }
                self.land_wire_chat(from, msg);
            }
            // chat-bus B1, the P5 receive-side matrix: the id-addressed chat
            // verbs. Defense in depth mirrors the Chat arm — the acting
            // member (`by`) is ALWAYS the authenticated link identity, the
            // target resolves by stable id only (a sender-local index never
            // transfers, same posture as the legacy quote), and the recorded
            // event writes the LOCAL position into the legacy `index` field
            // for older readers. An unknown target parks (P6) and re-applies
            // when its message lands — see the Chat arm's drain.
            WorkspaceEvent::ChatReacted { id, emoji, op, .. } => {
                let Some(id) = id else {
                    tracing::debug!(%from, "dropping a wire reaction without a message id");
                    return Ok(Reply::Ack);
                };
                // the local-send sanity check (cmd_react_chat's twin)
                let Some(emoji) = crate::chat::sanitize_emoji(&emoji) else {
                    tracing::warn!(%from, "dropping a wire reaction with a malformed emoji");
                    return Ok(Reply::Ack);
                };
                self.wire_react(id, from, emoji, op, envelope.seq);
            }
            WorkspaceEvent::ChatDeleted { id, .. } => {
                let Some(id) = id else {
                    tracing::debug!(%from, "dropping a wire delete without a message id");
                    return Ok(Reply::Ack);
                };
                self.wire_delete(id, from, envelope.seq);
            }
            WorkspaceEvent::FileRemoved { id, .. } => {
                let Some(id) = id else {
                    tracing::debug!(%from, "dropping a wire file-removal without a message id");
                    return Ok(Reply::Ack);
                };
                self.wire_file_remove(id, from, envelope.seq);
            }
            // read receipts (batched, id-only). `by` is discarded — the acting
            // member is ALWAYS the link identity, so a peer cannot forge
            // another member's receipt. Known targets record in one batched
            // event; a target that has not arrived here yet parks (P6) and
            // re-applies when its message lands — see the Chat arm's drain.
            WorkspaceEvent::ChatRead { ids, .. } => {
                let mut known: Vec<MessageId> = Vec::new();
                let mut parked = 0usize;
                for id in ids {
                    match self.chat_by_id(&id) {
                        Ok((_, msg)) => {
                            // skip a tombstone or `from`'s own message (commute
                            // with the local apply guard); the rest are receiptable
                            if msg.deleted_by.is_none() && msg.from != from && !msg.read_by.contains(&from) {
                                known.push(id);
                            }
                        }
                        Err(_) if parked < PARKED_READS_PER_FRAME => {
                            parked += 1;
                            self.parked.park(id, PendingRef::Read { by: from.clone(), seq: envelope.seq });
                        }
                        // Past the per-frame cap the resend brings the rest.
                        Err(_) => {}
                    }
                }
                if !known.is_empty() {
                    self.record_read(known, from);
                }
            }
            // §4.5: the mark is the sender's own; the body names no seat
            WorkspaceEvent::TaskMarked { task, mark, n } => self.wire_task_marked(from, task, mark, n),
            // chain governance gossip + block broadcast — only a chain-governed
            // workspace acts on it (the transport carries it; the chain decides)
            WorkspaceEvent::Proposed { id, surface, payload } if self.is_chain_governed() => {
                // Gap 26: logged at first sight only - the announce line sits
                // below, with `receive_proposed`; a duplicate reaches DEBUG
                let op = payload.get("op").and_then(serde_json::Value::as_str).unwrap_or("").to_string();
                if !crate::proposals::whole_numbers(&payload) {
                    tracing::warn!(from = %from, id = id.0, "dropping a proposal with a non-integer number");
                    return Ok(Reply::Ack);
                }
                // defense in depth: the same two gates the local propose path
                // applies — dropped, never recorded (convergence before
                // enforcement, like every wire guard). Both verdicts are
                // node-independent, so peers agree on what to drop.
                //
                // (1) a payload that cannot be framed inside the transport
                // budget could never become a publishable block; recording it
                // would only let this node approve a change that then wedges
                // the sealer's outbox
                if !crate::proposals::payload_fits_mode(surface, &payload, &self.roster(), self.lock_enabled()) {
                    tracing::warn!(from = %from, surface = ?surface, "dropping a proposal too large to publish");
                    self.note_dropped_proposal(&from, "too-large");
                    return Ok(Reply::Ack);
                }
                // a Files vote must have the shape every seat can check
                // (op, id, identity, stamp) - the approve door then
                // matches it against this seat's own share
                if surface == molt_core::Surface::Files {
                    if let Err(e) = crate::files_state::validate_files_payload(&payload) {
                        tracing::warn!(from = %from, error = %e, "dropping a malformed files proposal");
                        self.note_dropped_proposal(&from, "files");
                        return Ok(Reply::Ack);
                    }
                }
                // a board package arrives canonical (canonicalization runs
                // only at propose); an old build's Kanban op is dropped here
                if surface == molt_core::Surface::Quests {
                    if let Err(e) = self.board_wire_check(&payload) {
                        tracing::warn!(from = %from, error = %e, "dropping a malformed board proposal");
                        return Ok(Reply::Ack);
                    }
                }
                // (2) a set_image must decode as a picture (WP3); a
                // set_member_image must also be square (the wire twin of
                // the propose gate — one contract, both doors)
                if surface == molt_core::Surface::Organization
                    && payload.get("op").and_then(serde_json::Value::as_str) == Some("set_image")
                    && !crate::proposals::image_bytes(&payload)
                        .is_some_and(|b| crate::proposals::image_decodable(&b).is_ok())
                {
                    tracing::warn!(from = %from, "dropping a set_image proposal without valid, decodable bytes");
                    self.note_dropped_proposal(&from, "image");
                    return Ok(Reply::Ack);
                }
                if surface == molt_core::Surface::Organization
                    && payload.get("op").and_then(serde_json::Value::as_str)
                        == Some("set_member_image")
                    && !crate::proposals::image_bytes(&payload)
                        .is_some_and(|b| crate::proposals::member_image_ok(&b).is_ok())
                {
                    tracing::warn!(from = %from, "dropping a set_member_image proposal without valid, square bytes");
                    self.note_dropped_proposal(&from, "image");
                    return Ok(Reply::Ack);
                }
                // (3) a set_relays with no relay at all could only ever fold
                // as a no-op (the pool must never empty) — also
                // node-independent, so peers agree. The make-before-break
                // overlap rule deliberately does NOT sit here: its verdict
                // depends on this node's fold-state at ingest time, so it is
                // enforced where every holder passes deterministically — the
                // effective-pool fold itself (`fold_pool_edit`).
                if surface == molt_core::Surface::Organization
                    && payload.get("op").and_then(serde_json::Value::as_str) == Some("set_relays")
                    && payload
                        .get("value")
                        .and_then(serde_json::Value::as_str)
                        .map_or(true, |v| v.split_whitespace().next().is_none())
                {
                    tracing::warn!(from = %from, "dropping a set_relays proposal with an empty pool");
                    return Ok(Reply::Ack);
                }
                // (4) a profile op must name a SEAT. That is the part every
                // holder decides identically — and it is ALL this door can
                // decide. Authorship is not checkable here: WP2's
                // `serve_open_governance` re-serves every open card under the
                // SERVING peer's identity (`make_env(me, body)`), so a
                // legitimate re-serve and a forged claim have the same shape
                // on the wire, and `ProposalRecord.by` is a display hint by
                // design. Dropping on `payload.member != from` therefore
                // blinded exactly the catching-up holder WP2 exists for: it
                // never saw another seat's open profile card, so it could
                // never vote on it. The self-edit rule lives where the seat
                // IS known — the propose gate (`cmd_propose`); past that,
                // the threshold governs, as it does for every org change.
                if surface == molt_core::Surface::Organization
                    && crate::proposals::is_member_profile_op(&payload)
                    && !payload
                        .get("member")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|m| self.roster().iter().any(|s| s == m))
                {
                    let claimed =
                        payload.get("member").and_then(serde_json::Value::as_str).unwrap_or("");
                    tracing::warn!(from = %from, claimed = %claimed, "dropping a profile proposal for an unknown seat");
                    return Ok(Reply::Ack);
                }
                // (5) the description cap is that same one contract: a
                // length the propose gate refuses must not walk in through
                // the wire door (node-independent, like every drop here)
                if surface == molt_core::Surface::Organization
                    && payload.get("op").and_then(serde_json::Value::as_str)
                        == Some("set_member_desc")
                    && crate::proposals::member_desc_ok(
                        payload.get("value").and_then(serde_json::Value::as_str).unwrap_or(""),
                    )
                    .is_err()
                {
                    tracing::warn!(from = %from, "dropping a set_member_desc proposal over the length cap");
                    return Ok(Reply::Ack);
                }
                // (6) the vault: only a prepared republic within the bounds (E4)
                if let Some(r) = self.vault_enable_refusal(surface, &payload) {
                    tracing::warn!(from = %from, refusal = %r, "dropping a set_features proposal adding the vault");
                    return Ok(Reply::Ack);
                }
                // announce only a genuinely NEW proposal: a WP2 re-serve or
                // an id-collision refusal must not (re-)ring frontends
                let external = molt_core::wake::is_external_vote(surface, &payload);
                let fresh = self.receive_proposed(id.0, surface, payload, &from);
                if fresh {
                    tracing::info!(
                        from = %from,
                        id = id.0,
                        surface = ?surface,
                        op = %op,
                        "proposal received"
                    );
                    // wake a sleeping agent harness if this seat's vote is
                    // now awaited (debounced; no-op without a wake command)
                    if self.proposals.get(&id.0).is_some_and(|p| self.vote_withheld(p)) {
                        self.hold_vote(id.0);
                    } else if self.proposals.get(&id.0).is_some_and(|p| self.admits_by_itself(&p.payload)) {
                        // the seats sign it by themselves
                    } else if !external {
                        self.maybe_wake_pending(&from);
                    } else if self.external_vote_waits(id.0) {
                        self.wake_trigger(molt_core::wake::EXTERNAL_REASON, "");
                    }
                    let by = self.proposals.get(&id.0).map_or_else(|| from.clone(), |p| p.by.clone());
                    self.emit(molt_core::Event::Proposed { id, surface, external, by });
                    // the parked voices this card is about to make real —
                    // read BEFORE the drain empties the park, so each can be
                    // kept in the log under its own seat below
                    let parked: Vec<crate::proposals::ParkedDecline> = self
                        .chain
                        .pending_declines
                        .get(&id.0)
                        .cloned()
                        .unwrap_or_default();
                    let parked_withdraw =
                        self.chain.pending_withdrawals.get(&id.0).cloned();
                    // a retraction that outran the card stands now
                    let retracted = matches!(
                        self.register_parked_withdrawal(id.0),
                        crate::proposals::WithdrawOutcome::Withdrawn
                    );
                    if retracted {
                        self.emit(molt_core::Event::Withdrawn { id });
                    }
                    // votes that outran the card (parked declines) stand
                    // now — every drained voice speaks (D4), and a drain
                    // that tips posts the decision line too (D5)
                    let drain = self.register_parked_declines(id.0);
                    for by in drain.voices {
                        self.emit(molt_core::Event::Declined { id, by });
                    }
                    // R12: the card goes into the OWN log under the peer who
                    // proposed it (the Chat arm's pattern, gates first), and
                    // the drained park with it. Without this a foreign card
                    // lived in RAM alone and a reopen rebuilt it from the WP2
                    // re-serve — an envelope re-authored under THIS node, so
                    // every peer's proposal came back as our own. Recorded
                    // AFTER the drain (the applier drains the park too) and
                    // never re-broadcast: the outbox only wants our own.
                    if let Some(payload) = self.proposals.get(&id.0).map(|p| p.payload.clone()) {
                        self.keep_peer_event(
                            from.clone(),
                            envelope.ts,
                            envelope.seq,
                            WorkspaceEvent::Proposed { id, surface, payload },
                        );
                    }
                    for crate::proposals::ParkedDecline { member, ts, seq, hash, .. } in parked {
                        let registered = self
                            .proposals
                            .get(&id.0)
                            .is_some_and(|p| p.decliners.contains(&member));
                        if registered {
                            self.keep_peer_event(
                                member.clone(),
                                ts,
                                seq,
                                WorkspaceEvent::Declined { id, by: member, hash },
                            );
                        }
                    }
                    if let Some((who, ts)) = parked_withdraw.filter(|_| retracted) {
                        self.keep_peer_event(
                            who.clone(),
                            ts,
                            0,
                            WorkspaceEvent::Withdrawn { id, by: who },
                        );
                    }
                    if drain.rejected {
                        self.emit(molt_core::Event::Rejected { id });
                        if let Some((payload, who)) = self
                            .proposals
                            .get(&id.0)
                            .map(|p| (p.payload.clone(), p.declined_by.clone()))
                        {
                            self.post_decision_summary(id.0, &payload, Some(&who));
                        }
                    }
                    // judged once the card is in the own log: a decline
                    // must never precede it there
                    if surface == molt_core::Surface::Wallet {
                        self.after_wallet_proposed(id.0);
                        self.wallet_cosign_review();
                    }
                } else {
                    // a duplicate, or refused (the refusal logged its own reason)
                    tracing::debug!(from = %from, id = id.0, "proposal received=not_new");
                }
            }
            WorkspaceEvent::Approved { id, by, height, sig } if self.is_chain_governed() => {
                let mark = (envelope.ts, envelope.seq);
                let (before, declined) = (self.stance_mark(id.0, &by), by == from && self.stands_declined(id.0, &by));
                // Only the signature waits for a possible tip swap. The closed card takes no stance.
                let direct = by == from && !self.waits_on_applied(id.0, height);
                if direct && !self.newer_approval(id.0, &by, envelope.ts, envelope.seq) {
                    tracing::debug!(%from, id = id.0, "dropping an older approval than the stance applied");
                    return Ok(Reply::Ack);
                }
                // D2: a LINK-AUTHENTICATED approve clears the member's
                // standing decline (newest stance wins). Gated on by ==
                // from — receive_approval never verifies the signature, so
                // an ungated clear would be a forged veto-cancel.
                if direct {
                    if let Some(p) = self.proposals.get_mut(&id.0) {
                        if p.state == molt_core::ProposalState::Proposed {
                            p.decliners.retain(|d| d != &by);
                        }
                    }
                }
                // B7: the voter's own frame is its standing intent - the
                // only voice an unsigned approval (a locked height) carries
                let intent = direct
                    && self.lock_cap_on()
                    && self.plausible_wire_id(id.0)
                    && !self.retired.contains(&id.0);
                if intent {
                    self.lock_note_intent(id.0, &by);
                }
                let collected = |st: &Self| {
                    st.chain
                        .pending_sigs
                        .get(&id.0)
                        .is_some_and(|p| p.height == height && p.sigs.iter().any(|a| a.member == by && a.sig == sig))
                };
                let waiting = |st: &Self| st.waiting_signature(id.0, &by, &from, height).is_some_and(|p| p.sig == sig);
                let passed_on_again = by != from && (collected(self) || waiting(self));
                // A6: only the voter itself is told; a relayed vote is
                // not its sender's to answer for
                if self.receive_approval_via(&from, id.0, &by, height, &sig) && direct {
                    if !declined {
                        self.restore_approval_mark(id.0, &by, before);
                    }
                    self.tell_the_voter_it_was_dropped(id.0, &by, height);
                }
                if intent && sig.is_empty() {
                    self.keep_peer_event(
                        from.clone(),
                        envelope.ts,
                        envelope.seq,
                        WorkspaceEvent::Approved { id, by: by.clone(), height, sig: String::new() },
                    );
                    self.lock_drive();
                }
                // R12: a collected signature is ephemeral — keep the vote
                // in the own log so a reopen counts it again. Only what
                // actually landed (the plausibility gates above may have
                // dropped it), and never re-broadcast (`wants`).
                let landed = self
                    .chain
                    .pending_sigs
                    .get(&id.0)
                    .is_some_and(|p| p.sigs.iter().any(|a| a.member == by && a.sig == sig));
                if landed && by == from {
                    self.clear_vote_refused_by(&from, height);
                }
                if passed_on_again {
                    // nothing new to keep
                } else if landed {
                    self.keep_peer_event(
                        from.clone(),
                        envelope.ts,
                        envelope.seq,
                        WorkspaceEvent::Approved { id, by: by.clone(), height, sig: sig.clone() },
                    );
                } else if waiting(self)
                    || (by == from && !(intent && sig.is_empty()) && (declined || self.stance_stands(id.0, &by, mark)))
                {
                    // The local log keeps a waiting signature outside the envelope.
                    // A relay records no stance on behalf of the voter.
                    self.keep_peer_event(
                        from.clone(),
                        envelope.ts,
                        envelope.seq,
                        WorkspaceEvent::Approved { id, by: by.clone(), height, sig: String::new() },
                    );
                }
                self.emit(molt_core::Event::Approved {
                    id,
                    have: self.chain_approval_count(id.0),
                    need: self.threshold(),
                });
                // a pending recovery this node coordinates: report the vote
                // to the waiting rejoiner (no-op for every other proposal;
                // a sealed block consumed the pending entry already, and the
                // Welcome supersedes any report)
                self.push_recover_progress(id.0);
            }
            // a decline is a VOTE and crosses the wire like one (see
            // `crosses_wire`) — without this arm it was acked and DROPPED,
            // so a majority-declined proposal stayed pending forever on
            // every node but the decliner's own (live incident 2026-08-09,
            // defect 6). Unlike an approval it carries no signature, so the
            // link identity is the only proof of authorship (`ChatRead`
            // posture): it counts for `from`, and a body claiming another
            // member is dropped, never re-attributed.
            WorkspaceEvent::Declined { id, by, hash } if self.is_chain_governed() => {
                if by != from {
                    tracing::warn!(%from, claimed = %by, "dropping a decline claiming another member");
                    return Ok(Reply::Ack);
                }
                let outcome = self.register_decline(id.0, &from, envelope.ts, envelope.seq, &hash);
                // R12: a registered voice belongs in the own log (at the
                // WIRE stamp — `declined_at` is ts-derived and must replay
                // to the same value), and a parked one too: it is acked, and
                // a reopen must park it again. A refused one does not.
                if matches!(
                    outcome,
                    crate::proposals::DeclineOutcome::Rejected
                        | crate::proposals::DeclineOutcome::Voice
                        | crate::proposals::DeclineOutcome::Parked
                        | crate::proposals::DeclineOutcome::Restated
                ) {
                    self.keep_peer_event(
                        from.clone(),
                        envelope.ts,
                        envelope.seq,
                        WorkspaceEvent::Declined { id, by: by.clone(), hash: hash.clone() },
                    );
                }
                match outcome {
                    crate::proposals::DeclineOutcome::Rejected => {
                        self.emit(molt_core::Event::Rejected { id });
                        // D5: the WIRE tip posts the decision line too —
                        // under the deterministic summary id, so a second
                        // poster collapses in the duplicate-id drop
                        // (pre-D5 this stayed silent and a vote tipped by
                        // a received decline had no line anywhere)
                        if let Some((payload, who)) = self
                            .proposals
                            .get(&id.0)
                            .map(|p| (p.payload.clone(), p.declined_by.clone()))
                        {
                            self.post_decision_summary(id.0, &payload, Some(&who));
                        }
                    }
                    crate::proposals::DeclineOutcome::Voice => {
                        self.emit(molt_core::Event::Declined { id, by: from });
                    }
                    _ => {}
                }
            }
            // the proposer's retraction crosses like a decline: no
            // signature, so the link identity is the only proof — it must
            // BE the claimed author, and the register checks the recorded
            // proposer on top (a withdraw is proposer-only)
            WorkspaceEvent::Withdrawn { id, by } if self.is_chain_governed() => {
                if by != from {
                    tracing::warn!(%from, claimed = %by, "dropping a withdraw claiming another member");
                    return Ok(Reply::Ack);
                }
                let repeated_park = self.chain.pending_withdrawals.contains_key(&id.0);
                let outcome = self.register_withdraw(id.0, &from, envelope.ts);
                // Gap 26: the flood read as thousands of info lines a day -
                // only a first sight (a registered verdict, or a first park)
                // stays at INFO
                let first = matches!(outcome, crate::proposals::WithdrawOutcome::Withdrawn)
                    || (matches!(outcome, crate::proposals::WithdrawOutcome::Parked) && !repeated_park);
                if first {
                    tracing::info!(id = id.0, %from, ?outcome, "withdraw_received");
                } else {
                    tracing::debug!(id = id.0, %from, ?outcome, "withdraw_received");
                }
                // R12: durable like the decline above, at the wire stamp -
                // a parked one too (D1), or a reopen reopens its card
                if outcome != crate::proposals::WithdrawOutcome::Ignored {
                    self.keep_peer_event(
                        from.clone(),
                        envelope.ts,
                        envelope.seq,
                        WorkspaceEvent::Withdrawn { id, by: by.clone() },
                    );
                }
                if outcome == crate::proposals::WithdrawOutcome::Withdrawn {
                    self.emit(molt_core::Event::Withdrawn { id });
                }
            }
            WorkspaceEvent::Committed(block) if self.is_chain_governed() => {
                // D4: the block's DISPLAY stamp is the sender's, so every
                // node names the same moment for the same height
                let at = self.chain.block_ts.entry(block.height).or_insert(envelope.ts);
                *at = (*at).min(envelope.ts);
                self.receive_block_at(&from, Some(envelope.seq), block);
            }
            // A6: a peer dropped a vote of OURS - only that (a frame naming
            // another member's vote is that member's business, never ours)
            // a peer cannot sign a cut itself, and says why
            WorkspaceEvent::VoteRefused { id, voter, reason, .. } if !reason.is_empty() && voter == from => {
                self.note_cut_refusal(id.0, &from, &reason);
            }
            WorkspaceEvent::VoteRefused { id, voter, head, .. }
                if self.is_chain_governed() && voter == self.member() =>
            {
                // a replayed refusal must not raise a stale notice (L5)
                let fresh = self.chain.peer_claim_seq.get(&from).map_or(true, |last| envelope.seq > *last)
                    && self.current_chain_frame(&from, envelope.seq);
                self.note_peer_claim(&from, head, Some(envelope.seq), crate::chain::PeerClaim::Head);
                if fresh {
                    let _ = self.cmd_net_vote_refused(id, &from, head);
                }
            }
            // the sender keepalive (delivery guarantee §14): accepted, nothing more
            WorkspaceEvent::ChainRequest { from_height: u64::MAX, ref known, .. } if known.is_empty() => {}
            WorkspaceEvent::ChainRequest { from_height, known, turn, held_final, final_by_link } if self.is_chain_governed() => {
                // D1: before the fresh gate - an answer carries the current state
                let turn_asked = match turn {
                    Some(molt_core::TurnFrame::Ask { height }) => self.answer_turn_ask(&from, envelope.seq, height),
                    Some(molt_core::TurnFrame::Answer { asker, seq, height, sealing }) => {
                        if asker == self.member() {
                            self.note_turn_answer(&from, envelope.seq, seq, height, sealing, &known);
                        }
                        false
                    }
                    None => false,
                };
                // a re-delivered old request is history: no round, no serve,
                // no clear, no seat head (review H1)
                if !self.fresh_chain_request(&from, envelope.seq) {
                    tracing::debug!(%from, seq = envelope.seq, "chain_catchup=stale");
                    return Ok(Reply::Ack);
                }
                tracing::debug!(%from, from_height, known = known.len(), "chain_catchup=received");
                // D2: served either way; only a current frame states a position
                let speaks = self.current_chain_frame(&from, envelope.seq);
                // A5: the requester's own samples say where it stands
                if let Some(top) = known.iter().max_by_key(|h| h.height).filter(|_| speaks) {
                    self.note_peer_claim(&from, top.height, Some(envelope.seq), crate::chain::PeerClaim::Head);
                    self.note_seat_head(&from, top, envelope.ts);
                    // its head is a block we hold: the requester is on our branch
                    if self.holds_block(top.height, &top.hash) {
                        self.clear_divergence(&from);
                    }
                }
                if speaks {
                    self.note_final_claim(&from, held_final, final_by_link);
                }
                // R5: a requester on another branch names what it holds; serve
                // from the fork point it lets us find, not from its estimate
                let raw_from = from_height;
                // the open (from its top) and a statement (two past it) are
                // served like a request: no blob for an open at the anchor - 1
                let next = known.iter().map(|k| k.height.saturating_add(1)).max().unwrap_or(from_height);
                let asked = if from_height.saturating_add(1) >= next { next } else { from_height };
                let from_height = self.serve_from_for(asked, &known);
                // an AMPLIFIER (review C3): one frame makes every member record
                // the whole chain + blob + open cards. Nothing above the head
                // to serve, and one requester at most once per debounce
                let now = self.presence_now();
                let beyond_head = self
                    .chain.head
                    .as_ref()
                    .is_some_and(|h| from_height > h.height);
                if speaks {
                    self.note_request_round(&from, envelope.seq, &known, from_height, beyond_head);
                }
                let recently = self
                    .chain.served_at
                    .get(&from)
                    .is_some_and(|t| now.saturating_sub(*t) < CHAIN_SERVE_DEBOUNCE_SECS);
                if beyond_head || recently {
                    let reason = if beyond_head { "beyond_head" } else { "recently" };
                    tracing::debug!(%from, from_height, reason, "chain_catchup=not_served");
                    if beyond_head && !turn_asked {
                        self.answer_open_request(&from, raw_from, &known);
                    }
                } else {
                    self.chain.served_at.insert(from.clone(), now);
                    self.serve_chain_from(&from, from_height);
                }
                // gap 26: once per peer return, and again only for a peer below
                // our head whose claim moved; never from a seat still catching up
                let claim = known.iter().max_by_key(|k| k.height).cloned();
                let head_h = self.chain.head.as_ref().map_or(0, |h| h.height);
                let current = self.chain.fork_candidates.is_empty()
                    && self.chain.pending_blocks.is_empty()
                    && self.chain.catchup_from.map_or(true, |f| f > head_h);
                let due = current
                    && speaks
                    && !recently
                    && match self.chain.governance_claim.get(&from) {
                        None => claim.as_ref().map_or(true, |c| c.height <= head_h),
                        Some(last) => !beyond_head && *last != claim && claim.as_ref().is_some_and(|c| c.height < head_h),
                    };
                if due {
                    self.chain.governance_claim.insert(from.clone(), claim);
                    if !self.governance_reached(&from, now) {
                        self.serve_open_governance(&from);
                    }
                }
            }
            WorkspaceEvent::MembershipProposed {
                id,
                op,
                nostr_pk,
                member,
                identity_pk,
                relays,
                consent,
            } if self.is_chain_governed() => {
                // D3: the applier (events.rs) mints the human-facing card,
                // but it runs only via record() — the proposer's own log. A
                // RECEIVER therefore held no card, cmd_approve refused with
                // UnknownProposal, and an m>=3 recovery stalled. Re-author
                // and record (the Chat arm's pattern) so the survivor can
                // vote; `by` stays the link identity, never the body's
                // claim. The GATES run first (review 2026-08-25): recording
                // before them persisted a phantom card per frame and let one
                // `id = u64::MAX - 1` poison `next_id` on every node.
                let change = molt_core::ChainChange::Membership {
                    op,
                    member: member.clone(),
                    identity_pk: identity_pk.clone(),
                    nostr_pk: nostr_pk.clone(),
                    relays: relays.clone(),
                    consent: consent.clone(),
                };
                if !self.admits_membership_proposal(id.0, &change) {
                    return Ok(Reply::Ack);
                }
                let env = self.make_env(
                    from.clone(),
                    WorkspaceEvent::MembershipProposed {
                        id,
                        op,
                        nostr_pk: nostr_pk.clone(),
                        member: member.clone(),
                        identity_pk: identity_pk.clone(),
                        relays: relays.clone(),
                        consent: consent.clone(),
                    },
                );
                self.record(env);
                self.receive_membership_proposal(
                    id.0,
                    op,
                    &member,
                    &identity_pk,
                    nostr_pk,
                    relays,
                    consent,
                );
            }
            // WP4b: a peer proposed a compaction cut — recompute the state
            // hash from OUR chain and auto-co-sign only on a match
            // (verify-before-sign; correctness attestation, not a product
            // decision, so no human round-trip)
            WorkspaceEvent::CheckpointProposed { id, upto, state_hash, folded }
                if self.is_chain_governed() =>
            {
                self.note_peer_claim(&from, upto, Some(envelope.seq), crate::chain::PeerClaim::Holds);
                self.receive_checkpoint_proposal_from(&from, id.0, upto, &state_hash, folded);
            }
            // WP4b: a pruned peer served its blob ahead of the anchor —
            // stash it; the adopt happens hard-verified once the anchor
            // block (and its suffix) arrive as Committed frames
            WorkspaceEvent::CheckpointServed { blob } if self.is_chain_governed() => {
                self.receive_checkpoint_blob(&from, blob);
            }
            WorkspaceEvent::CheckpointServedPart { blob_hash, index, total, data }
                if self.is_chain_governed() =>
            {
                if let Some(blob) = self.chain.blob_parts.accept(&from, &blob_hash, index, total, &data) {
                    self.receive_checkpoint_blob(&from, blob);
                }
            }
            // B7 (`docs_archive/chain/chain_lock_design.md` §7): the sealing lock;
            // the ballot's leader of a Prepare/Accept is the link sender
            WorkspaceEvent::LockPrepare { height, base, round } => {
                self.lock_on_prepare(&from, height, base, round);
            }
            WorkspaceEvent::LockPromise { height, base, round, leader, accepted } => {
                self.lock_on_promise(&from, height, base, round, leader, accepted);
            }
            WorkspaceEvent::LockAccept { height, base, round, digest, need, id, change, forced, evidence } => {
                self.lock_on_accept(&from, height, base, round, digest, need, id.0, change, forced, evidence);
            }
            WorkspaceEvent::LockAccepted { height, base, round, leader, digest, sig } => {
                self.lock_on_accepted(&from, height, base, round, leader, &digest, &sig);
            }
            WorkspaceEvent::LockNack { height, base, round, leader, promised, head } => {
                self.lock_on_nack(&from, height, base, round, leader, promised, (head, envelope.seq));
            }
            WorkspaceEvent::LockAmnesiaAsk { nonce } => self.lock_on_amnesia_ask(&from, nonce),
            WorkspaceEvent::LockAmnesiaReply { to, nonce, touched, round } => {
                self.lock_on_amnesia_reply(&from, &to, nonce, touched, round);
            }
            WorkspaceEvent::BranchChoiceProposed { id, change } => self.receive_branch_card(&from, id.0, change),
            WorkspaceEvent::BranchChoiceApproved { id, by, sig } => self.receive_branch_sig(id.0, &by, &sig),
            // dynamic mesh membership ❸: a relayed mesh announce — authenticate
            // the ANNOUNCER by MLS decryption (the event author is only the
            // relay) and extend this node's own mesh toward it. A nonce'd
            // announce was the retired self-heal rotate-relay broadcast: the
            // field stays parsed (additive-only rule — old logs carry it) but
            // the announce is IGNORED; every current writer mints nonce-less,
            // single-hop announces (recovery relay, bootstrap).
            WorkspaceEvent::MeshAnnounced { ct, nonce } if self.is_chain_governed() => {
                if nonce.is_none() {
                    let me = self.member();
                    if let Ok(raw) = hex::decode(&ct) {
                        if let Some((announcer, plain)) =
                            self.net.as_ref().and_then(|n| n.decrypt_group_message(&raw))
                        {
                            if announcer != me && self.roster().contains(&announcer) {
                                if let Ok(a) =
                                    serde_json::from_slice::<molt_net::mesh::MeshAnnounce>(&plain)
                                {
                                    self.spawn_mesh_extension(announcer, &a);
                                }
                            }
                        }
                    }
                }
            }
            // a member wants a shared file's bytes: authenticate the
            // REQUESTER by MLS decryption (like a mesh announce), and only
            // the SHARER acts — everyone else in the group decrypts the
            // broadcast and drops it silently. The bytes then flow over the
            // advertised dedicated queue, never through this log.
            // RELAY file plane (`file_transfer_nostr.md`): a member asks
            // the sharer to publish a share's chunk series (lazy), and the
            // sharer's announcement names the series' publish stamp. Both
            // ride the encrypted group log — the link is the authenticator.
            WorkspaceEvent::FileWanted { id } if self.nostr.is_some() => {
                if self.want_heard(&from, id, false) {
                    self.serve_file_wanted(id);
                }
            }
            WorkspaceEvent::FileServed { id, at } if self.nostr.is_some() => {
                // trust gates (review 2026-08-10): only the SHARER's own
                // announcement counts — any member could otherwise poison
                // the group's stamp cache with one frame; a far-future
                // stamp names an h-window that holds nothing (forever);
                // and a redelivered OLD announcement must not regress a
                // newer stamp (at-least-once delivery)
                let from_sharer = self.served_stamp_trusted(&id, &from);
                let plausible = at <= crate::now_secs().saturating_add(WIRE_STAMP_SKEW_SECS);
                let newer = self.files.series.get(&id).map_or(true, |old| at > *old);
                if from_sharer && plausible && newer {
                    self.files.series.insert(id, at);
                    if let Some((target, dest)) = self.files.pending.remove(&id) {
                        tracing::info!(%id, at, %from, "download served");
                        self.spawn_nostr_fetch(id, at, target, dest);
                    }
                    // the mirror worker waited for exactly this stamp
                    if self.files.mirror_pending.remove(&id).is_some() {
                        self.start_mirror(id, at);
                    }
                } else if !from_sharer {
                    tracing::warn!(%from, %id, "dropping a FileServed not from the sharer");
                }
            }
            WorkspaceEvent::FileRequested { ct } => {
                let me = self.member();
                if let Ok(raw) = hex::decode(&ct) {
                    if let Some((requester, plain)) =
                        self.net.as_ref().and_then(|n| n.decrypt_group_message(&raw))
                    {
                        if requester != me && self.roster().contains(&requester) {
                            if let Ok(req) =
                                serde_json::from_slice::<molt_net::transfer::FetchRequest>(&plain)
                            {
                                self.answer_file_request(req);
                            }
                        }
                    }
                }
            }
            other => {
                tracing::debug!(%from, kind = ?std::mem::discriminant(&other), "event over the wire not acted on here");
            }
        }
        Ok(Reply::Ack)
    }
}
