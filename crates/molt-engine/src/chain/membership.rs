// SPDX-License-Identifier: GPL-3.0-or-later

//! **Membership blocks — the recovery re-admission**: proposing and
//! registering a `Membership` change, the consent-verified auto-approval
//! (`recovery_auto_approval.md`), the coordinator's seat-proof ladder
//! (`verify_and_propose_restore`) and its progress reports toward the
//! waiting rejoiner, the chain-wide anchor replay register, and the MLS
//! re-key + Welcome once a `Restored` block committed — the mesh arm
//! ([`State::coordinator_rekey`]) and the Nostr arm
//! ([`State::coordinator_rekey_nostr`]). Seats are fixed at founding:
//! `Joined` stays a reserved variant the verifier refuses.

use super::*;

/// The coordinator's snapshot of a pending re-admission vote
/// (`recovery_auto_approval.md` §4) — what [`State::recover_progress_for`]
/// reports toward the waiting rejoiner's checklist.
#[derive(Debug, Clone)]
pub(crate) struct RecoverProgressReport {
    /// The returning seat.
    pub member: String,
    /// Approvals needed (m).
    pub need: u32,
    /// The full roster, in roster order.
    pub roster: Vec<String>,
    /// Members whose voice is counted (verified approvals + the consent).
    pub approved: Vec<String>,
    /// The rejoiner's NEW transport anchor (the gift-wrap address); `None`
    /// on an anchor-less (loopback) recovery.
    pub to: Option<String>,
    /// The run it reports to (`recover_attempt_id`).
    pub attempt: String,
    /// The block sealed: nothing can be withdrawn now.
    pub sealed: bool,
}

/// F1 (v0.1.1): a node signs or seals a `Restored` card only this long
/// after it first saw it, so a withdrawal right behind the card wins.
pub(crate) const RESTORE_SETTLE_SECS: u64 = 5;

/// The group's rejoin notification - the one thing members see. Since B3
/// every rejoin comes through a survivor-minted link.
fn rejoin_note(member: &str) -> String {
    format!("🔑 {member} rejoined the republic after recovery")
}

/// A recovery in flight on the coordinator: the returning member's fresh MLS
/// KeyPackage + reply-queue handover, kept (in `RecoveryState::pending`,
/// keyed by the returning seat) until its `Restored` block commits — then
/// the coordinator re-keys the group (`restore_member`) and sends the
/// Welcome back to `reply`.
#[derive(Debug, Clone)]
pub(crate) struct PendingRecovery {
    /// The returning member's fresh MLS KeyPackage, hex.
    pub key_package: String,
    /// The reply queue the Welcome goes back to (mesh arm).
    pub reply: String,
    /// The card this request proposed: only its block re-keys with it.
    pub card: ChainChange,
    /// The link's ticket: a withdrawn card gives it back.
    pub ticket: String,
    /// C.2/C.7: the height its block sealed at while the re-key waits.
    pub sealed: Option<u64>,
    /// C.2: deferred since (a hold or a restart): the re-key waits until
    /// the chain is level with the peers heard since then.
    pub held_since: Option<u64>,
    /// The run's own start stamp (0 = an older rejoiner).
    pub started: u64,
}

/// C.7: a restore this coordinator sealed whose device has not spoken at
/// the re-key's epoch: a newer run on the same link takes it over.
#[derive(Debug, Clone)]
pub(crate) struct Relinkable {
    /// The link's ticket, or its fingerprint after a restart.
    pub ticket: String,
    pub card: ChainChange,
    pub height: u64,
    /// The run it was sealed or re-keyed for.
    pub attempt: String,
    pub started: u64,
    /// The epoch the re-key moved the group from; `None` = no re-key ran.
    pub epoch: Option<u64>,
    /// The re-key's Welcome, owed again when its run asks again.
    pub welcome: Option<molt_core::PendingRekeyWelcome>,
    /// The request's KeyPackage while the Welcome is held: a lost re-key
    /// runs again with it. Empty once the Welcome may have left.
    pub key_package: String,
}

/// B4: an anchor-first recovery between the served anchor and the
/// rejoiner's `RecoverReady` - the verified request, replayed into
/// [`State::verify_and_propose_restore`] at Ready, and the anchor pieces
/// a `RecoverWant` re-sends. Nothing is proposed while it lives.
pub(crate) struct AnchorFirst {
    pub member: String,
    /// The run (`recover_attempt_id` of its KeyPackage).
    pub attempt: String,
    /// The run's own start stamp (0 = an older rejoiner).
    pub started: u64,
    pub identity_pk: String,
    pub key_package: String,
    pub seat_proof: String,
    /// The rejoiner's new anchor: the only sender Want/Ready count from.
    pub new_nostr_pk: String,
    pub relays: Vec<String>,
    pub consent: String,
    pub reply: String,
    /// JSON of each anchor event, in order.
    pub frames: Vec<String>,
    /// Last re-send, for the debounce.
    pub resent_at: Option<tokio::time::Instant>,
    /// The send tasks still retrying; each ends once a relay took its pieces.
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
    pub opened: tokio::time::Instant,
    /// Last frame from the rejoiner: the eviction order.
    pub touched: tokio::time::Instant,
    pub logged_at: Option<tokio::time::Instant>,
    pub counts: std::sync::Arc<RecoverSendCounts>,
    /// C.7: a newer run on the link of a sealed restore.
    pub relink: bool,
}

/// Runs remembered per ticket, spent runs and minted tickets: each a
/// bounded ring, oldest out.
const SEEN_PER_TICKET: usize = 16;
pub(crate) const SPENT_ATTEMPTS: usize = 64;
pub(crate) const MINTED_TICKETS: usize = 64;
/// Refused runs reach the disk at most this often: a frame earns no write.
pub(crate) const ANSWERED_SAVE_SECS: u64 = 60;

/// Review R1-R4: what ties a frame to one rejoin run, and which senders
/// this coordinator answers at all.
#[derive(Default)]
pub(crate) struct AttemptBook {
    /// Per ticket, the runs seen on it whose seat proof held.
    pub seen: std::collections::HashMap<String, std::collections::VecDeque<String>>,
    /// Per ticket, the unproven requests refused: a replay stays silent.
    pub unproven: std::collections::HashMap<String, std::collections::VecDeque<String>>,
    /// Runs that proposed (spent their ticket): a replay stays silent.
    /// Persisted.
    pub spent: std::collections::VecDeque<String>,
    /// Runs only refused (`link outdated`, `rejoin needs a link`): still
    /// answered past the window, at debug. Persisted.
    pub answered: std::collections::VecDeque<String>,
    /// When `answered` last went to disk.
    pub answered_saved_at: Option<u64>,
    /// Fingerprints of tickets this node minted: only their Want/Ready
    /// earn a `link outdated`. Persisted.
    pub minted: std::collections::VecDeque<String>,
}

/// Push onto a bounded ring unless present; `true` when new.
fn ring_note(ring: &mut std::collections::VecDeque<String>, item: &str, cap: usize) -> bool {
    if ring.iter().any(|x| x == item) {
        return false;
    }
    ring.push_back(item.to_string());
    while ring.len() > cap {
        ring.pop_front();
    }
    true
}

/// The shape `recover_attempt_id` produces: a frame's claimed id is
/// persisted only in it.
pub(crate) fn is_attempt_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A minted ticket's fingerprint: never the ticket itself.
pub(crate) fn ticket_print(ticket: &str) -> String {
    molt_net::invite::recover_attempt_id(&format!("ticket:{ticket}"))
}

impl AttemptBook {
    /// Remember a run on `ticket`, forgetting tickets no longer live. An
    /// unproven one takes no place among the proven.
    pub(crate) fn note_seen(
        &mut self,
        ticket: &str,
        attempt: &str,
        proven: bool,
        live: &std::collections::HashMap<String, String>,
    ) {
        let book = if proven { &mut self.seen } else { &mut self.unproven };
        book.retain(|t, _| live.contains_key(t) || t == ticket);
        ring_note(book.entry(ticket.to_string()).or_default(), attempt, SEEN_PER_TICKET);
    }

    pub(crate) fn was_unproven(&self, ticket: &str, attempt: &str) -> bool {
        self.unproven.get(ticket).is_some_and(|r| r.iter().any(|x| x == attempt))
    }

    pub(crate) fn was_seen(&self, ticket: &str, attempt: &str) -> bool {
        self.seen.get(ticket).is_some_and(|r| r.iter().any(|x| x == attempt))
    }

    /// `true` when the run is new here. Only a well-formed id is kept.
    pub(crate) fn note_spent(&mut self, attempt: &str) -> bool {
        is_attempt_id(attempt) && ring_note(&mut self.spent, attempt, SPENT_ATTEMPTS)
    }

    pub(crate) fn is_spent(&self, attempt: &str) -> bool {
        self.spent.iter().any(|x| x == attempt)
    }

    /// `true` when the run is new here. Only a well-formed id is kept.
    pub(crate) fn note_answered(&mut self, attempt: &str) -> bool {
        is_attempt_id(attempt) && ring_note(&mut self.answered, attempt, SPENT_ATTEMPTS)
    }

    pub(crate) fn is_answered(&self, attempt: &str) -> bool {
        self.answered.iter().any(|x| x == attempt)
    }

    pub(crate) fn note_minted(&mut self, ticket: &str) {
        ring_note(&mut self.minted, &ticket_print(ticket), MINTED_TICKETS);
    }

    pub(crate) fn minted(&self, ticket: &str) -> bool {
        let print = ticket_print(ticket);
        self.minted.iter().any(|x| *x == print)
    }
}

/// Pieces handed to the send tasks and pieces a relay took.
#[derive(Default)]
pub(crate) struct RecoverSendCounts {
    pub sent: std::sync::atomic::AtomicUsize,
    pub accepted: std::sync::atomic::AtomicUsize,
}

impl AnchorFirst {
    /// Stop the send tasks of a finished or dropped attempt.
    pub(crate) fn abort(self) {
        for t in self.tasks {
            t.abort();
        }
    }
}

/// The most one anchor piece may serialize to: two NIP-59 layers grow it
/// by about 16/9, which keeps a gift-wrapped part under 60 KiB.
pub(crate) const RECOVER_PART_MAX: usize = 24 * 1024;

/// What a Nostr re-key produced — everything the wire needs, keyed at the
/// stamp the commit was made with.
#[derive(Clone)]
pub(crate) struct NostrRekey {
    /// The raw MLS commit. It ships RAW inside the 445, never wrapped in an
    /// application ciphertext: a recipient needs it to REACH the new epoch.
    pub commit: Vec<u8>,
    /// The MLS Welcome that puts the returning seat back in the group.
    pub welcome: Vec<u8>,
    /// The exporter secret of the epoch this node just **left** — the one its
    /// recipients are still at.
    ///
    /// A receiver's exporter ring reaches BACKWARD only, so a commit sealed
    /// under the new epoch is opaque to exactly the members it exists to move
    /// forward (`9900f36`). The queue path has no outer layer, which is why
    /// this only bites on 445.
    pub prev_exporter: [u8; 32],
    /// The carrier stamp the commit is published, and re-published, at -
    /// one `h` window for the original and every resend. It orders nothing:
    /// a concurrent-commit race is decided by the digest alone
    /// (`molt-net/CLAUDE.md`).
    pub stamp: u64,
}

/// Re-key a Nostr republic's group: replace `member`'s leaf; `stamp` is the
/// carrier stamp the caller publishes it at.
///
/// The mesh twin is `NetRuntime::restore_member_on_group`, which reaches the
/// group through `real_crypto` — a Nostr republic has no `NetRuntime` at all,
/// its group MLS lives on `GroupNet`.
pub(crate) fn nostr_rekey(
    mls: &std::sync::Mutex<molt_net::MlsMember>,
    member: &str,
    key_package: &[u8],
    stamp: u64,
) -> Result<NostrRekey, String> {
    let mut group = mls
        .lock()
        .map_err(|_| "the group lock is poisoned".to_string())?;
    let (commit, welcome) = group
        .restore_member(member, key_package)
        .map_err(|e| e.to_string())?;
    // read AFTER the commit: the ring's newest entry is now the epoch the
    // commit was made from, which is where its recipients still are
    let prev_exporter = group.exporter_ring().first().copied().ok_or_else(|| {
        "the re-key left no previous exporter - the commit would seal opaque".to_string()
    })?;
    Ok(NostrRekey { commit, welcome, prev_exporter, stamp })
}

/// See `RecoveryState::rekey_seam`.
#[cfg(test)]
pub(crate) type RekeySeam = Box<dyn FnMut(u8, &[u8]) + Send>;

/// Pending consented restores one seat may hold: a retry or two.
const CONSENTED_PER_SEAT: usize = 3;

/// Withdrawn restores a coordinator remembers (D1).
const WITHDRAWN_KEPT: usize = 16;

/// B3 refusals: the seat was heard recently / this node sees a fork / a
/// link-less request from an older build.
pub(crate) const SEAT_STILL_ACTIVE: &str = "seat still active";
pub(crate) const CHAIN_DIVERGED: &str = "chain diverged";
pub(crate) const REJOIN_NEEDS_A_LINK: &str = "rejoin needs a link";

/// Gap 6 refusals of [`State::cmd_override_restore_hold`].
pub(crate) const NOT_A_RESTORE_CARD: &str = "not a restore card";
pub(crate) const NOT_HELD_ACTIVE: &str = "not held for seat still active";
pub(crate) const OWN_SEAT: &str = "own seat";
pub(crate) const HELD_BY_THE_LOCK: &str = "held by Strict Order Mode";
/// Gap 6: this seat holds the card and has not lifted it.
pub(crate) const OVERRIDE_FIRST: &str = "held: seat still active - override first";

/// Refused consents kept per seat.
const REFUSED_CONSENTS_PER_SEAT: usize = 64;

fn consent_is_v2(consent: &str) -> bool {
    matches!(molt_core::chain::parse_restore_consent(consent), Some(molt_core::chain::RestoreConsent::V2 { .. }))
}

/// Whether a v2 consent may still seal at `next` or later (§7e, rule 2).
fn consent_window_open(consent: &str, next: u64) -> bool {
    match molt_core::chain::parse_restore_consent(consent) {
        Some(molt_core::chain::RestoreConsent::V2 { anchor_height, .. }) => {
            next.saturating_sub(anchor_height) <= molt_core::chain::RESTORE_CONSENT_WINDOW
        }
        _ => false,
    }
}

impl State {
    /// Propose a membership change (re-admit a returning member, or add a seat)
    /// and co-sign it — the producer for `Membership` blocks (recovery step ❹).
    /// Further approvals arrive from the other members; a block seals at m-of-n.
    /// Returns the proposal id.
    #[cfg(test)]
    pub(crate) fn propose_membership(
        &mut self,
        op: MembershipOp,
        member: &str,
        identity_pk: &str,
        nostr_pk: Option<String>,
        relays: Vec<String>,
        consent: Option<String>,
    ) -> u64 {
        let cosign = self.config.self_cosign;
        self.propose_membership_with(op, member, identity_pk, nostr_pk, relays, consent, (cosign, false))
    }

    /// [`State::propose_membership`], the proposer's own co-signature and
    /// the gap-6 override its link carried chosen.
    #[allow(clippy::too_many_arguments)] // one change's fields plus the two choices
    fn propose_membership_with(
        &mut self,
        op: MembershipOp,
        member: &str,
        identity_pk: &str,
        nostr_pk: Option<String>,
        relays: Vec<String>,
        consent: Option<String>,
        (cosign, overridden): (bool, bool),
    ) -> u64 {
        let id = self.mint_proposal_id();
        let change = ChainChange::Membership {
            op,
            member: member.to_string(),
            identity_pk: identity_pk.to_string(),
            nostr_pk: nostr_pk.clone(),
            relays: relays.clone(),
            consent: consent.clone(),
        };
        // before the own record and co-signature: either may seal at once
        if overridden {
            self.recovery.overrides.insert(id, change.clone());
            tracing::info!(%id, %member, "restore_override");
        }
        self.chain.proposal_changes.insert(id, change);
        // announce the proposal over the mesh so every member registers + signs
        // the SAME change (the membership twin of a gated `Proposed`)
        let me = self.member();
        let env = self.make_env(
            me,
            WorkspaceEvent::MembershipProposed {
                id: ProposalId(id),
                op,
                member: member.to_string(),
                identity_pk: identity_pk.to_string(),
                nostr_pk: nostr_pk.clone(),
                relays,
                consent,
            },
        );
        self.record(env);
        if op == MembershipOp::Restored {
            self.note_restore_card(id, member);
        }
        if cosign {
            self.chain_sign_and_gossip_approval(id);
        }
        id
    }

    /// Register a membership proposal another member put forward, so this node
    /// signs the SAME change (its bytes) when it approves.
    #[allow(clippy::too_many_arguments)] // one gossiped change's fields, not a bag
    pub(crate) fn receive_membership_proposal(
        &mut self,
        id: u64,
        op: MembershipOp,
        member: &str,
        identity_pk: &str,
        nostr_pk: Option<String>,
        relays: Vec<String>,
        consent: Option<String>,
    ) {
        let change = ChainChange::Membership {
            op,
            member: member.to_string(),
            identity_pk: identity_pk.to_string(),
            nostr_pk,
            relays,
            consent,
        };
        if !self.admits_membership_proposal(id, &change) {
            return;
        }
        self.next_id = self.next_id.max(id.saturating_add(1));
        // a rejoiner adopts the chain before the day's gossip replays: a
        // restore already sealed settles its card instead of opening a vote,
        // and stays out of proposal_changes, where R3 would read it as a
        // re-admission still pending
        if self.restore_sealed(&change) {
            let open = match self.proposals.get_mut(&id) {
                Some(p) if p.state == ProposalState::Proposed => {
                    p.settle_applied();
                    true
                }
                _ => false,
            };
            if open {
                self.clear_waiting_votes(id);
                self.emit(Event::Applied {
                    id: ProposalId(id),
                    surface: Surface::Organization,
                });
            }
            return;
        }
        if op == MembershipOp::Restored && !self.chain.proposal_changes.contains_key(&id) {
            self.note_restore_card(id, member);
        }
        self.chain.proposal_changes.insert(id, change);
        // L2: signatures that OUTRAN this change become displayable now
        self.reverify_pending(id);
        // recovery_auto_approval.md §3: a consent this node can verify itself
        // needs no human voice — sign it now, so a recovery completes as soon
        // as m survivors are online
        self.auto_approve_restore(id);
    }

    /// The three gates a wire membership proposal must pass BEFORE anything
    /// is recorded (the ingest arm calls this first, the registration
    /// re-checks): a plausible id, the pending cap, and an id that names no
    /// different change.
    pub(crate) fn admits_membership_proposal(&self, id: u64, change: &ChainChange) -> bool {
        if !self.plausible_wire_id(id) {
            tracing::warn!(%id, "refusing a membership proposal with an implausible id");
            return false;
        }
        // D1: a withdrawn card is never reopened, not even once it aged out
        if self.retired.contains(&id) || self.proposals.get(&id).is_some_and(|p| p.withdrawn) {
            tracing::debug!(%id, "membership proposal withdrawn - dropped");
            return false;
        }
        // a change no vote could ever seal must not occupy the registry: it
        // would hold the pending cap and R3 for good (nothing sweeps it)
        if let Err(why) = self.sealable_membership(id, change) {
            // F2: a re-served card of a restore this chain sealed is spent
            // by its own block - expected on every catch-up
            if self.restore_sealed(change) {
                tracing::debug!(%id, reason = why, "membership proposal already sealed");
            } else {
                tracing::warn!(%id, reason = why, "refusing an unsealable membership proposal");
            }
            return false;
        }
        // L3: bounded PER SEAT, so one member's cards never crowd out
        // another seat's recovery
        if !self.chain.proposal_changes.contains_key(&id) && self.seat_cards_full(change) {
            tracing::warn!(%id, "refusing a membership proposal beyond the seat's pending cap");
            return false;
        }
        // SECURITY: the id is peer-chosen. `proposal_change` resolves an id
        // to `proposal_changes` first, so registering a Membership under an
        // id that already names a SURFACE proposal (or a different pending
        // change) would make honest members' later Approve of THAT proposal
        // sign these membership bytes instead — a threshold-gate bypass that
        // injects a roster member with no human ever approving a membership
        // change. Refuse any occupied id that is not this exact change.
        if !self.id_free_for(id, change) {
            tracing::warn!(%id, "refusing a membership proposal whose id names a different change");
            return false;
        }
        true
    }

    /// The seat already holds [`CONSENTED_PER_SEAT`] pending consented
    /// restores (consent-less ones are held to one by `sealable_membership`).
    fn seat_cards_full(&self, change: &ChainChange) -> bool {
        let ChainChange::Membership { member, consent: Some(_), .. } = change else {
            return false;
        };
        self.chain
            .proposal_changes
            .values()
            .filter(|c| {
                matches!(c, ChainChange::Membership { member: m, consent: Some(_), .. } if m == member)
            })
            .count()
            >= CONSENTED_PER_SEAT
    }

    /// Whether a wire membership change could ever seal: `Joined` is
    /// verifier-refused, a `Restored` must keep the anchored identity and
    /// carry a consent that verifies, and a consent-less (legacy, human-
    /// voted) card is held once per seat.
    fn sealable_membership(&self, id: u64, change: &ChainChange) -> Result<(), &'static str> {
        let ChainChange::Membership { op, member, identity_pk, consent, .. } = change else {
            return Ok(());
        };
        if *op == MembershipOp::Joined {
            return Err("joined is reserved");
        }
        if self.anchored_identity(member).as_deref() != Some(identity_pk.as_str()) {
            return Err("not the anchored identity");
        }
        match consent {
            Some(_) => {
                if let Some(why) = self.consent_never_seals(change) {
                    return Err(why);
                }
            }
            // item 6: every build that runs the lock sends a consent; a
            // consent-less card there is refused by the seats that saw it
            // withdrawn and re-accepted by its holder - a halt
            None if *op == MembershipOp::Restored && self.lock_enabled() => {
                return Err("a restore needs the seat's consent under Strict Order Mode");
            }
            None => {
                let held = self.chain.proposal_changes.iter().any(|(other, c)| {
                    *other != id
                        && matches!(c, ChainChange::Membership {
                            op: MembershipOp::Restored,
                            member: m,
                            consent: None,
                            ..
                        } if m == member)
                });
                if held && !self.restore_sealed(change) {
                    return Err("a consent-less card for this seat is pending");
                }
            }
        }
        Ok(())
    }

    /// The seat's identity key as the chain head anchors it.
    pub(crate) fn anchored_identity(&self, member: &str) -> Option<String> {
        self.chain
            .head
            .as_ref()?
            .identities
            .iter()
            .find(|i| i.member == member)
            .map(|i| i.identity_pk.clone())
    }

    /// What a rejoiner's v2 consent binds, as this node sees the chain
    /// (`recovery_auto_approval.md` §7e): head height and the seat's
    /// working anchor. `None` before a chain exists, and while any other
    /// seat has not announced the v2 capability (the rejoiner signs v1);
    /// a rank chain (gap 18) only runs v2 builds.
    pub(crate) fn consent_anchor_for(&self, member: &str) -> Option<molt_core::chain::ConsentAnchor> {
        let head = self.chain.head.as_ref()?;
        let missing = self.seats_without_consent_v2();
        if !missing.is_empty() && !self.rank_enabled() && self.rank_from().is_none() {
            tracing::info!(seat = %member, missing = %missing.join(","), "restore consent v1: seats not v2-capable");
            return None;
        }
        Some(molt_core::chain::ConsentAnchor {
            height: head.height,
            prev_anchor: self.working_nostr_pk(member),
        })
    }

    /// Roster seats whose last status did not announce
    /// [`molt_core::chain::RESTORE_CONSENT_V2_CAP`]; this node is capable.
    fn seats_without_consent_v2(&self) -> Vec<molt_core::MemberId> {
        let me = self.member();
        let cap = molt_core::chain::RESTORE_CONSENT_V2_CAP;
        let known = self.active.as_ref().map(|a| &a.prefs.seat_caps);
        self.roster()
            .into_iter()
            .filter(|m| {
                *m != me
                    && !known.and_then(|k| k.get(m)).is_some_and(|caps| caps.iter().any(|c| c == cap))
            })
            .collect()
    }

    /// The height the next block takes.
    fn next_chain_height(&self) -> u64 {
        self.chain.head.as_ref().map_or(1, |h| h.height.saturating_add(1))
    }

    /// A consented change's consent as the verifier would judge it in a
    /// block at `height` on this chain (`recovery_auto_approval.md` §7e):
    /// signature, window, and - for v2 - the seat's current working anchor.
    pub(crate) fn restore_consent_at(
        &self,
        change: &ChainChange,
        height: u64,
    ) -> Result<ConsentKind, &'static str> {
        let ChainChange::Membership { member, nostr_pk, relays, consent: Some(consent), .. } = change
        else {
            return Err("no consent");
        };
        let anchored = self.anchored_identity(member).ok_or("not an anchored seat")?;
        let kind = verify_restore_consent(
            &self.republic_id(),
            &anchored,
            height,
            member,
            nostr_pk.as_deref(),
            relays,
            consent,
        )?;
        consent_spends(change, |m| self.working_nostr_pk(m))?;
        if kind == ConsentKind::V1 && self.rank_from().is_some_and(|h| height >= h) {
            return Err("consent is v1");
        }
        Ok(kind)
    }

    /// Whether `block` seals the card of a recovery this node coordinates;
    /// a swept one (a reorg re-served it) comes back into `pending` for the
    /// re-key. Another card for the seat sealing sets the pending one aside:
    /// a v1 card is never swept and would hold the seat in flight for good.
    pub(super) fn coordinates_restore(&mut self, member: &str, block: &ChainChange) -> bool {
        if let Some(p) = self.recovery.pending.get(member).filter(|p| p.card == *block) {
            let ticket = p.ticket.clone();
            self.recovery.links.retain(|(t, _)| *t != ticket);
            return true;
        }
        self.restore_sealed_after_withdrawal(member, block);
        // C.2: a held restore's request ends with a superseding restore
        if self.recovery.pending.get(member).is_some_and(|p| p.sealed.is_some()) {
            self.recovery.pending.remove(member);
            self.recovery.held_rekeys.remove(member);
            tracing::info!(%member, "recover_request=superseded_by_restore");
        }
        if !self.recovery.swept.get(member).is_some_and(|p| p.card == *block) {
            if let Some(p) = self.recovery.pending.remove(member) {
                tracing::info!(%member, "recovery set aside: another card sealed");
                self.recovery.swept.insert(member.to_string(), p);
            }
            return false;
        }
        if let Some(p) = self.recovery.swept.remove(member) {
            if let Some(live) = self.recovery.pending.insert(member.to_string(), p) {
                self.recovery.swept.insert(member.to_string(), live);
            }
        }
        true
    }

    /// B3: why a restore of `member` must wait on this node, `None` when it
    /// may go ahead. A seat heard within the window is running somewhere,
    /// so a restore would only evict it ("heard" = an MLS-authenticated
    /// frame of its current leaf; an evicted old device sends none). A
    /// diverged coordinator would restore onto a branch the others lack; a
    /// final branch is no such branch.
    pub(crate) fn restore_gate(&self, member: &str) -> Option<&'static str> {
        let window = match self.seat_active.load(std::sync::atomic::Ordering::SeqCst) {
            u64::MAX => super::sync::SILENT_AFTER_SECS,
            secs => secs,
        };
        // §6: a seat the last branch choice left behind rejoins while alive
        let left = self.seat_left_by_choice(member);
        let active = if member == self.member() {
            !self.delivery.evicted
        } else if left {
            false
        } else {
            let seen = self.restore_heard_at(member);
            seen != molt_core::MemberInfo::NEVER && self.presence_now().saturating_sub(seen) < window
        };
        if active {
            return Some(SEAT_STILL_ACTIVE);
        }
        self.restore_unsettled(member)
    }

    pub(crate) fn restore_unsettled(&self, member: &str) -> Option<&'static str> {
        // the restored seat's own entry clears only once it is back
        let unsettled = if self.seat_left_by_choice(member) {
            self.unsettled_besides_left(member)
        } else {
            self.heal_open_besides(Some(member))
        };
        unsettled.then_some(CHAIN_DIVERGED)
    }

    /// C.10: [`Self::restore_gate`] for card `id`. A restore whose block
    /// sealed here, was displaced, and whose re-key merged here: the seat
    /// heard is the device it restores, so only a fork holds it.
    pub(crate) fn restore_gate_for(&self, id: u64, change: &ChainChange, member: &str) -> Option<&'static str> {
        match self.restore_gate(member) {
            Some(SEAT_STILL_ACTIVE)
                if self.chain.sealed_restores.iter().any(|(i, c)| *i == id && c == change)
                    && self.rekey_merged_for(member, change) =>
            {
                self.restore_unsettled(member)
            }
            why => why,
        }
    }

    /// Gap 6: [`Self::restore_gate_for`] as this seat applies it to its own
    /// signature and seal: its operator's override of card `id` lifts
    /// `seat still active` and nothing else. The lock reads the unlifted gate.
    pub(crate) fn restore_gate_here(&self, id: u64, change: &ChainChange, member: &str) -> Option<&'static str> {
        match self.restore_gate_for(id, change, member) {
            Some(SEAT_STILL_ACTIVE) if self.restore_overridden(id) => self.restore_unsettled(member),
            why => why,
        }
    }

    /// Gap 6: this seat holds card `id` for `seat still active` and has not
    /// lifted it, so no signature of it goes out for that card. Under the
    /// lock its own gates decide, as before.
    pub(crate) fn restore_sign_hold(&self, id: u64, change: &ChainChange) -> Option<&'static str> {
        let ChainChange::Membership { op: MembershipOp::Restored, member, .. } = change else {
            return None;
        };
        if *member == self.member() || self.restore_override_locked() {
            return None;
        }
        (self.restore_gate_here(id, change, member) == Some(SEAT_STILL_ACTIVE)).then_some(OVERRIDE_FIRST)
    }

    /// Gap 6: this seat's operator lifted the hold on open card `id`.
    pub(crate) fn restore_overridden(&self, id: u64) -> bool {
        self.recovery.overrides.get(&id).is_some_and(|c| self.chain.proposal_changes.get(&id) == Some(c))
            && !self.restore_override_locked()
    }

    /// Gap 6: a link minted with the override, still live.
    fn ticket_overridden(&self, ticket: &str) -> bool {
        self.recovery.override_tickets.contains(ticket)
            && self.recovery.tickets.contains_key(ticket)
            && !self.restore_override_locked()
    }

    /// Under the lock a restore is chosen by a quorum whose subjects the
    /// hold decides alike on every seat; a local lift would split that.
    pub(crate) fn restore_override_locked(&self) -> bool {
        self.lock_mode(self.next_chain_height()) == super::LockMode::Lock
    }

    /// Gap 6: the operator lifts THIS seat's `seat still active` hold on
    /// open restore card `proposal`; nothing crosses the wire.
    pub(crate) fn cmd_override_restore_hold(&mut self, proposal: ProposalId) -> Result<molt_core::Reply, molt_core::MoltError> {
        let id = proposal.0;
        let change = self.chain.proposal_changes.get(&id).cloned();
        match self.proposals.get(&id) {
            Some(p) if p.state != ProposalState::Proposed || p.withdrawn => {
                return Err(molt_core::MoltError::AlreadyTerminal(proposal, p.state));
            }
            None if change.is_none() => return Err(molt_core::MoltError::UnknownProposal(proposal)),
            _ => {}
        }
        let Some(change @ ChainChange::Membership { op: MembershipOp::Restored, .. }) = change else {
            return Err(molt_core::MoltError::Recover(NOT_A_RESTORE_CARD.to_string()));
        };
        let ChainChange::Membership { member, .. } = &change else {
            return Err(molt_core::MoltError::Recover(NOT_A_RESTORE_CARD.to_string()));
        };
        let member = member.clone();
        if member == self.member() {
            return Err(molt_core::MoltError::Recover(OWN_SEAT.to_string()));
        }
        if self.restore_override_locked() {
            return Err(molt_core::MoltError::Recover(HELD_BY_THE_LOCK.to_string()));
        }
        if self.restore_gate_for(id, &change, &member) != Some(SEAT_STILL_ACTIVE) {
            return Err(molt_core::MoltError::Recover(NOT_HELD_ACTIVE.to_string()));
        }
        if self.recovery.overrides.insert(id, change.clone()).as_ref() != Some(&change) {
            tracing::info!(%id, %member, "restore_override");
        }
        self.auto_approve_restore(id);
        self.try_commit(id);
        self.emit_session(crate::SessionScope::Full);
        Ok(molt_core::Reply::Ack)
    }

    /// The re-key of `change` merged here; for this seat's own restore,
    /// this device holds the restored anchor's key.
    fn rekey_merged_for(&self, member: &str, change: &ChainChange) -> bool {
        let ChainChange::Membership { nostr_pk, .. } = change else {
            return false;
        };
        let anchor = nostr_pk.clone().unwrap_or_default();
        if member == self.member() {
            let own = self.device_nostr_pk();
            return !anchor.is_empty() && own.as_deref() == Some(anchor.as_str());
        }
        self.rekeyed_for(member, &anchor)
    }

    /// B3, the sealer's hook: hold a `Restored` card while
    /// [`Self::restore_gate`] refuses it. The card stays open; the delivery
    /// tick retries it like any held seal. `settle` is off for a value the
    /// lock already chose: the settle ran at acceptance.
    pub(crate) fn restore_seal_held(&mut self, id: u64, change: &ChainChange, settle: bool) -> bool {
        let ChainChange::Membership { op: MembershipOp::Restored, member, .. } = change else {
            return false;
        };
        if self.lock_seam(&self.lock_seams.hold_restore_seals) {
            self.chain.seal_held.insert(id);
            return true;
        }
        let Some(why) = self.restore_gate_here(id, change, member) else {
            self.recovery.held_seals.remove(&id);
            if settle && self.restore_settling(id) {
                self.chain.seal_held.insert(id);
                return true;
            }
            return false;
        };
        if self.recovery.held_seals.insert(id) {
            tracing::warn!(%id, %member, reason = why, "restore_held");
        }
        self.chain.seal_held.insert(id);
        true
    }

    /// F1: whether `id` is still inside its settle here, counted from the
    /// first time this node judged it. Off without a real transport.
    pub(crate) fn restore_settling(&mut self, id: u64) -> bool {
        if self.nostr.is_none() {
            return false;
        }
        let now = self.presence_now();
        let open = &self.chain.proposal_changes;
        self.recovery.settle.retain(|i, _| open.contains_key(i));
        // a withdrawn card settles nothing (re-armed, it never would)
        if !open.contains_key(&id) {
            return false;
        }
        let since = *self.recovery.settle.entry(id).or_insert(now);
        // the coordinator's withdrawal may wait behind a gap in its stream
        let settle = match self.drop_seam.restore_settle.load(std::sync::atomic::Ordering::SeqCst) {
            0 => RESTORE_SETTLE_SECS,
            v => v - 1,
        };
        now.saturating_sub(since) < settle
            || self.proposals.get(&id).is_some_and(|p| self.inbound_held_from(&p.by))
    }

    /// F1, read-only: `change` is no restore, or no settle runs for it here.
    pub(crate) fn restore_settled(&self, id: u64, change: &ChainChange) -> bool {
        if !matches!(change, ChainChange::Membership { op: MembershipOp::Restored, .. }) || self.nostr.is_none() {
            return true;
        }
        let settle = match self.drop_seam.restore_settle.load(std::sync::atomic::Ordering::SeqCst) {
            0 => RESTORE_SETTLE_SECS,
            v => v - 1,
        };
        self.recovery.settle.get(&id).map_or(true, |since| self.presence_now().saturating_sub(*since) >= settle)
    }

    /// F1: retry the auto-approvals the settle held back (delivery tick).
    pub(crate) fn retry_settled_restore_approvals(&mut self) {
        let ids: Vec<u64> =
            self.recovery.settle.keys().filter(|id| self.recovery.held_approvals.contains(id)).copied().collect();
        for id in ids {
            if self.chain.proposal_changes.contains_key(&id) {
                self.auto_approve_restore(id);
            }
        }
    }

    /// B3: retry the auto-approvals a gate held back (presence tick).
    pub(crate) fn retry_held_restore_approvals(&mut self) {
        let open = &self.chain.proposal_changes;
        self.recovery.overrides.retain(|id, c| open.get(id) == Some(c));
        let held: Vec<u64> = self.recovery.held_approvals.iter().copied().collect();
        for id in held {
            if self.chain.proposal_changes.contains_key(&id) {
                self.auto_approve_restore(id);
            } else {
                self.recovery.held_approvals.remove(&id);
            }
        }
    }

    /// A re-admission of `member` is in flight (R3): one this node
    /// coordinates, or a pending consented restore that can still seal.
    /// A consent-less card does not count - any member could plant one.
    pub(crate) fn readmission_in_flight(&self, member: &str) -> bool {
        // a sealed restore waiting for its re-key yields to a new link
        if self.recovery.pending.get(member).is_some_and(|p| p.sealed.is_none()) {
            return true;
        }
        self.chain.proposal_changes.iter().any(|(id, c)| {
            let ChainChange::Membership {
                op: MembershipOp::Restored,
                member: m,
                identity_pk,
                nostr_pk,
                consent: Some(_),
                ..
            } = c
            else {
                return false;
            };
            // a withdrawn or declined card seals nowhere
            if self.proposals.get(id).is_some_and(|p| p.state != ProposalState::Proposed) {
                return false;
            }
            m == member
                && self.anchored_identity(m).as_deref() == Some(identity_pk.as_str())
                && !nostr_pk.as_deref().is_some_and(|pk| self.anchor_seen_in_chain(pk))
                && self.consent_never_seals(c).is_none()
        })
    }

    /// Why a consented change can seal at no height from the next one on
    /// (`recovery_auto_approval.md` §7e). A v2 consent anchored at or above
    /// this node's head is not yet reachable: judged at its first height,
    /// rule 3 left to the sealer (a lagging node lacks the anchor it spends).
    pub(crate) fn consent_never_seals(&self, change: &ChainChange) -> Option<&'static str> {
        let next = self.next_chain_height();
        if let ChainChange::Membership { member, nostr_pk, relays, consent: Some(c), .. } = change {
            if let Some(molt_core::chain::RestoreConsent::V2 { anchor_height, .. }) =
                molt_core::chain::parse_restore_consent(c)
            {
                if next <= anchor_height {
                    if anchor_height - next >= molt_core::chain::RESTORE_CONSENT_WINDOW {
                        return Some("consent is ahead of the chain");
                    }
                    let Some(anchored) = self.anchored_identity(member) else {
                        return Some("not an anchored seat");
                    };
                    return verify_restore_consent(
                        &self.republic_id(),
                        &anchored,
                        anchor_height.saturating_add(1),
                        member,
                        nostr_pk.as_deref(),
                        relays,
                        c,
                    )
                    .err();
                }
            }
        }
        self.restore_consent_at(change, next).err()
    }

    /// After the head moved (§7e): drop registered v2 restores that can no
    /// longer seal - spent or past their window - so they never hold the
    /// seat's pending cap; sign the ones the head just made reachable.
    pub(super) fn sweep_consented_restores(&mut self) {
        let Some(head) = self.chain.head.as_ref().map(|h| h.height) else {
            return;
        };
        self.recovery.refused_restores.retain(|(_, c)| consent_window_open(c, head.saturating_add(1)));
        let me = self.member();
        let mut dead = Vec::new();
        let mut reachable = Vec::new();
        for (id, c) in &self.chain.proposal_changes {
            let ChainChange::Membership { consent: Some(consent), .. } = c else {
                continue;
            };
            let anchor_height = match molt_core::chain::parse_restore_consent(consent) {
                Some(molt_core::chain::RestoreConsent::V2 { anchor_height, .. }) => anchor_height,
                Some(molt_core::chain::RestoreConsent::V1 { .. }) => {
                    if let Some(why @ "consent is v1") = self.consent_never_seals(c) {
                        dead.push((*id, why));
                    }
                    continue;
                }
                None => continue,
            };
            if let Some(why) = self.consent_never_seals(c) {
                dead.push((*id, why));
            } else if head >= anchor_height
                && !self.approves(*id)
                && !self.proposals.get(id).is_some_and(|p| p.decliners.contains(&me))
            {
                reachable.push(*id);
            }
        }
        for (id, why) in dead {
            tracing::info!(%id, reason = why, "consented restore can no longer seal - dropped");
            if let Some(card @ ChainChange::Membership { member, .. }) = self.chain.proposal_changes.get(&id) {
                if self.recovery.pending.get(member).is_some_and(|p| p.card == *card) {
                    let member = member.clone();
                    if let Some(p) = self.recovery.pending.remove(&member) {
                        tracing::info!(%member, "recovery set aside with its card");
                        // a spent consent may be this returner's own sealed restore
                        if matches!(why, "consent is v1" | "consent is stale") {
                            let npub = match &p.card {
                                ChainChange::Membership { nostr_pk: Some(npk), .. } => npk.clone(),
                                _ => String::new(),
                            };
                            let attempt = molt_net::invite::recover_attempt_id(&p.key_package);
                            self.refuse_recover_request(&member, &npub, format!("restore {why} - mint a new one"), &attempt);
                        }
                        self.recovery.swept.insert(member, p);
                    }
                }
            }
            self.forget_vote(id);
            self.chain.own_approvals.remove(&id);
        }
        for id in reachable {
            self.auto_approve_restore(id);
        }
    }

    /// An open restore card's v2 consent, kept with the card: a later
    /// withdrawal or decline names the card only.
    pub(crate) fn note_restore_consent(&mut self, id: u64, member: &str, consent: &str) {
        let proposals = &self.proposals;
        self.recovery
            .restore_cards
            .retain(|i, _| proposals.get(i).is_some_and(|p| p.state == ProposalState::Proposed));
        if consent_is_v2(consent) && proposals.get(&id).is_some_and(|p| p.state == ProposalState::Proposed) {
            self.recovery.restore_cards.insert(id, (member.to_string(), consent.to_string()));
        }
    }

    /// Card `id` was withdrawn or declined: its consent is never signed
    /// automatically again, on this card or another. An open twin loses the
    /// approval this seat gave it.
    pub(crate) fn refuse_restore_consent(&mut self, id: u64) {
        let known = self.recovery.restore_cards.remove(&id).or_else(|| match self.chain.proposal_changes.get(&id) {
            Some(ChainChange::Membership { member, consent: Some(c), .. }) if consent_is_v2(c) => {
                Some((member.clone(), c.clone()))
            }
            _ => None,
        });
        let Some((member, consent)) = known else {
            return;
        };
        let me = self.member();
        let twins: Vec<u64> = self
            .chain
            .proposal_changes
            .iter()
            .filter(|(i, c)| {
                **i != id && matches!(c, ChainChange::Membership { consent: Some(c), .. } if *c == consent)
            })
            .map(|(i, _)| *i)
            .collect();
        for twin in twins {
            self.chain.own_approvals.remove(&twin);
            self.chain.lock.intent_sent.remove(&twin);
            if let Some(i) = self.chain.lock.intents.get_mut(&twin) {
                i.remove(&me);
            }
            if let Some(p) = self.chain.pending_sigs.get_mut(&twin) {
                p.sigs.retain(|a| a.member != me);
                p.verified.remove(&me);
            }
        }
        let refused = &mut self.recovery.refused_restores;
        if refused.iter().any(|(_, c)| *c == consent) {
            return;
        }
        tracing::info!(%id, %member, "restore_consent=refused");
        refused.push((member.clone(), consent));
        // only the seat itself signs consents, so a full list drops its own
        while refused.iter().filter(|(m, _)| *m == member).count() > REFUSED_CONSENTS_PER_SEAT {
            let Some(oldest) = refused.iter().position(|(m, _)| *m == member) else { break };
            refused.remove(oldest);
        }
    }

    /// Whether this restore's consent was withdrawn or declined here before.
    fn restore_refused_before(&self, change: &ChainChange) -> bool {
        matches!(change, ChainChange::Membership { consent: Some(consent), .. }
            if self.recovery.refused_restores.iter().any(|(_, c)| c == consent))
    }

    /// Auto-approve a `Membership{Restored}` proposal whose consent THIS node
    /// verified itself (recovery_auto_approval.md §3). The checkpoint
    /// precedent: a correctness attestation, not a product decision — the
    /// human decision was the survivor's mint of the recovery link, and the
    /// consent proves the seat's phrase holder asked for the re-admission.
    /// Everything is re-checked locally; nothing the proposing coordinator
    /// claims is trusted:
    ///
    /// - the change is a consented `Restored` for an ANCHORED seat keeping
    ///   its anchored identity key (the `apply_membership` invariant);
    /// - a claimed transport anchor is canonical and collides with no other
    ///   living seat (the ingest gate's twin — blocks never re-check this);
    /// - the consent is v2 and passes every §7e rule at the next height
    ///   (a v1 consent binds neither relays nor position: human card);
    /// - replay guard (the checkpoint pattern): at most one signature per
    ///   member per height, so a re-received frame never amplifies.
    ///
    /// A consent-less (legacy) restore and every `Joined` proposal keep the
    /// human card untouched.
    fn auto_approve_restore(&mut self, id: u64) {
        let Some(ChainChange::Membership {
            op: MembershipOp::Restored,
            member,
            identity_pk,
            nostr_pk,
            consent: Some(_),
            ..
        }) = self.chain.proposal_changes.get(&id)
        else {
            return;
        };
        let (member, identity_pk, nostr_pk) = (member.clone(), identity_pk.clone(), nostr_pk.clone());
        // a settled record must not re-arm (a re-served proposal after the
        // block applied), and the restored seat itself never counts twice
        if matches!(self.proposals.get(&id), Some(p) if p.state != ProposalState::Proposed) {
            return;
        }
        let me = self.member();
        if me == member {
            return;
        }
        let Some(anchored) = self.anchored_identity(&member) else {
            return;
        };
        if identity_pk != anchored {
            tracing::warn!(%id, %member, "restore proposal swaps the anchored identity - not auto-signing");
            return;
        }
        if let Some(npk) = &nostr_pk {
            if molt_net::canonical_nostr_pk(npk).ok().as_deref() != Some(npk.as_str()) {
                tracing::warn!(%id, %member, "restore proposal carries a non-canonical anchor - not auto-signing");
                return;
            }
            // the complete register (review C8): founding anchors, every
            // Restored block's anchor and the blob's working anchors — a
            // restore mints a FRESH anchor, any reuse is a forgery
            if self.anchor_seen_in_chain(npk) {
                tracing::warn!(%id, %member, "restore proposal reuses an anchor the chain knows - not auto-signing");
                return;
            }
        }
        if self.proposals.get(&id).is_some_and(|p| p.decliners.contains(&me)) {
            return;
        }
        let Some(change) = self.chain.proposal_changes.get(&id).cloned() else {
            return;
        };
        match self.restore_consent_at(&change, self.next_chain_height()) {
            Ok(ConsentKind::V2 { .. }) => {}
            // binds neither relays nor position (§7e): the human card
            Ok(ConsentKind::V1) => {
                tracing::info!(%id, %member, consent = "v1", "restore left to the human vote");
                return;
            }
            Err(why) => {
                tracing::warn!(%id, %member, reason = why, "restore consent refused - not auto-signing");
                return;
            }
        }
        if self.restore_refused_before(&change) {
            self.recovery.held_approvals.remove(&id);
            tracing::info!(%id, %member, reason = "refused_before", "restore left to the human vote");
            return;
        }
        // B3: never co-sign the restore of a live seat or on a fork
        if let Some(why) = self.restore_gate_here(id, &change, &member) {
            if self.recovery.held_approvals.insert(id) {
                tracing::warn!(%id, %member, reason = why, "restore_held");
            }
            return;
        }
        // F2: behind a peer's head, the card is judged against an old one
        if let Some((peer, peer_head)) = self.furthest_peer_ahead() {
            if self.recovery.held_approvals.insert(id) {
                tracing::info!(%id, %member, %peer, peer_head, "restore_held reason=catching_up");
            }
            return;
        }
        if self.restore_settling(id) {
            self.recovery.held_approvals.insert(id);
            return;
        }
        self.recovery.held_approvals.remove(&id);
        // replay guard: one signature per member per height
        if self.own_signature_stands(id) {
            return;
        }
        tracing::info!(%id, %member, "consented re-admission verified - auto-approving");
        self.chain_sign_and_gossip_approval(id);
    }

    /// A recovery coordinator's re-admit decision (recovery step ❸): verify a
    /// returning member's seat proof against its ANCHORED identity, then propose
    /// the threshold `Membership{Restored}` block. Recovery re-derives the same
    /// identity, so the requested key must equal the anchored one (it re-keys the
    /// MLS leaf, not the roster). Returns the proposal id, or the refusal reason.
    ///
    /// A verified request also registers the [`PendingRecovery`] (the fresh
    /// KeyPackage + `reply` handover the MLS re-key consumes) — and it must do
    /// so **before** proposing: with a lone coordinator (m=1, self-cosign) the
    /// `Restored` block commits *synchronously inside* `propose_membership`,
    /// and `after_block_applied` keys the re-key on this entry. Registering it
    /// afterwards would silently skip the re-key (the recovery E2E pins this).
    #[allow(clippy::too_many_arguments)] // one verified request's fields, not a bag
    pub(crate) fn verify_and_propose_restore(
        &mut self,
        member: &str,
        requested_pk: &str,
        key_package_hex: &str,
        ticket: &str,
        seat_proof: &str,
        new_nostr_pk: &str,
        declared_relays: &[String],
        consent: &str,
        reply: &str,
    ) -> Result<u64, String> {
        let (change, v2) = self.check_restore_request(
            member,
            requested_pk,
            key_package_hex,
            ticket,
            seat_proof,
            new_nostr_pk,
            declared_relays,
            consent,
        )?;
        let ChainChange::Membership { identity_pk: anchored, nostr_pk: anchor, relays, consent, .. } = change.clone()
        else {
            return Err("not a membership change".to_string());
        };
        self.recovery.pending.insert(
            member.to_string(),
            PendingRecovery {
                key_package: key_package_hex.to_string(),
                reply: reply.to_string(),
                card: change,
                ticket: ticket.to_string(),
                sealed: None,
                held_since: None,
                started: self.run_started(&molt_net::invite::recover_attempt_id(key_package_hex)),
            },
        );
        // a kept sealed request this one replaces holds nothing any more
        self.recovery.held_rekeys.remove(member);
        self.recovery.printed.remove(member);
        // §7e: a v1 consent binds neither relays nor position - the human card
        let cosign = self.config.self_cosign && (v2 || consent.is_none());
        let overridden = self.ticket_overridden(ticket);
        Ok(self.propose_membership_with(
            MembershipOp::Restored,
            member,
            &anchored,
            anchor,
            relays,
            consent,
            (cosign, overridden),
        ))
    }

    /// Review R2: the rejoiner withdrew the run whose card this node
    /// proposed. Unsealed, the card is withdrawn through the ordinary
    /// governance path (every survivor sees `Withdrawn` and stops signing),
    /// the pending re-key is dropped and the ticket is live again. `false`
    /// when there is no such unsealed card.
    pub(crate) fn withdraw_restore(&mut self, member: &str, attempt: &str, sender: &str) -> bool {
        let Some(p) = self.recovery.pending.get(member) else {
            return false;
        };
        let ours = molt_net::invite::recover_attempt_id(&p.key_package) == attempt
            && matches!(&p.card, ChainChange::Membership { nostr_pk: Some(a), .. } if a == sender);
        if !ours || self.restore_sealed(&p.card) {
            return false;
        }
        let withdrawn = p.clone();
        let card = p.card.clone();
        let ticket = p.ticket.clone();
        let ids: Vec<u64> = self
            .chain
            .proposal_changes
            .iter()
            .filter(|(_, c)| **c == card)
            .map(|(id, _)| *id)
            .collect();
        self.recovery.withdrawn.push_back((ids.clone(), withdrawn));
        while self.recovery.withdrawn.len() > WITHDRAWN_KEPT {
            self.recovery.withdrawn.pop_front();
        }
        for id in ids {
            if self.proposals.get(&id).is_some_and(|r| r.state == ProposalState::Proposed) {
                if let Err(e) = self.cmd_withdraw(ProposalId(id), None) {
                    tracing::warn!(%id, %member, error = %e, "recover_withdraw=card_kept");
                    continue;
                }
            }
            self.recovery.held_approvals.remove(&id);
            self.recovery.held_seals.remove(&id);
            self.chain.seal_held.remove(&id);
            self.forget_vote(id);
        }
        self.recovery.pending.remove(member);
        self.recovery.anchor_first_seats.remove(&(member.to_string(), sender.to_string()));
        // gap 6: a re-run on this link needs a new decision
        self.recovery.override_tickets.remove(&ticket);
        if self.recovery.spent_tickets.remove(&ticket) {
            self.recovery.tickets.insert(ticket.clone(), member.to_string());
            self.show_link_notice(&ticket);
        }
        self.snapshot_to_disk();
        true
    }

    /// D1: a `Restored` block for a card this node withdrew sealed anyway
    /// (a seat signed before the withdrawal reached it). The block stands;
    /// the run is gone, so nothing is re-keyed - the operator is told and
    /// the seat restores with a new link.
    fn restore_sealed_after_withdrawal(&mut self, member: &str, block: &ChainChange) {
        let Some(at) = self.recovery.withdrawn.iter().position(|(_, p)| p.card == *block) else {
            return;
        };
        let Some((ids, p)) = self.recovery.withdrawn.remove(at) else {
            return;
        };
        let height = self.chain.head.as_ref().map_or(0, |h| h.height);
        tracing::warn!(%member, height, "restore_sealed_after_withdrawal");
        // its anchor is in the chain now: the old link can only fail
        self.recovery.tickets.remove(&p.ticket);
        self.recovery.spent_tickets.insert(p.ticket.clone());
        if let Some(a) = self.recovery.anchor_first.remove(&p.ticket) {
            a.abort();
        }
        self.recovery.links.retain(|(t, _)| *t != p.ticket);
        for id in ids {
            if let Some(r) = self.proposals.get_mut(&id).filter(|r| r.withdrawn) {
                r.withdrawn = false;
                r.settle_applied();
                self.emit(Event::Applied { id: ProposalId(id), surface: Surface::Organization });
            }
        }
        self.session.notice = format!("restore-sealed-after-withdrawal:{member}");
        self.emit_session(crate::SessionScope::Full);
    }

    /// Every check of [`Self::verify_and_propose_restore`], changing
    /// nothing: the card the request would propose, and whether its consent
    /// is v2. B4 runs it before the anchor goes out.
    #[allow(clippy::too_many_arguments)] // one request's fields, not a bag
    pub(crate) fn check_restore_request(
        &self,
        member: &str,
        requested_pk: &str,
        key_package_hex: &str,
        ticket: &str,
        seat_proof: &str,
        new_nostr_pk: &str,
        declared_relays: &[String],
        consent: &str,
    ) -> Result<(ChainChange, bool), String> {
        let anchored = self
            .replica
            .as_ref()
            .and_then(|r| r.identities.iter().find(|i| i.member == member))
            .map(|i| i.identity_pk.clone())
            .ok_or_else(|| format!("no anchored seat for {member}"))?;
        if requested_pk != anchored {
            return Err("recovery must re-derive the seat's own identity key".to_string());
        }
        let rid = self.republic_id();
        // the anchor AND the relay declaration are verified as the rejoiner
        // SIGNED them: tampering either on the wire makes the proof fail
        // rather than silently re-anchoring the seat or re-routing its ledger
        if !crate::founding::verify_seat_proof(
            &anchored,
            ticket,
            key_package_hex,
            &rid,
            new_nostr_pk,
            declared_relays,
            seat_proof,
        ) {
            return Err(format!("seat proof for {member} does not verify"));
        }
        // the join path's pairing (founding.rs): survivors refuse any other
        // leaf, and a re-key with it strands the coordinator alone
        let kp_binds = hex::decode(key_package_hex)
            .ok()
            .and_then(|b| molt_net::mls::key_package_binding(&b).ok())
            .is_some_and(|(id, sig)| id == member.as_bytes() && hex::encode(sig) == anchored);
        if !kp_binds {
            return Err(format!("key package for {member} is not its anchored key"));
        }
        // R3b/R5: the seat's OWN declaration when it made one; else the pool
        // it was welcomed over (none on loopback). A v2 consent signs the
        // declaration itself, so its block carries exactly that list (§7e).
        let v2 = matches!(
            molt_core::chain::parse_restore_consent(consent),
            Some(molt_core::chain::RestoreConsent::V2 { .. })
        );
        let anchor = if new_nostr_pk.is_empty() {
            None
        } else {
            Some(new_nostr_pk.to_string())
        };
        let relays = if v2 || !declared_relays.is_empty() {
            declared_relays.to_vec()
        } else if anchor.is_some() {
            self.ratified_relays()
        } else {
            Vec::new()
        };
        let consent = if consent.is_empty() {
            None
        } else {
            Some(consent.to_string())
        };
        if consent.is_none() && self.lock_enabled() {
            return Err(format!("restore for {member} needs the seat's consent"));
        }
        let change = ChainChange::Membership {
            op: MembershipOp::Restored,
            member: member.to_string(),
            identity_pk: anchored.clone(),
            nostr_pk: anchor.clone(),
            relays: relays.clone(),
            consent: consent.clone(),
        };
        // the rejoiner's consent, verified HERE over the exact change the
        // block will carry: present-but-invalid is fail-closed
        if consent.is_some() {
            self.restore_consent_at(&change, self.next_chain_height()).map_err(|why| match why {
                "consent is v1" => format!("restore {why} for {member} - mint a new one"),
                _ => format!("restore {why} for {member}"),
            })?;
        }
        // R5 — the re-join gate: a declaration that shares no relay with
        // some member would commit the very split R4 exists to detect. The
        // refusal names the relay the others must add — that message IS the
        // feature. Ordered AFTER the proof (only an authentic declaration
        // earns the named answer) and BEFORE the ticket is consumed upstream.
        if !declared_relays.is_empty() {
            for other in self.roster() {
                if other == member {
                    continue;
                }
                let theirs = self.member_relays(&other);
                if theirs.is_empty() || declared_relays.iter().any(|r| theirs.contains(r)) {
                    continue;
                }
                let named = declared_relays.first().cloned().unwrap_or_default();
                return Err(format!("{named} is in nobody else's pool - add it first"));
            }
        }
        // B3: behind the proof, so only the seat's phrase holder learns it
        let held = match self.restore_gate(member) {
            Some(SEAT_STILL_ACTIVE) if self.ticket_overridden(ticket) => self.restore_unsettled(member),
            why => why,
        };
        if let Some(why) = held {
            return Err(why.to_string());
        }
        Ok((change, v2))
    }

    /// B4: the anchor (this holder's `chain[0]`, with the blob that roots
    /// it) as JSON events of at most [`RECOVER_PART_MAX`] each, for gift
    /// wraps. `None` when a piece cannot fit: that request runs seal-first.
    pub(crate) fn recover_anchor_frames(&self) -> Option<Vec<String>> {
        let anchor = self.chain.blocks.first()?;
        let mut events = Vec::new();
        if let Some(blob) = self.chain.checkpoint_blob.as_ref() {
            events.extend(super::blob_parts::blob_events(blob, RECOVER_PART_MAX)?);
        }
        events.push(WorkspaceEvent::Committed(anchor.clone()));
        let frames: Vec<String> = events.iter().filter_map(|e| serde_json::to_string(e).ok()).collect();
        (frames.len() == events.len() && frames.iter().all(|f| f.len() <= RECOVER_PART_MAX)).then_some(frames)
    }

    /// The live re-admission vote for a recovery THIS node coordinates
    /// (`recovery_auto_approval.md` §4): roster, counted voices (verified
    /// signatures ∪ the consenting seat) and the threshold, plus the
    /// rejoiner's new transport anchor as the report's address. `None`
    /// unless `id` is a `Restored` proposal whose member this node holds a
    /// [`PendingRecovery`] for — only the coordinator can reach the waiting
    /// rejoiner. Display data; the Welcome stays the only authority.
    pub(crate) fn recover_progress_for(&self, id: u64) -> Option<RecoverProgressReport> {
        let Some(ChainChange::Membership {
            op: MembershipOp::Restored,
            member,
            nostr_pk,
            consent,
            ..
        }) = self.chain.proposal_changes.get(&id)
        else {
            return None;
        };
        let card = self.chain.proposal_changes.get(&id)?;
        let pending = self.recovery.pending.get(member).filter(|p| p.card == *card)?;
        let attempt = molt_net::invite::recover_attempt_id(&pending.key_package);
        let head = self.chain.head.as_ref()?;
        let roster: Vec<String> = head.identities.iter().map(|i| i.member.clone()).collect();
        let mut approved: BTreeSet<String> = self
            .chain.pending_sigs
            .get(&id)
            .map(|p| p.verified.iter().cloned().collect())
            .unwrap_or_default();
        // B7: under the lock a survivor's voice is its intent until the seal
        if let Some(intents) = self.chain.lock.intents.get(&id) {
            approved.extend(intents.iter().filter(|m| roster.contains(m) && *m != member).cloned());
        }
        if consent.is_some() {
            approved.insert(member.clone());
        }
        Some(RecoverProgressReport {
            member: member.clone(),
            need: u32::from(head.rule_m),
            roster,
            approved: approved.into_iter().collect(),
            to: nostr_pk.clone(),
            attempt,
            sealed: false,
        })
    }

    /// The COMPLETED checklist for a sealed `Restored` block this node
    /// coordinates: the block's own signers ∪ the consenting seat — the
    /// proof the threshold passed, reported once at the seal (the live
    /// per-approval frames stop there; see `after_block_applied`). Sent
    /// again to the run's repeated Ready while its re-key waits (C.2).
    pub(crate) fn recover_complete_report(
        &self,
        member: &str,
        card: &ChainChange,
        height: u64,
        attempt: String,
    ) -> Option<RecoverProgressReport> {
        let ChainChange::Membership { nostr_pk, consent, .. } = card else {
            return None;
        };
        let head = self.chain.head.as_ref()?;
        let roster: Vec<String> = head.identities.iter().map(|i| i.member.clone()).collect();
        // a pruned block's signers are gone: the consent alone is reported
        let mut approved: BTreeSet<String> = self
            .chain
            .blocks
            .iter()
            .find(|b| b.height == height && b.change == *card)
            .map(|b| b.sigs.iter().map(|a| a.member.clone()).collect())
            .unwrap_or_default();
        if consent.is_some() {
            approved.insert(member.to_string());
        }
        Some(RecoverProgressReport {
            member: member.to_string(),
            need: u32::from(head.rule_m),
            roster,
            approved: approved.into_iter().collect(),
            to: nostr_pk.clone(),
            attempt,
            sealed: true,
        })
    }

    /// Whether `change` is a `Restored` whose block this chain already
    /// sealed: same seat, same new anchor (the anchor is unique per restore).
    pub(crate) fn restore_sealed(&self, change: &ChainChange) -> bool {
        let ChainChange::Membership {
            op: MembershipOp::Restored,
            member,
            nostr_pk: Some(pk),
            ..
        } = change
        else {
            return false;
        };
        self.chain.blocks.iter().any(|b| {
            matches!(&b.change, ChainChange::Membership {
                op: MembershipOp::Restored,
                member: m,
                nostr_pk: Some(a),
                ..
            } if m == member && a == pk)
        }) || self
            .chain
            .checkpoint_blob
            .as_ref()
            .is_some_and(|blob| blob.anchors.iter().any(|(m, a)| m == member && a == pk))
    }

    /// Whether `pk` was EVER a seat's transport anchor in this republic —
    /// the genesis anchors, every `Restored` block's re-anchor, and (after
    /// a compaction cut) the checkpoint's summarized working anchors. The
    /// CHAIN is the replay register (`detached_reattach.md` §2.2a): a relay
    /// replaying a months-old accepted reattach request presents an anchor
    /// that is in here, so the request can never re-key the seat onto a
    /// dead incarnation again. (History pruned below a checkpoint forgets
    /// pre-cut anchors — bounded by the cut, and the cooldown covers the
    /// gap for live traffic.)
    /// Whether `pk` is `member`'s own latest `Restored` anchor and the seat
    /// has not been heard from since that block: a sealed restore whose
    /// rejoiner never materialized (S3/B5).
    pub(crate) fn restore_never_finished(&self, member: &str, pk: &str) -> bool {
        let latest = self.chain.blocks.iter().rev().find_map(|b| match &b.change {
            ChainChange::Membership { op: MembershipOp::Restored, member: m, nostr_pk, .. } if m == member => {
                Some((b.height, nostr_pk.clone().unwrap_or_default()))
            }
            _ => None,
        });
        let Some((height, anchor)) = latest else {
            return false;
        };
        let sealed_at = self.chain.block_ts.get(&height).copied().unwrap_or(0);
        anchor == pk && sealed_at > 0 && self.member_last_seen(member) < sealed_at
    }

    pub(crate) fn anchor_seen_in_chain(&self, pk: &str) -> bool {
        !pk.is_empty() && self.anchors_on_record().into_iter().any(|(_, a, _)| a == pk)
    }

    /// The coordinator's MLS re-key once a `Restored` block committed: run
    /// `restore_member` on the runtime group with the returning member's fresh
    /// KeyPackage → `(commit, welcome)`, then distribute both. The commit is
    /// broadcast to the survivors over the mesh (a recorded `MlsCommit`, sent raw
    /// so each survivor advances to the new epoch); the welcome goes to the
    /// returning member's reply queue. Finally the rejoin is announced in the
    /// group chat. Consumes the pending recovery. A node with no runtime group
    /// logs and does nothing.
    ///
    /// A **Nostr** republic takes the other arm entirely
    /// ([`State::coordinator_rekey_nostr`]): it has no `NetRuntime`, its group
    /// MLS lives on `GroupNet`, its commit rides a 445 at a pinned stamp and
    /// its Welcome is a gift wrap rather than a reply queue.
    pub(crate) fn coordinator_rekey(&mut self, member: &str, height: u64) {
        let Some(pending) = self.recovery.pending.remove(member) else {
            return;
        };
        let Ok(kp) = hex::decode(&pending.key_package) else {
            tracing::warn!(%member, "recovery KeyPackage is not valid hex");
            return;
        };
        // F2 remembers a run only once its re-key really happened
        if self.group_net.is_some() {
            if !self.coordinator_rekey_nostr(member, &kp, &pending, height) {
                self.restore_interrupted(member, pending, height);
            }
            return;
        }
        // C.2: no live group (consent withdrawn): kept, re-keyed once reachable
        if self.transport_kind == Some(molt_core::TransportKind::Nostr) {
            self.restore_interrupted(member, pending, height);
            return;
        }
        match self.net.as_ref().and_then(|n| n.restore_member_on_group(member, &kp)) {
            Some(Ok((commit, welcome))) => {
                self.note_rekeyed_run(member, &pending);
                let me = self.member();
                // 1) broadcast the raw re-key commit to the survivors: recorded as
                // an `MlsCommit`, the outbox fans it out; every survivor merges it
                // and advances to the new epoch (it MUST precede any new-epoch
                // traffic — hence recorded before the announcement below).
                let env =
                    self.make_env(me.clone(), WorkspaceEvent::MlsCommit { commit: hex::encode(&commit), stamp: 0 });
                self.record(env);
                // 2) deliver the welcome + the whole chain to the returning
                // member's reply queue so it rejoins the group AND catches its
                // state up over this same channel (option A). Off the actor.
                if let Some(transport) = self.net.as_ref().and_then(|n| n.runtime_transport()) {
                    let chain_json = match &self.chain.checkpoint_blob {
                        // a pruned coordinator serves blob + suffix — the
                        // rejoiner verifies via the suffix rules (4c)
                        Some(blob) => serde_json::to_string(&ServedChainWire::Pruned {
                            checkpoint_blob: blob.clone(),
                            blocks: self.chain.blocks.clone(),
                        }),
                        None => serde_json::to_string(&self.chain.blocks),
                    }
                    .unwrap_or_default();
                    crate::recovery::spawn_welcome_send(
                        transport,
                        pending.reply.clone(),
                        welcome,
                        chain_json,
                    );
                }
                // 3) announce the rejoin in the group chat — AFTER the commit, so
                // the survivors have advanced to the epoch this notice is
                // encrypted at (ephemeral, best-effort like all chat). A
                // System-kind message: every frontend renders it as a quiet
                // system line, not as the coordinator speaking.
                if let Err(e) = self.post_message_with_kind(
                    me,
                    rejoin_note(member),
                    None,
                    molt_core::ChannelRef::Group,
                    molt_core::ChatKind::System,
                ) {
                    // best-effort, like all chat — never blocks the re-key
                    tracing::warn!(error = %e, "could not post the rejoin notice");
                }
                // 4) dynamic mesh membership: the rejoiner's mesh announce
                // follows on this same recovery queue — accept it for exactly
                // this member (docs_archive/transport/dynamic_mesh.md §3)
                self.recovery.mesh_window.insert(member.to_string());
                tracing::info!(%member, "re-keyed the group, broadcast the commit, sent the welcome");
            }
            Some(Err(e)) => tracing::warn!(%member, error = %e, "MLS re-key failed"),
            // this arm is reached in TWO different situations and must not
            // describe them as one: a demo/state-only node has no group at
            // all, while a Nostr workspace HAS one — on `GroupNet`, which
            // `restore_member_on_group` cannot see (it reads
            // `NetRuntime::real_crypto`). Saying "state-only" there sends a
            // debugger looking for a missing group instead of a missing arm.
            None => tracing::warn!(
                %member,
                group = "none",
                "no re-key path for this workspace - the returning seat gets no welcome"
            ),
        }
    }

    #[cfg(test)]
    fn at_rekey(&mut self, point: u8, commit: &[u8]) {
        if let Some(seam) = self.recovery.rekey_seam.as_mut() {
            seam(point, commit);
        }
    }

    /// The relays this node may dial moved: every owed re-key delivery
    /// starts again on them (the old task may wait for consent to a relay
    /// that never returns). None dialable: it waits for the next move.
    pub(crate) fn restart_rekey_deliveries(&mut self) {
        self.recovery.rekey_deliveries.retain(|d| !d.task.as_ref().is_some_and(tokio::task::JoinHandle::is_finished));
        let mut deliveries = std::mem::take(&mut self.recovery.rekey_deliveries);
        for d in &mut deliveries {
            if let Some(task) = d.task.take() {
                task.abort();
            }
            d.task = self.rekey_delivery_task(d);
            if d.task.is_some() {
                tracing::info!(member = %d.member, "rekey_delivery=restarted");
            }
        }
        self.recovery.rekey_deliveries = deliveries;
        // an owed Welcome the open could not send yet, or whose task ended undelivered
        self.respawn_owed_welcomes();
        // C.2: a sealed restore held for an unreachable group
        self.resume_sealed_restores();
    }

    /// **The Nostr coordinator's re-key** (N4b step 6c).
    ///
    /// Everything the mesh arm does through a `NetRuntime` and a reply queue,
    /// done through `GroupNet` and the relays instead:
    ///
    /// 1. pin the carrier stamp BEFORE committing, and key the commit with it
    ///    (choosing it afterwards is too late — the commit is already made);
    /// 2. publish the commit as a 445 at exactly that stamp, sealed under the
    ///    epoch this node just left;
    /// 3. gift-wrap the 444 Welcome to the seat's **new** anchor —
    ///    `working_nostr_pk` already returns it, because `project_one` folds
    ///    the `Restored` block before `after_block_applied` runs;
    /// 4. offer the chain ANCHOR (the smallest prefix that verifies), not the
    ///    chain: a pruned holder's whole blob does not fit a gift wrap, and
    ///    pruned is the normal state.
    ///
    /// Steps 2 and 3 are off the actor; 1 and 4 are on it. Every failure is
    /// named — a recovery that quietly does nothing leaves a member locked out
    /// with no way to find out why.
    ///
    /// `false` = the group was not touched. A re-key that lost its epoch in
    /// here already is `true`: its marker saw to it.
    fn coordinator_rekey_nostr(&mut self, member: &str, key_package: &[u8], run: &PendingRecovery, height: u64) -> bool {
        let link_relays: &[String] = match &run.card {
            ChainChange::Membership { relays, .. } => relays,
            _ => &[],
        };
        // **Everything that can fail is resolved BEFORE the group is touched.**
        //
        // `nostr_rekey` advances the epoch and evicts the old leaf, and there
        // is no undo. A re-key whose delivery then turns out to be impossible
        // leaves this node alone on an epoch no survivor knows about, unable
        // to be read by anyone until some later commit rescues it — the same
        // split the commit-before-welcome rule exists to prevent, reached
        // through an earlier door.
        let relays = self.dialable_group_relays();
        if relays.is_empty() {
            tracing::error!(%member, "no dialable relay for this republic - the re-key cannot be delivered");
            return false;
        }
        let Ok(dialer) = self.dialer_for() else {
            tracing::error!(%member, "no usable dial route - the re-key cannot be delivered");
            return false;
        };
        // the transport material, copied out so the group borrow below is free
        let Some(nostr) = self.nostr.as_ref() else {
            return false;
        };
        let rotation_seed = nostr.rotation_seed;
        // the payload carries what the GROUP ratified, not this node's own
        // intersection: the rejoiner gates that list through its own pool,
        // and handing it a narrowed one would silently shrink the republic
        let ratified: Vec<String> = nostr
            .relays
            .iter()
            .take(molt_net::welcome::MAX_PAYLOAD_RELAYS)
            .cloned()
            .collect();
        // the Welcome also where the device listens (gap 9); the commit only the group's
        let net = match molt_net::ritual_net::RitualNet::new(
            dialer.clone(),
            self.welcome_relays(link_relays),
            &nostr.sk,
        ) {
            Ok(n) => n,
            Err(e) => {
                tracing::error!(%member, error = %e, "recovery transport keys - the re-key cannot be delivered");
                return false;
            }
        };
        // a running group's re-key: its 445 frames carry the same relay
        // deadline as every other frame of the group (§8.1)
        let channel =
            molt_net::ritual_net::GroupChannel::new(dialer, relays, rotation_seed).with_group_expiry();
        // the NEW anchor: the `Restored` block that triggered this re-key has
        // already been folded, so this is the key the seat just proved it holds
        let to = self.working_nostr_pk(member);
        if to.is_empty() {
            tracing::error!(%member, "the restored seat carries no transport anchor - nothing to address the welcome to");
            return false;
        }

        // --- past here the group really changes -------------------------------
        // the stamp is chosen before anything is committed and travels
        // unchanged into both `restore_member` and `publish_frame_at`
        let stamp = molt_storage::now_secs();
        let Some(group) = self.group_net.as_ref() else {
            return false;
        };
        // before the commit: a re-key merging in between only leaves a flag
        let mls = group.mls.clone();
        self.drain_rekeys(&mls);
        let rekeyed = self.rekeyed_seats(member);
        let rekey = match nostr_rekey(&mls, member, key_package, stamp) {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(%member, error = %e, "the Nostr re-key failed - the returning seat gets no welcome");
                return false;
            }
        };
        let payload = molt_net::welcome::WelcomePayload {
            welcome: rekey.welcome.clone(),
            rotation_seed,
            relays: ratified,
            founded_ts: self.replica.as_ref().map_or(0, |r| r.founded_ts),
            block_v2: self.block_v2_from().is_some(),
            rekeyed,
        };
        // the Welcome and its marker BEFORE the first drain: a loss stays
        // listed in the group state until a drain takes it, so from here on
        // each one finds them (gap 17)
        let digest = molt_net::commit_digest(&rekey.commit);
        self.owe_welcome(molt_core::PendingRekeyWelcome {
            member: member.to_string(),
            to: to.clone(),
            from: self.anchor_before(member, height),
            height,
            commit: rekey.commit.clone(),
            stamp: rekey.stamp,
            welcome: rekey.welcome.clone(),
            link_relays: link_relays.to_vec(),
            founded_ts: payload.founded_ts,
            block_v2: payload.block_v2,
            rekeyed: payload.rekeyed.clone(),
            held: true,
        });
        self.note_rekeyed_run(member, run);
        self.note_relinkable(member, run, height);
        #[cfg(test)]
        self.at_rekey(1, &rekey.commit);
        // the re-key merged: forget the seat's old window BEFORE anything
        // records - a record may persist the ratchet (§11)
        self.drain_rekeys(&mls);
        // the commit goes into the LOG too (review M8): the delivery task
        // publishes it a few times now, the outbox re-offers it from here
        // for every laggard the guarantee later finds — at the same stamp,
        // so the resend keys like the original (`detached_reattach.md` §7)
        let commit = WorkspaceEvent::MlsCommit { commit: hex::encode(&rekey.commit), stamp: rekey.stamp };
        let parked = self.drop_seam.parks_rekey();
        if parked {
            if let Some(group) = self.group_net.take() {
                // the outbox drains what it already read, then stops
                tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(group.handle.shutdown()));
                self.group_mls_parked = Some(mls.clone());
            }
        }
        // no peer sends a seat its own commit back: the logged commit, the
        // merged epoch and the owed Welcome are on disk in ONE step BEFORE
        // anything is published. A kill after that leaves this seat at most
        // an epoch ahead; the outbox re-offers the commit and the next open
        // re-sends the Welcome (§11, gap 1)
        #[cfg(test)]
        self.at_rekey(2, &rekey.commit);
        let durable = match self.record_own_rekey(commit, &mls, &digest) {
            // lost before it was logged: the marker keeps the request
            None => return true,
            Some(durable) => durable,
        };
        self.snapshot_to_disk();
        #[cfg(test)]
        self.at_rekey(3, &rekey.commit);
        // an older delivery of the seat is moot: its record was just replaced
        self.recovery.rekey_deliveries.retain(|d| {
            let moot = d.member == member;
            if let (true, Some(task)) = (moot, d.task.as_ref()) {
                task.abort();
            }
            !moot
        });
        if !durable {
            // the beat sends commit and Welcome once the log holds them
            tracing::warn!(%member, "rekey_persist=unconfirmed");
        } else if !parked {
            let task = crate::nostr_ritual::spawn_rekey_delivery(
                channel,
                net,
                to.clone(),
                rekey.clone(),
                payload.clone(),
                member.to_string(),
                self.card_relays(link_relays),
                crate::nostr_ritual::WELCOME_HOLD,
                self.cmd_tx.clone(),
            );
            self.recovery.rekey_deliveries.push(crate::nostr_ritual::RekeyDelivery {
                member: member.to_string(),
                to,
                rekey,
                payload,
                link_relays: link_relays.to_vec(),
                task: Some(task),
            });
        }
        tracing::info!(%member, stamp, "re-keyed the group on Nostr");
        true
    }

    /// The first Welcome of a re-key leaves: what it makes true is said at
    /// its epoch, never on one a contest may still roll back.
    pub(crate) fn announce_rejoin(&mut self, member: &str, to: &str) {
        // the rejoiner's trust root, over the same 445 channel it joins -
        // unless it verified the anchor before the seal (B4)
        let seat = (member.to_string(), to.to_string());
        if !self.recovery.anchor_first_seats.contains(&seat) {
            self.recovery.seal_first_seats.insert(seat);
            self.snapshot_to_disk();
            self.serve_chain_anchor();
        }
        // …and the same quiet system line the mesh arm posts
        let me = self.member();
        if let Err(e) = self.post_message_with_kind(
            me,
            rejoin_note(member),
            None,
            molt_core::ChannelRef::Group,
            molt_core::ChatKind::System,
        ) {
            tracing::warn!(error = %e, "could not post the rejoin notice");
        }
    }
}
