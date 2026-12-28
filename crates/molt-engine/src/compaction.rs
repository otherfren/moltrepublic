// SPDX-License-Identifier: GPL-3.0-or-later

//! Log compaction, engine half — WP4a (`docs_archive/chain/log_compaction.md` Teil A).
//!
//! After **expiry + grace**, expired chat content must not merely leave the
//! read contract: it has to stop existing on this device. The storage half
//! ([`molt_storage`] segment keys, key erasure, segment drop) does the
//! deleting; this module decides *when* and *what*:
//!
//! * **when** — one round per day per open workspace, plus one on the clean
//!   close (F8), where snapshot and cursors are freshest;
//! * **what** — content older than the retention window PLUS one window of
//!   grace (F2), so nothing vanishes the moment it leaves the read filter;
//! * **whose cursor still counts** — a peer that has been out of contact
//!   longer than two windows (F4) no longer pins the log; it is redirected to
//!   the chain catch-up (§A.1 C2) like any node that fell too far behind.
//!   One in contact whose acks stall for two windows is released the same
//!   way (F4b; the clock lives in storage's `compact_once`).
//!
//! Routine rounds are deliberately NOT voted: an "I compacted" signature is
//! unprovable, a block over local device state would break the ephemeral
//! boundary, and offline devices would not change the outcome. The threshold
//! authority sits in the POLICY (`set_chat_retention`, a gated vote) and in
//! the chain checkpoint (WP4b).

use molt_core::{EngineStateDump, MemberId, WorkspaceSnapshot};

use crate::consulate::thread::{hold, Hold};
use crate::State;

/// One compaction round per day and per open workspace (F8). Compaction is
/// hygiene, not a deadline: a workspace that is open for an hour a day still
/// gets its round, and a missed one costs nothing but a day of retention.
pub(crate) const COMPACT_EVERY_SECS: u64 = 24 * 60 * 60;

/// Content grace (F2): expired chat is physically dropped one further
/// retention window after it left the read contract, so a policy change or a
/// clock skew cannot delete content that a peer still considers live.
/// Physically gone after 2× the window.
const CONTENT_GRACE_WINDOWS: u64 = 1;

/// Peer grace (F4): a peer whose last contact is older than this many
/// retention windows stops holding the compaction floor. Twice the content
/// grace — a peer gets strictly longer to come back than the content gets to
/// survive.
const PEER_GRACE_WINDOWS: u64 = 2;

/// Ack-progress grace (F4b): a peer in contact whose hold has not moved for
/// this many windows stops holding the floor. A gap between two rounds
/// longer than one window (at least two days) is our own absence and is not
/// counted.
const ACK_GRACE_WINDOWS: u64 = 2;

fn ack_clock_for(window: u64, now: u64) -> molt_storage::AckClock {
    // the beat's own gap is a day plus tick lag: at a 1-day window it must
    // not read as absence
    let absence_secs = window.max(2 * COMPACT_EVERY_SECS);
    molt_storage::AckClock {
        now,
        stall_secs: window.saturating_mul(ACK_GRACE_WINDOWS).max(absence_secs),
        absence_secs,
    }
}

impl State {
    /// `(chat days, thread days)` that physical deletion uses: the longer
    /// of the head's and the final window, so a shorter one waits for final
    /// (`docs_archive/chain/effect_gate_plan.md` E-R).
    pub(crate) fn compaction_windows(&self) -> (u64, u64) {
        let head = self.org_effective();
        let (chat, thread) = self.retention_at_fire();
        (head.retention_days.max(chat), head.thread_retention_days.max(thread))
    }

    /// The instant before which chat content is **physically** dropped:
    /// `now - (1 + grace) × retention window`. Strictly older than the read
    /// filter's cutoff ([`State::chat_retention_cutoff`]), which is what the
    /// grace means.
    pub(crate) fn compaction_cutoff(&self, now: u64) -> u64 {
        let window = self.compaction_windows().0 * 86_400;
        now.saturating_sub(window.saturating_mul(1 + CONTENT_GRACE_WINDOWS))
    }

    /// The peers whose delivery cursor still holds the log back (R2): every
    /// roster member except us that has been in contact within
    /// [`PEER_GRACE_WINDOWS`] retention windows. A peer past that grace is not
    /// forgotten — it catches up over the chain (§A.1 C2) instead of pinning
    /// every segment on every remaining node forever.
    ///
    /// This is deliberately a list of who HOLDS, not of who may be ignored:
    /// the compactor then treats a holding peer with no cursor entry (never
    /// delivered to, or a lost `transport.state`) as "has received nothing"
    /// and drops nothing. The inverse phrasing would silently drop the log
    /// out from under exactly those peers.
    pub(crate) fn peers_holding_the_log(&self, now: u64) -> Vec<MemberId> {
        let window = self.compaction_windows().0 * 86_400;
        let grace = window.saturating_mul(PEER_GRACE_WINDOWS);
        let me = self.member();
        self.roster()
            .into_iter()
            .filter(|m| *m != me)
            .filter(|m| now.saturating_sub(self.member_last_seen(m)) <= grace)
            .collect()
    }

    /// Drop every decided card that did not apply (rejected, withdrawn,
    /// superseded) and was decided before `cutoff` - the instant its
    /// discussion goes too. An unstamped one starts its clock at `now`.
    /// Returns how many went.
    pub(crate) fn retire_decided_cards(&mut self, cutoff: u64, now: u64) -> usize {
        let mut gone = Vec::new();
        let tied = self.cards_tied_to_requests();
        for (id, p) in &mut self.proposals {
            if p.state != molt_core::ProposalState::Rejected {
                continue;
            }
            if p.declined_at == 0 {
                p.declined_at = now;
            } else if p.declined_at < cutoff && !tied.contains(id) {
                gone.push(*id);
            }
        }
        for id in &gone {
            self.proposals.remove(id);
            self.chain.pending_sigs.remove(id);
            self.release_id(*id);
            self.retired.insert(*id);
        }
        gone.len()
    }

    /// The ack-progress grace of a round at `now` (F4b).
    pub(crate) fn ack_clock(&self, now: u64) -> molt_storage::AckClock {
        ack_clock_for(self.compaction_windows().0 * 86_400, now)
    }

    /// Physically drop expired chat from the LIVE state and return the
    /// trimmed dump to persist as the new snapshot, plus how many messages
    /// went. `None` = nothing to do (or a dump that must not be pruned yet —
    /// see [`EngineStateDump::prune_chat_before`]).
    ///
    /// The live state and the snapshot are trimmed by the SAME call, so the
    /// two can never disagree about what this node still holds.
    #[cfg(test)]
    pub(crate) fn compact_chat(&mut self, cutoff: u64) -> Option<(EngineStateDump, usize)> {
        self.compact_chat_at(cutoff, crate::now_secs())
    }

    /// [`Self::compact_chat`] at an explicit `now`. Beyond the age cutoff
    /// the thread rules drop content (`docs_archive/chat/chat_threads_lifecycle.md` §7):
    /// a thread this seat forgot at once (its own choice, no grace), an
    /// ended thread - or an ended incarnation of one - a further thread
    /// window after its end, the same grace F2 gives the age cutoff. A
    /// request's chat lives and goes with the request instead.
    pub(crate) fn compact_chat_at(&mut self, cutoff: u64, now: u64) -> Option<(EngineStateDump, usize)> {
        let mut dump = self.dump();
        let grace = self.compaction_windows().1.saturating_mul(86_400);
        let lives = molt_core::thread_lives(&dump.chat, grace);
        // forgetting is this seat's view: its OWN shares stay servable to
        // the members who kept the thread, until they end the normal way
        let me = self.member();
        let forgotten: std::collections::HashSet<molt_core::MessageId> = dump
            .chat
            .iter()
            .filter(|m| !(m.file.is_some() && m.from == me))
            .filter(|m| match &m.channel {
                molt_core::ChannelRef::Topic { name } => self.forgotten_hides(name, m),
                _ => false,
            })
            .map(|m| m.id)
            .collect();
        let requests = self.request_chats();
        let dropped = dump.prune_chat_where(|m| {
            // a request's chat has no grace: retention was its time
            match hold(requests.as_ref(), &m.channel) {
                Hold::Keep => return false,
                Hold::Gone => return true,
                Hold::Ordinary => {}
            }
            if m.ts != 0 && m.ts < cutoff {
                return true;
            }
            if forgotten.contains(&m.id) {
                return true;
            }
            let molt_core::ChannelRef::Topic { name } = &m.channel else {
                return false;
            };
            let Some(life) = lives.get(name) else {
                return false;
            };
            if life.predates(m) {
                return life.since.saturating_add(grace) < now;
            }
            let end = life.expires_at();
            end != 0 && end.saturating_add(grace) < now
        });
        if dropped == 0 {
            return None;
        }
        self.chat = dump.chat.clone();
        self.reaction_seqs.clone_from(&dump.reaction_seqs);
        self.chat_pruned = dump.chat_pruned;
        self.chat_pruned_counts = dump.chat_pruned_counts.clone();
        self.chat_pos = self
            .chat
            .iter()
            .enumerate()
            .map(|(i, m)| (m.id, i))
            .collect();
        // Re-anchor read runs before a snapshot can prune either endpoint.
        if self.read_cursors.keys().any(|k| k.starts_with("seen:")) {
            self.persist_read_cursors();
        }
        // §A.1 C4 (Etappe 4, "share forgetting"): a share whose message is
        // gone is gone with it — both the runtime map and the persistent
        // `prefs.shared_files` sidecar, so a restart cannot resurrect it. The
        // user's own FILE is never touched; what falls is our record that we
        // serve it, after which a download request meets the honest
        // `Refused`/`FileExpired` the read path already produces.
        // …unless a vote pinned it (`persistent_uploads.md` D2): the block
        // outlives the message, and so must the sharer's path to the bytes
        let states = self.files_state();
        let pinned: std::collections::HashSet<String> = states
            .keys()
            .filter(|id| !self.share_gone_in(&states, id))
            .map(|id| id.to_string())
            .collect();
        self.files
            .share_paths
            .retain(|id, _| self.chat_pos.contains_key(id) || pinned.contains(&id.to_string()));
        self.files
            .share_stamps
            .retain(|id, _| self.chat_pos.contains_key(id) || pinned.contains(&id.to_string()));
        if let Some(active) = self.active.as_mut() {
            let before = active.prefs.shared_files.len();
            let live: std::collections::HashSet<String> =
                dump.chat.iter().map(|m| m.id.to_string()).collect();
            active
                .prefs
                .shared_files
                .retain(|id, _| live.contains(id) || pinned.contains(id));
            active
                .prefs
                .shared_file_mtimes
                .retain(|id, _| live.contains(id) || pinned.contains(id));
            if active.prefs.shared_files.len() != before {
                active.handle.set_prefs(active.prefs.clone());
            }
        }
        Some((dump, dropped))
    }

    /// Whether a compaction round is due (F8: daily). Split out so the gate
    /// is unit-testable without a workspace on disk.
    pub(crate) fn compaction_due(&self, now: u64) -> bool {
        self.active.is_some() && now.saturating_sub(self.compacted_at) >= COMPACT_EVERY_SECS
    }

    /// Run one compaction round if it is due (the daily beat rides the
    /// presence tick — no separate ticker, no new `Command`). Trimming the
    /// live state is cheap and happens on the actor; the disk work (snapshot,
    /// key erasure, segment drop) runs on the writer thread through a
    /// blocking call, so it is handed to the blocking pool and never stalls
    /// the actor.
    pub(crate) fn maybe_compact(&mut self, now: u64) {
        if !self.compaction_due(now) || self.compaction_task.as_ref().is_some_and(|job| !job.is_finished()) {
            return;
        }
        self.compacted_at = now;
        self.compact_now(now, false);
    }

    /// One compaction round, unconditionally (the daily beat and the clean
    /// close share it).
    ///
    /// `wait` decides who does the disk work: the daily beat hands it to the
    /// blocking pool so the actor keeps serving commands, while the CLOSE path
    /// must wait — the writer is about to be shut down, and an un-awaited
    /// round would lose the race against `Close` and silently never happen.
    pub(crate) fn compact_now(&mut self, now: u64, wait: bool) {
        let cutoff = self.compaction_cutoff(now);
        let cards = self.retire_decided_cards(cutoff, now);
        let marks = self.compact_marks(now);
        let (dump, dropped) = match self.compact_chat_at(cutoff, now) {
            Some(trimmed) => trimmed,
            // F4b: once pruned, every beat runs the round, or a quiet
            // republic's ack clock would stop and a lurker pin the floor
            None if self.chat_pruned || cards > 0 || marks > 0 => (self.dump(), 0),
            None => return,
        };
        if cards > 0 {
            tracing::info!(cards, cutoff, "decided votes aged out");
        }
        let holding_peers = self.peers_holding_the_log(now);
        let clock = self.ack_clock(now);
        let snapshot = WorkspaceSnapshot {
            version: molt_core::STORAGE_VERSION,
            at_seq: self.next_seq.saturating_sub(1),
            state: dump,
            chain_height: self.chain.head.as_ref().map(|h| h.height),
        };
        let Some(active) = self.active.as_ref() else {
            return;
        };
        let handle = active.handle.clone();
        if dropped > 0 {
            tracing::info!(dropped, cutoff, "compacting the ephemeral log");
        }
        let run = move || {
            let out = handle.compact_blocking(snapshot, holding_peers, clock);
            if out.segments_dropped > 0 {
                tracing::info!(
                    floor = out.floor,
                    segments = out.segments_dropped,
                    "log compaction dropped segments"
                );
            }
        };
        if wait {
            run();
        } else {
            self.compaction_task = Some(tokio::task::spawn_blocking(run));
        }
        // a dropped message must leave the readers' views now, not at the
        // next open — the session push is what makes them re-read
        if dropped > 0 || cards > 0 {
            self.emit_session(molt_core::SessionScope::Full);
        }
    }
}

#[cfg(test)]
mod tests {
    use molt_core::ChatMessage;

    use crate::chain::test_support::{chain_peer_3, wire, Builder};
    use crate::tests::plain_state;

    /// The grace is the whole point of F2: content leaves the READ contract at
    /// the retention window, and only one further window later does it stop
    /// existing. The compaction cutoff must therefore always sit strictly
    /// behind the read cutoff.
    #[test]
    fn the_compaction_cutoff_trails_the_read_filter_by_a_full_grace_window() {
        let st = plain_state();
        let now = 100 * 86_400;
        let window = st.org_effective().retention_days * 86_400;
        assert_eq!(st.compaction_cutoff(now), now - 2 * window);
        assert!(
            st.compaction_cutoff(now) < now - window,
            "physical deletion trails the read filter"
        );
        // and it can never wrap into the future on a young workspace
        assert_eq!(st.compaction_cutoff(10), 0);
    }

    /// A compaction round trims the LIVE state and the snapshot with the same
    /// call, so the two cannot disagree: the dropped messages are gone from
    /// `chat`, from `chat_pos`, and from the shares this node serves, while
    /// everything inside the window is untouched.
    #[test]
    fn compacting_trims_live_state_and_snapshot_together() {
        let mut st = plain_state();
        let old = ChatMessage::text(molt_core::MessageId([1u8; 16]), "petra", "ancient", 100);
        let new = ChatMessage::text(molt_core::MessageId([2u8; 16]), "petra", "recent", 5_000);
        for (seq, m) in [(1u64, old.clone()), (2, new.clone())] {
            st.apply(&molt_core::EventEnvelope { prev_seq: 0,
                seq,
                ts: m.ts,
                by: "petra".to_string(),
                body: molt_core::WorkspaceEvent::Chat(m),
            });
        }
        st.files.share_paths.insert(old.id, std::path::PathBuf::from("/tmp/ancient.pdf"));
        st.files.share_paths.insert(new.id, std::path::PathBuf::from("/tmp/recent.pdf"));

        let (dump, dropped) = st.compact_chat(1_000).expect("something ages out");
        assert_eq!(dropped, 1);
        assert_eq!(dump.chat.len(), 1, "the snapshot carries only the survivor");
        assert_eq!(st.chat.len(), 1, "and so does the live state");
        assert_eq!(st.chat[0].id, new.id);
        assert_eq!(st.chat_pos.get(&new.id), Some(&0), "chat_pos was rebuilt");
        assert!(!st.chat_pos.contains_key(&old.id));
        assert!(st.chat_pruned, "the node is marked pruned (positions are dead)");
        assert_eq!(st.chat_pruned_counts.get("petra").copied(), Some(1));
        assert!(
            !st.files.share_paths.contains_key(&old.id),
            "the dropped message's share is forgotten with it"
        );
        assert!(st.files.share_paths.contains_key(&new.id), "a live share stays");

        // a second round with nothing eligible is a no-op
        assert!(st.compact_chat(1_000).is_none());
    }

    /// A decided card that did not apply (rejected, withdrawn, superseded)
    /// goes at the same cutoff as its discussion; a late re-serve of it is
    /// refused instead of reopening the vote. Open and applied cards stay.
    #[test]
    fn a_decided_card_goes_with_its_discussion_and_stays_gone() {
        use molt_core::{ProposalState, Surface};
        let mut st = plain_state();
        let card = |state, declined_at| molt_core::ProposalRecord {
            state,
            declined_at,
            ..molt_core::ProposalRecord::new(Surface::Memory, serde_json::json!({"op": "add_note", "title": "t"}), "petra".into())
        };
        st.proposals.insert(1, card(ProposalState::Rejected, 100));
        st.proposals.insert(2, card(ProposalState::Rejected, 5_000));
        st.proposals.insert(3, card(ProposalState::Proposed, 0));
        st.proposals.insert(4, card(ProposalState::Applied, 0));
        st.proposals.insert(5, card(ProposalState::Rejected, 0));
        st.next_id = 6;
        assert_eq!(st.retire_decided_cards(1_000, 2_000), 1);
        let mut left: Vec<u64> = st.proposals.keys().copied().collect();
        left.sort_unstable();
        assert_eq!(left, vec![2, 3, 4, 5], "only the old decided card goes");
        assert_eq!(st.proposals[&5].declined_at, 2_000, "an unstamped one starts its clock now");
        assert_eq!(st.dump().retired_proposals, vec![1], "the snapshot remembers it");
        let again = st.receive_proposed(1, Surface::Memory, serde_json::json!({"op": "add_note", "title": "t"}), "petra");
        assert!(!again && !st.proposals.contains_key(&1), "a late re-serve does not reopen it");
        assert!(!st.decline_would_shed(1, "petra"), "accepted, so it is acked and not resent");
        assert_eq!(st.register_decline(1, "petra", 9_000, 0, ""), crate::proposals::DeclineOutcome::Known, "no park");
        assert_eq!(st.register_withdraw(1, "petra", 9_000), crate::proposals::WithdrawOutcome::Ignored, "no park");
        assert!(!st.receive_approval(1, "petra", 1, "ab") && !st.chain.pending_sigs.contains_key(&1), "no vote kept");
        let mut restored = plain_state();
        restored.restore_dump(st.dump());
        assert!(!restored.receive_proposed(1, Surface::Memory, serde_json::json!({"op": "add_note", "title": "t"}), "petra"));
    }

    /// Etappe 4 (§A.1 C4): the share record of a dropped message falls with
    /// it in the PERSISTENT sidecar too, not just in the runtime map — a
    /// restart must not resurrect a share whose message no longer exists. The
    /// user's own file is never touched; what goes is our record of serving
    /// it, after which a download meets the honest refusal the read path
    /// already produces.
    #[test]
    fn compaction_forgets_the_dropped_shares_in_the_prefs_sidecar() {
        let tmp = tempfile::tempdir().expect("tmp");
        let seed =
            molt_storage::seed_entropy(&molt_storage::generate_seed_phrase().expect("phrase"))
                .expect("entropy");
        let genesis = molt_core::EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 10,
            by: "me".to_string(),
            body: molt_core::WorkspaceEvent::Founded {
                name: "Compaction".to_string(),
                rule_m: 1,
                rule_n: 1,
                member: "me".to_string(),
                roster: vec!["me".to_string()],
                identities: Vec::new(),
                attestations: Vec::new(),
                republic_id: String::new(),
                agenda: String::new(),
                relays: Vec::new(),
                features: None,
            },
        };
        let ws = molt_storage::create_workspace(tmp.path(), &seed, &genesis).expect("create");
        let dir = ws.dir().to_path_buf();
        let mut st = plain_state();
        let old = ChatMessage::text(molt_core::MessageId([1u8; 16]), "me", "ancient", 100);
        let new = ChatMessage::text(molt_core::MessageId([2u8; 16]), "me", "recent", 5_000);
        st.apply(&molt_core::EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 10,
            by: "me".to_string(),
            body: genesis.body.clone(),
        });
        for (seq, m) in [(2u64, old.clone()), (3, new.clone())] {
            st.apply(&molt_core::EventEnvelope { prev_seq: 0,
                seq,
                ts: m.ts,
                by: "me".to_string(),
                body: molt_core::WorkspaceEvent::Chat(m),
            });
        }
        let mut prefs = molt_core::WorkspacePrefs::default();
        prefs.shared_files.insert(old.id.to_string(), "/tmp/ancient.pdf".to_string());
        prefs.shared_files.insert(new.id.to_string(), "/tmp/recent.pdf".to_string());
        st.active = Some(crate::ActiveStorage {
            id: "w-compact".to_string(),
            dir,
            prefs,
            handle: molt_storage::start_writer(ws),
        });

        st.compact_chat(1_000).expect("something ages out");
        let live = &st.active.as_ref().expect("active").prefs.shared_files;
        assert!(!live.contains_key(&old.id.to_string()), "the dropped share is forgotten");
        assert!(live.contains_key(&new.id.to_string()), "the live share stays");
        st.active.take().expect("active").handle.close(None);
    }

    /// F4: a peer that is merely quiet still pins the log; one that has been
    /// out of contact past the peer grace does not — it catches up over the
    /// chain instead of freezing every segment on every node forever.
    #[test]
    fn only_peers_past_the_grace_stop_holding_the_log() {
        let mut st = plain_state();
        let now = 100 * 86_400;
        let window = st.org_effective().retention_days * 86_400;
        let roster = vec!["me".to_string(), "quiet".to_string(), "gone".to_string()];
        st.replica = Some(crate::ReplicaState {
            member: "me".to_string(),
            roster: roster.clone(),
            rule_m: 2,
            ..Default::default()
        });
        let id = "w-compact".to_string();
        st.session.active_workspace = id.clone();
        let mut entry = molt_core::WorkspaceInfo {
            id,
            name: "Compaction".to_string(),
            detail: "2-of-3".to_string(),
            synced: true,
            state: 0,
            last_sync_min: 0,
            sync_queue: 0,
            s3: false,
            size_kib: 0,
            last_backup_min: molt_core::WorkspaceInfo::NEVER,
            backup_checked_min: molt_core::WorkspaceInfo::NEVER,
            backup_copies: 0,
            backup_error: String::new(),
            has_seed: false,
            dao_key: false,
            net: "none".to_string(),
            encrypted: false,
            restored: false,
            members: molt_core::roster_members(&roster, now, |_| molt_core::MemberInfo::NEVER),
            agenda: String::new(),
        };
        for m in &mut entry.members {
            m.last_seen = match m.name.as_str() {
                "quiet" => now - window,     // inside the grace
                "gone" => now - 3 * window,  // past it
                _ => now,
            };
        }
        st.session.workspaces.push(entry);
        let holding = st.peers_holding_the_log(now);
        assert!(holding.contains(&"quiet".to_string()), "a merely quiet peer still holds");
        assert!(!holding.contains(&"gone".to_string()), "the long-gone peer is released");
        assert!(!holding.contains(&st.member()), "our own cursor never holds us back");
    }

    /// F4b: the ack grace is two retention windows, and a gap longer than
    /// one window is not charged to the peer.
    #[test]
    fn the_ack_grace_is_two_windows_and_one_window_of_absence() {
        let st = plain_state();
        let window = st.org_effective().retention_days * 86_400;
        let clock = st.ack_clock(42);
        assert_eq!(clock.now, 42);
        assert_eq!(clock.stall_secs, 2 * window);
        assert_eq!(clock.absence_secs, window);
    }

    /// F4b: the daily beat itself is never our absence, even at the
    /// shortest retention (1 day), or a lurker would never be charged.
    #[test]
    fn the_daily_beat_is_never_absence() {
        let jitter = 3_600;
        for days in [1, 2, 7, 365] {
            let clock = super::ack_clock_for(days * 86_400, 42);
            assert!(
                clock.absence_secs > super::COMPACT_EVERY_SECS + jitter,
                "retention {days}d"
            );
            assert!(clock.stall_secs >= clock.absence_secs, "retention {days}d");
        }
    }

    /// F4b (audit #32 follow-up): once content has been pruned, the round
    /// runs on every daily beat even when nothing new expires, so a
    /// lurker's stall clock keeps running in a quiet republic.
    #[test]
    fn a_quiet_republic_still_runs_the_daily_ack_round() {
        const DAY: u64 = 86_400;
        let tmp = tempfile::tempdir().expect("tmp");
        let seed =
            molt_storage::seed_entropy(&molt_storage::generate_seed_phrase().expect("phrase"))
                .expect("entropy");
        let genesis = molt_core::EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 10,
            by: "me".to_string(),
            body: molt_core::WorkspaceEvent::Founded {
                name: "Compaction".to_string(),
                rule_m: 1,
                rule_n: 1,
                member: "me".to_string(),
                roster: vec!["me".to_string()],
                identities: Vec::new(),
                attestations: Vec::new(),
                republic_id: String::new(),
                agenda: String::new(),
                relays: Vec::new(),
                features: None,
            },
        };
        let ws = molt_storage::create_workspace(tmp.path(), &seed, &genesis).expect("create");
        let dir = ws.dir().to_path_buf();
        let mut st = plain_state();
        st.apply(&genesis);
        let t0 = 100 * DAY;
        let old = ChatMessage::text(molt_core::MessageId([1u8; 16]), "me", "ancient", t0);
        st.apply(&molt_core::EventEnvelope { prev_seq: 0,
            seq: 2,
            ts: t0,
            by: "me".to_string(),
            body: molt_core::WorkspaceEvent::Chat(old),
        });
        st.next_seq = 3;
        let roster = vec!["me".to_string(), "lurker".to_string()];
        st.replica = Some(crate::ReplicaState {
            member: "me".to_string(),
            roster: roster.clone(),
            rule_m: 1,
            ..Default::default()
        });
        let id = "w-compact".to_string();
        st.session.active_workspace = id.clone();
        st.session.workspaces.push(molt_core::WorkspaceInfo {
            id: id.clone(),
            name: "Compaction".to_string(),
            detail: "1-of-2".to_string(),
            synced: true,
            state: 0,
            last_sync_min: 0,
            sync_queue: 0,
            s3: false,
            size_kib: 0,
            last_backup_min: molt_core::WorkspaceInfo::NEVER,
            backup_checked_min: molt_core::WorkspaceInfo::NEVER,
            backup_copies: 0,
            backup_error: String::new(),
            has_seed: false,
            dao_key: false,
            net: "none".to_string(),
            encrypted: false,
            restored: false,
            members: molt_core::roster_members(&roster, t0, |_| molt_core::MemberInfo::NEVER),
            agenda: String::new(),
        });
        st.active = Some(crate::ActiveStorage {
            id,
            dir: dir.clone(),
            prefs: molt_core::WorkspacePrefs::default(),
            handle: molt_storage::start_writer(ws),
        });

        let first = t0 + 15 * DAY;
        let last = first + 20 * DAY;
        let mut now = first;
        while now <= last {
            for m in &mut st.session.workspaces[0].members {
                m.last_seen = now;
            }
            st.compact_now(now, true);
            now += DAY;
        }
        st.active.take().expect("active").handle.close(None);

        let (reopened, _) = molt_storage::open_workspace(&dir).expect("reopen");
        let seen = reopened.read_transport_state().ack_progress["lurker"];
        assert_eq!(seen.checked, last, "every daily beat ran the round");
        assert_eq!(seen.since, first, "a daily beat is not our absence");
    }

    const DAY: u64 = 86_400;
    const SEATS: [&str; 3] = ["petra", "walter", "dora"];

    fn org(id: u64, op: &str, days: &str) -> molt_core::ChainChange {
        molt_core::ChainChange::Applied {
            proposal_id: id,
            surface: molt_core::Surface::Organization,
            payload: serde_json::json!({ "op": op, "value": days }),
        }
    }

    /// `from` shows the held block at `height` (a catch-up request sample).
    fn report(st: &mut crate::State, b: &Builder, from: &str, seq: u64, height: u64) {
        let block = st.chain.blocks.iter().find(|x| x.height == height).expect("held").clone();
        let hash = crate::chain::block_hash(&b.republic_id, &block);
        let known = vec![molt_core::HeightHash { height, hash }];
        wire(st, from, seq, molt_core::WorkspaceEvent::chain_request(height + 1, known));
    }

    fn chat_at(st: &mut crate::State, ts: u64) {
        let m = ChatMessage::text(molt_core::MessageId([7u8; 16]), "petra", "old", ts);
        st.apply(&molt_core::EventEnvelope { prev_seq: 0, seq: 1, ts, by: "petra".to_string(), body: molt_core::WorkspaceEvent::Chat(m) });
    }

    /// Walter holds `op = first` at 1 (final) and `op = second` at 2 (not
    /// final); the returned rival displaces the block at 2.
    fn walter(op: &str, first: &str, second: &str) -> (crate::State, Builder, molt_core::ChainBlock) {
        let mut b = Builder::new(&SEATS, 2);
        b.commit(org(1, op, first), &["petra", "walter"]);
        let mine = b.seal(2, org(2, op, second), &["petra", "walter"]);
        let rid = b.republic_id.clone();
        let rival = (3..)
            .map(|id| b.seal(2, org(id, "set_charter", &format!("rival {id}")), &["petra", "dora"]))
            .find(|y| crate::chain::block_hash(&rid, y) < crate::chain::block_hash(&rid, &mine))
            .expect("a winning rival");
        b.push(mine);
        let mut st = chain_peer_3("walter", &b);
        report(&mut st, &b, "petra", 1, 2);
        report(&mut st, &b, "dora", 1, 1);
        assert_eq!(st.final_height(), 1, "the block at 2 is not final");
        (st, b, rival)
    }

    /// G4 keystone (`docs_archive/chain/effect_gate_plan.md` E-R): a shorter chat
    /// retention whose block is displaced never drops chat older than the
    /// old window.
    #[test]
    fn a_displaced_shorter_retention_never_drops_chat_older_than_the_old_window() {
        let (mut st, _b, rival) = walter("set_chat_retention", "365", "1");
        assert_eq!(st.org_effective().retention_days, 1, "the read filter follows the head");
        let now = 1_000 * DAY;
        chat_at(&mut st, now - 10 * DAY);
        assert_eq!(st.compaction_cutoff(now), now - 2 * 365 * DAY, "the final window holds");
        assert!(st.compact_chat_at(st.compaction_cutoff(now), now).is_none(), "nothing dropped");
        st.receive_block_from("petra", rival);
        assert_eq!(st.org_effective().retention_days, 365, "displaced");
        assert_eq!(st.chat.len(), 1, "the chat survived the displaced block");
    }

    /// The same for the thread window: a not-final shorter one keeps the grace.
    #[test]
    fn a_shorter_thread_retention_waits_for_final() {
        let (st, _b, _) = walter("set_thread_retention", "30", "1");
        assert_eq!(st.org_effective().thread_retention_days, 1);
        assert_eq!(st.compaction_windows(), (molt_core::default_chat_retention_days(), 30));
    }

    /// A topic message 5 days old: its thread ended under a 1-day window.
    fn ended_thread_message(st: &mut crate::State, now: u64) {
        let ts = now - 5 * DAY;
        let m = ChatMessage::text(molt_core::MessageId([8u8; 16]), "petra", "t", ts)
            .with_channel(molt_core::ChannelRef::Topic { name: "t".into() });
        st.apply(&molt_core::EventEnvelope { prev_seq: 0, seq: 2, ts, by: "petra".to_string(), body: molt_core::WorkspaceEvent::Chat(m) });
    }

    #[test]
    fn a_not_final_shorter_thread_window_keeps_an_ended_threads_message() {
        let (mut st, _b, _) = walter("set_thread_retention", "30", "1");
        let now = crate::now_secs();
        ended_thread_message(&mut st, now);
        assert!(st.compact_chat_at(1, now).is_none(), "the thread grace is the final one");
        assert_eq!(st.chat.len(), 1);
    }

    #[test]
    fn a_not_final_shorter_thread_window_keeps_the_forget_mark() {
        let (mut st, _b, _) = walter("set_thread_retention", "30", "1");
        let now = crate::now_secs();
        ended_thread_message(&mut st, now);
        st.forgotten_threads.insert("t".to_string(), molt_core::MessageId([8u8; 16]));
        st.persist_forgotten_threads();
        assert!(st.forgotten_threads.contains_key("t"), "the mark outlives a window that is not final");
    }

    #[test]
    fn a_not_final_shorter_retention_keeps_the_peer_and_ack_graces() {
        let (mut st, _b, _) = walter("set_chat_retention", "365", "1");
        let now = 1_000 * DAY;
        let roster = st.roster();
        st.session.active_workspace = "w".to_string();
        let mut info = workspace_info("w", &roster, now);
        for m in &mut info.members {
            m.last_seen = if m.name == "dora" { now - 10 * DAY } else { now };
        }
        st.session.workspaces.push(info);
        assert!(st.peers_holding_the_log(now).contains(&"dora".to_string()), "inside 2 x 365 days");
        assert_eq!(st.ack_clock(42).stall_secs, 2 * 365 * DAY);
    }

    /// A share unpersisted 3 days ago, `share_paths` holding the sharer's
    /// path, and one ancient message so a compaction round runs.
    fn unpersisted_share(st: &mut crate::State, now: u64) -> molt_core::MessageId {
        let id = molt_core::MessageId([9u8; 16]);
        let block = |op: &str| serde_json::json!({
            "op": op, "id": id.to_string(), "by": "walter", "name": "a.bin", "kind": "BIN",
            "size": 5, "checksum": "ab".repeat(32), "shared_ts": now - 10 * DAY, "at": now - 3 * DAY
        });
        let files = st.applied.entry(molt_core::Surface::Files).or_default();
        files.push((None, block("persist")));
        files.push((None, block("unpersist")));
        st.files.share_paths.insert(id, std::path::PathBuf::from("/tmp/a.bin"));
        chat_at(st, 100);
        id
    }

    /// Review G4 #1: share expiry that deletes reads the final window too.
    #[test]
    fn a_displaced_shorter_retention_never_drops_an_unpersisted_share() {
        let (mut st, _b, rival) = walter("set_chat_retention", "365", "1");
        let now = crate::now_secs();
        let id = unpersisted_share(&mut st, now);
        assert!(!st.mirror_job_gone(&st.files_state(), &st.files_state_final(), &id.to_string()), "the mirror keeps its pieces");
        st.compact_chat_at(st.compaction_cutoff(now), now).expect("the ancient message drops");
        assert!(st.files.share_paths.contains_key(&id), "the sharer keeps its path");
        st.receive_block_from("petra", rival);
        assert!(!st.mirror_job_gone(&st.files_state(), &st.files_state_final(), &id.to_string()));
    }

    #[test]
    fn a_final_shorter_retention_ends_an_unpersisted_share() {
        let (mut st, b, _) = walter("set_chat_retention", "365", "1");
        report(&mut st, &b, "dora", 2, 2);
        let now = crate::now_secs();
        let id = unpersisted_share(&mut st, now);
        assert!(st.mirror_job_gone(&st.files_state(), &st.files_state_final(), &id.to_string()));
        st.compact_chat_at(st.compaction_cutoff(now), now).expect("the ancient message drops");
        assert!(!st.files.share_paths.contains_key(&id));
    }

    fn workspace_info(id: &str, roster: &[String], now: u64) -> molt_core::WorkspaceInfo {
        molt_core::WorkspaceInfo {
            id: id.to_string(),
            name: "Compaction".to_string(),
            detail: String::new(),
            synced: true,
            state: 0,
            last_sync_min: 0,
            sync_queue: 0,
            s3: false,
            size_kib: 0,
            last_backup_min: molt_core::WorkspaceInfo::NEVER,
            backup_checked_min: molt_core::WorkspaceInfo::NEVER,
            backup_copies: 0,
            backup_error: String::new(),
            has_seed: false,
            dao_key: false,
            net: "none".to_string(),
            encrypted: false,
            restored: false,
            members: molt_core::roster_members(roster, now, |_| molt_core::MemberInfo::NEVER),
            agenda: String::new(),
        }
    }

    #[test]
    fn a_final_shorter_retention_takes_effect() {
        let (mut st, b, _) = walter("set_chat_retention", "365", "1");
        report(&mut st, &b, "dora", 2, 2);
        assert_eq!(st.final_height(), 2);
        let now = 1_000 * DAY;
        chat_at(&mut st, now - 10 * DAY);
        assert_eq!(st.compaction_cutoff(now), now - 2 * DAY);
        let (_, dropped) = st.compact_chat_at(st.compaction_cutoff(now), now).expect("dropped");
        assert_eq!(dropped, 1);
    }

    /// Field run v0.1.6: a retention that took effect is not widened again
    /// nor listed when a seat's new incarnation has not reported yet.
    #[test]
    fn a_final_shorter_retention_stays_in_effect_across_a_new_incarnation() {
        let (mut st, b, _) = walter("set_chat_retention", "365", "1");
        report(&mut st, &b, "dora", 2, 2);
        assert!(waiting(&st).is_empty());
        st.reset_peer_accept_window(&"dora".to_string());
        assert!(waiting(&st).is_empty(), "not listed again");
        let now = 1_000 * DAY;
        assert!(st.compaction_cutoff(now) < now - 2 * DAY, "the cut waits for the new device: wider");
        report(&mut st, &b, "dora", 1, 2);
        assert_eq!(st.compaction_cutoff(now), now - 2 * DAY, "its report: the short window again");
    }

    /// Review lane H round 3: with the reached F at the head, a fork open
    /// keeps the physical cut at the longer window.
    #[test]
    fn a_fork_open_keeps_the_longer_window_although_r_is_at_the_head() {
        let (mut st, b, _) = walter("set_chat_retention", "365", "1");
        report(&mut st, &b, "dora", 2, 2);
        let now = 1_000 * DAY;
        assert_eq!(st.compaction_cutoff(now), now - 2 * DAY);
        let other = b.seal_on(3, &"cd".repeat(32), org(9, "set_name", "other"), &["petra", "dora"]);
        wire(&mut st, "dora", 3, molt_core::WorkspaceEvent::Committed(other));
        assert!(st.chain.diverged.contains_key("dora"));
        assert_eq!(st.final_height(), 2, "status keeps R");
        assert!(st.compaction_cutoff(now) < now - 2 * DAY, "the cut uses a longer window");
    }

    #[test]
    fn a_longer_retention_takes_effect_at_once() {
        let (mut st, _b, _) = walter("set_chat_retention", "1", "365");
        let now = 1_000 * DAY;
        chat_at(&mut st, now - 10 * DAY);
        assert_eq!(st.compaction_cutoff(now), now - 2 * 365 * DAY);
        assert!(st.compact_chat_at(st.compaction_cutoff(now), now).is_none());
        assert_eq!(st.chat.len(), 1);
    }

    fn waiting(st: &crate::State) -> Vec<(molt_core::GatedEffect, String, u64)> {
        st.effects_waiting().into_iter().map(|e| (e.effect, e.id, e.height)).collect()
    }

    /// G6: a shorter window above `F` waits and is listed, a release leaves
    /// it (it would drop chat a fork may still want); final, it is not.
    #[test]
    fn a_shorter_retention_waits_and_is_never_released() {
        use molt_core::GatedEffect as E;
        let (mut st, b, _) = walter("set_thread_retention", "30", "1");
        assert_eq!(waiting(&st), vec![(E::Retention, "2".to_string(), 2)]);
        match st.handle(molt_core::Command::ReleaseEffects).expect("release") {
            molt_core::Reply::Released { count } => assert_eq!(count, 0),
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(st.compaction_windows().1, 30, "the final window still holds");
        assert_eq!(waiting(&st).len(), 1);
        report(&mut st, &b, "dora", 2, 2);
        assert!(waiting(&st).is_empty(), "final");
    }

    /// A longer window applies at once: nothing waits; nor for a displaced one.
    #[test]
    fn a_longer_or_displaced_retention_is_not_pending() {
        let (st, _b, _) = walter("set_chat_retention", "1", "365");
        assert!(waiting(&st).is_empty());
        let (mut st, _b, rival) = walter("set_chat_retention", "365", "1");
        assert_eq!(waiting(&st).len(), 1);
        st.receive_block_from("petra", rival);
        assert!(waiting(&st).is_empty(), "displaced");
    }

    #[test]
    fn only_one_background_compaction_waits_for_the_writer() {
        let rt = tokio::runtime::Builder::new_current_thread().max_blocking_threads(1).build().expect("runtime");
        let roster = ["a", "b", "c"];
        let b = Builder::new(&roster, 2);
        let (mut st, _tmp, _) = crate::tests::stored_chain_signer(&b, "a", &roster);
        let handle = st.active.as_ref().expect("active").handle.clone();
        st.chat_pruned = true;
        rt.block_on(async {
            let held = handle.__hold_writer();
            st.maybe_compact(DAY);
            let first = st.compaction_task.as_ref().expect("started").id();
            st.maybe_compact(2 * DAY);
            st.maybe_compact(3 * DAY);
            assert_eq!(st.compaction_task.as_ref().expect("pending").id(), first);
            let last = st.compacted_at;
            drop(held);
            // The one blocking worker has returned from every job ahead of this one.
            tokio::task::spawn_blocking(|| {}).await.expect("drain");
            assert_eq!(last, DAY, "later ticks must leave the next round due");
            st.maybe_compact(3 * DAY);
            assert_eq!(st.compacted_at, 3 * DAY);
            st.compaction_task.take().expect("started again").await.expect("second round");
        });
        handle.close(None);
    }

    /// The daily gate (F8): without an open workspace nothing runs at all, and
    /// a round that just ran is not repeated until the day is up.
    #[test]
    fn the_daily_gate_holds() {
        let mut st = plain_state();
        assert!(!st.compaction_due(super::COMPACT_EVERY_SECS * 5), "no workspace, no round");
        st.compacted_at = 1_000;
        assert!(!st.compaction_due(1_000 + super::COMPACT_EVERY_SECS - 1));
    }
}
