// SPDX-License-Identifier: GPL-3.0-or-later

//! Receipts, the card counts and the re-seal (plan stage S3c, spec §7).
//!
//! A holder checks its share and the held payload once both are here and
//! reports `verified` or `complaint`; every member keeps the reports
//! last-wins per holder in `TransportState.vault_status`. They are status,
//! never consensus: the chain does not see them and a restored member
//! re-collects them from the re-sends on start.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use molt_core::vault::{
    secret_id, SecretHex, SecretText, VaultComplaintStatus, VaultComplaintView, VaultDeposit,
    VaultDepositState, VaultOp, VaultReceipt, VaultRefusal, VaultRevealOutcome, VaultStatusStore,
    VaultView,
};
use molt_core::{Command, MemberId, MoltError, ProposalState, Reply, SessionScope, Surface};
use molt_net::vault_frames::{VaultFrame, VaultReceiptFrame, VaultVerdict, VAULT_V};

#[path = "complaint.rs"]
pub(crate) mod complaint;

/// The lab switch (feature `vault-lab`).
pub(crate) const LAB_ENV: &str = "MOLT_VAULT_LAB_COMPLAIN";

/// Own receipts and reveals go out again this often (and at every start).
const RESEND_SECS: u64 = 60 * 60;

/// Resent frames queued per beat, well under the group's control queue.
const RESEND_BATCH: usize = 16;

/// A receipt for a deposit not seen here yet is kept only while the store
/// names fewer versions than this.
const UNKNOWN_MAX: usize = 256;

/// Whether the lab switch is on for this env value: only with the
/// feature compiled in.
pub(crate) fn lab_complain_from(value: Option<&str>) -> bool {
    cfg!(feature = "vault-lab") && value == Some("1")
}

/// Read once at spawn.
pub(crate) fn lab_complain_at_spawn() -> bool {
    lab_complain_from(std::env::var(LAB_ENV).ok().as_deref())
}

/// The handle-reachable dishonesty seams (plan S3c step 6, step 7).
#[derive(Default)]
pub(crate) struct LabSeams {
    /// This holder's receipt reports `complaint` whatever its check says.
    pub(crate) complain: AtomicBool,
    /// This depositor's reveals carry a wrong share.
    pub(crate) lie_on_reveal: AtomicBool,
    /// `(name, kind, text, holder)` to seal with a bad share for `holder`.
    bad_share: Mutex<Vec<(String, String, SecretText, MemberId)>>,
}

impl LabSeams {
    pub(crate) fn stage_bad_share(&self, name: &str, kind: &str, text: &str, holder: &str) {
        if let Ok(mut b) = self.bad_share.lock() {
            b.push((name.to_string(), kind.to_string(), SecretText(text.to_string()), holder.to_string()));
        }
    }

    fn take_bad_share(&self) -> Vec<(String, String, SecretText, MemberId)> {
        self.bad_share.lock().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default()
    }
}

/// The receipt plane of the open workspace. Holds shares (buffered
/// reveals, the seam's bad deal): no `Debug`.
#[derive(Default)]
pub(crate) struct ReceiptRuntime {
    /// Receipts and decided reveals (`TransportState.vault_status`).
    pub(crate) status: VaultStatusStore,
    /// This seat's own check per `secret_id`, this incarnation, with the
    /// digest of the record checked: `secret_id` does not cover the shares.
    pub(crate) checked: BTreeMap<String, ([u8; 32], bool)>,
    /// When own receipts and reveals were last re-sent (0 = next tick).
    pub(crate) resent_at: u64,
    /// A resend round in progress, and the last frame it queued.
    resending: bool,
    resend_cursor: Option<Resend>,
    /// The anchor height the store was last pruned at.
    pub(crate) pruned_at: Option<u64>,
    /// Ended deposits whose journal is still held, with the height that
    /// must be final before it goes (`initial::settle_ended`).
    pub(crate) ending: BTreeMap<String, u64>,
    /// Reveals for a deposit not seen here yet.
    pub(crate) early: complaint::EarlyReveals,
    /// The seam's bad shares, by `(secret_id, holder)`.
    pub(crate) bad_dealt: BTreeMap<(String, MemberId), zeroize::Zeroizing<[u8; 32]>>,
    /// Tests: a control queue with `room` free slots instead of the group.
    #[cfg(test)]
    pub(crate) test_queue: Option<TestQueue>,
}

/// The test stand-in for the group runtime's control queue.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestQueue {
    pub(crate) room: usize,
    pub(crate) sent: Vec<VaultFrame>,
}

impl ReceiptRuntime {
    /// The runtime of a workspace just opened.
    pub(crate) fn loaded(status: VaultStatusStore) -> Self {
        Self { status, ..Self::default() }
    }
}

fn record_digest(republic_id: &str, dep: &VaultDeposit) -> [u8; 32] {
    use sha2::Digest as _;
    sha2::Sha256::digest(molt_core::vault::deposit_signing_bytes(republic_id, dep)).into()
}

/// One resent frame; the order is the round's order.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Resend {
    Receipt(String),
    Reveal(String, MemberId),
}

/// Every deposit known here: each committed version above the anchor and
/// each open deposit card, by `secret_id`.
pub(crate) fn known_deposits(st: &crate::State) -> BTreeMap<String, VaultDeposit> {
    let rid = st.republic_id();
    let mut out: BTreeMap<String, VaultDeposit> =
        st.vault_state().versions.into_iter().map(|(sid, v)| (sid, v.deposit)).collect();
    for p in st.proposals.values() {
        if p.surface != Surface::Vault || p.state != ProposalState::Proposed || p.withdrawn {
            continue;
        }
        if let Ok(VaultOp::Deposit(dep)) = serde_json::from_value::<VaultOp>(p.payload.clone()) {
            out.entry(secret_id(&rid, &dep)).or_insert(dep);
        }
    }
    out
}

/// The known deposits that are current or pending: replaced versions get
/// no more receipts or reveals.
pub(super) fn live_deposits(st: &crate::State) -> BTreeMap<String, VaultDeposit> {
    let vs = st.vault_state();
    let mut known = known_deposits(st);
    known.retain(|sid, _| vs.is_current(sid) || !vs.versions.contains_key(sid));
    known
}

pub(crate) fn known_deposit(st: &crate::State, sid: &str) -> Option<VaultDeposit> {
    known_deposits(st).remove(sid)
}

/// Publish one vault frame on the group.
pub(crate) fn publish(st: &mut crate::State, frame: &VaultFrame) -> bool {
    #[cfg(test)]
    if let Some(q) = st.vault_rx.test_queue.as_mut() {
        if q.room == 0 {
            return false;
        }
        q.room -= 1;
        q.sent.push(frame.clone());
        return true;
    }
    st.group_net.as_ref().is_some_and(|g| g.handle.publish_control(frame.to_frame()))
}

/// Whether frames can go out at all.
fn online(st: &crate::State) -> bool {
    #[cfg(test)]
    if st.vault_rx.test_queue.is_some() {
        return true;
    }
    st.group_net.is_some()
}

/// Write the store back; the writer queue keeps the order, and its own
/// message keeps a supervisor's stale clone from writing it over.
pub(crate) fn persist(st: &mut crate::State) {
    if let Some(active) = st.active.as_ref() {
        active.handle.save_vault_status(st.vault_rx.status.clone());
    }
}

fn send_receipt(st: &mut crate::State, sid: &str, verified: bool, rev: u64) -> bool {
    let frame = VaultFrame::Receipt(VaultReceiptFrame {
        v: VAULT_V,
        by: st.member(),
        secret_id: sid.to_string(),
        verdict: if verified { VaultVerdict::Verified } else { VaultVerdict::Complaint },
        rev,
    });
    publish(st, &frame)
}

/// Record and send this holder's own verdict; the revision moves only
/// when the verdict does. An unchanged receipt is left to the resend
/// round. Returns whether the store changed.
fn record_own(st: &mut crate::State, sid: &str, verified: bool) -> bool {
    let me = st.member();
    let now = crate::now_secs();
    let slot = st.vault_rx.status.receipts.entry(sid.to_string()).or_default();
    let rev = match slot.get(&me) {
        Some(r) if r.verified == verified => return false,
        Some(r) => now.max(r.rev.saturating_add(1)),
        None => now.max(1),
    };
    slot.insert(me, VaultReceipt { verified, rev });
    if verified {
        st.files.vault.retired_at = None;
    }
    send_receipt(st, sid, verified, rev);
    tracing::info!(secret_id = %sid, verified, "vault: receipt");
    true
}

/// Check every deposit this holder has not checked yet whose payload is
/// here (spec §7 (a) and (b)); a seat without its seed stays silent.
fn sweep(st: &mut crate::State) {
    let Some(ctx) = st.vault_ctx() else {
        return;
    };
    let sk = st.vault_seed.as_ref().map(|seed| molt_vault::vault_keypair(seed).0);
    let me = st.member();
    let rid = st.republic_id();
    let complain = st.vault_seams.lab.complain.load(Ordering::SeqCst);
    let mut changed = false;
    for (sid, dep) in live_deposits(st) {
        let record = record_digest(&rid, &dep);
        if dep.depositor == me
            || !dep.holders.contains(&me)
            || st.vault_rx.checked.get(&sid).is_some_and(|(r, _)| *r == record)
            || !st.vault_payload_held(&sid)
        {
            continue;
        }
        let ok = if dep.protected_at.is_some() {
            if super::initial::share(st, &dep, &sid).is_none() { continue; }
            true
        } else {
            let Some(sk) = &sk else { continue };
            molt_vault::check_my_share(&dep, &rid, &ctx, &me, sk).is_ok()
        };
        st.vault_rx.checked.insert(sid.clone(), (record, ok));
        if !ok {
            tracing::warn!(secret_id = %sid, depositor = %dep.depositor, "vault: own share fails");
        }
        changed |= record_own(st, &sid, ok && !complain);
    }
    if changed {
        persist(st);
        st.emit_session(SessionScope::Full);
    }
}

/// A deposit (pending or committed) appeared: check, send the receipt,
/// decide the reveals that came first.
pub(crate) fn on_deposit(st: &mut crate::State, secret_id: &str) {
    super::initial::on_deposit(st, secret_id);
    sweep(st);
    complaint::replay_early(st, secret_id);
}

/// A payload became held here: check what it completes.
pub(crate) fn on_payload_held(st: &mut crate::State) {
    sweep(st);
}

/// The presence beat: check, prune after a cut, and re-send own receipts
/// and reveals at start and every [`RESEND_SECS`].
pub(crate) fn tick(st: &mut crate::State, now: u64) {
    if !st.is_vault_republic() {
        return;
    }
    sweep(st);
    super::grant::sweep(st, now);
    let anchor = st.chain.checkpoint_blob.as_ref().map(|b| b.upto);
    if anchor.is_some() && anchor != st.vault_rx.pruned_at && prune_at_cut(st) {
        st.vault_rx.pruned_at = anchor;
    }
    let due = st.vault_rx.resent_at == 0 || now.saturating_sub(st.vault_rx.resent_at) >= RESEND_SECS;
    if !online(st) || !(due || st.vault_rx.resending) {
        return;
    }
    st.vault_rx.resending = true;
    let known = live_deposits(st);
    let cursor = st.vault_rx.resend_cursor.clone();
    let rest = resend_items(st, &known).into_iter().filter(|i| cursor.as_ref().map_or(true, |c| i > c));
    for (queued, item) in rest.enumerate() {
        // a full queue or a spent batch: the next beat resumes here
        if queued == RESEND_BATCH || !resend_one(st, &known, &item) {
            return;
        }
        st.vault_rx.resend_cursor = Some(item);
    }
    st.vault_rx.resending = false;
    st.vault_rx.resend_cursor = None;
    st.vault_rx.resent_at = now.max(1);
}

/// This seat's receipts and reveals for the live deposits, in round order.
fn resend_items(st: &crate::State, known: &BTreeMap<String, VaultDeposit>) -> Vec<Resend> {
    let me = st.member();
    let mut items: Vec<Resend> = st
        .vault_rx
        .status
        .receipts
        .iter()
        .filter(|(sid, by)| by.contains_key(&me) && known.contains_key(*sid))
        .map(|(sid, _)| Resend::Receipt(sid.clone()))
        .collect();
    items.extend(complaint::reveals_to_resend(st, known).into_iter().map(|(sid, h)| Resend::Reveal(sid, h)));
    items.sort();
    items
}

fn resend_one(st: &mut crate::State, known: &BTreeMap<String, VaultDeposit>, item: &Resend) -> bool {
    match item {
        Resend::Receipt(sid) => {
            let me = st.member();
            match st.vault_rx.status.receipts.get(sid).and_then(|by| by.get(&me)).cloned() {
                Some(r) => {
                    if r.verified && known.get(sid).is_some_and(|dep| dep.protected_at.is_some()
                        && (!st.vault_payload_held(sid) || super::initial::share(st, dep, sid).is_none())) {
                        return true;
                    }
                    send_receipt(st, sid, r.verified, r.rev)
                }
                None => true,
            }
        }
        Resend::Reveal(sid, holder) => match known.get(sid) {
            Some(dep) if dep.protected_at.is_none() => complaint::answer(st, dep, sid, holder),
            _ => true,
        },
    }
}

/// The payload beat: staged seam seals.
pub(crate) fn seam_tick(st: &mut crate::State) {
    for (name, kind, text, holder) in st.vault_seams.lab.take_bad_share() {
        if let Err(e) = complaint::seal_with_bad_share(st, &name, &kind, &text, &holder) {
            tracing::warn!(error = %e, "vault: seam seal refused");
        }
    }
}

/// At a cut: drop the entries of versions no longer current or pending
/// (plan 1.3.15: never while base-pending). Returns whether it ran.
pub(crate) fn prune_at_cut(st: &mut crate::State) -> bool {
    if st.vault_base_pending() {
        return false;
    }
    let keep: BTreeSet<String> = live_deposits(st).into_keys().collect();
    let rx = &mut st.vault_rx;
    let lens = |s: &VaultStatusStore| (s.receipts.len(), s.reveals.len(), s.valid_reveals.len(), s.retirement.len());
    let before = lens(&rx.status);
    rx.status.receipts.retain(|sid, _| keep.contains(sid));
    rx.status.reveals.retain(|sid, _| keep.contains(sid));
    rx.status.retirement.retain(|sid, _| keep.contains(sid));
    rx.status.valid_reveals.retain(|sid, _| keep.contains(sid));
    rx.checked.retain(|sid, _| keep.contains(sid));
    if before != lens(&rx.status) {
        persist(st);
    }
    super::grant::prune_answers(st);
    true
}

/// The depositor re-opens its own payload for a re-seal.
pub(crate) fn reseal_text(
    dep: &VaultDeposit,
    republic_id: &str,
    seed: &[u8; 32],
    file: &[u8],
) -> Result<SecretText, MoltError> {
    let s = molt_vault::recover_secret(dep, republic_id, seed)
        .map_err(|_| MoltError::Vault(VaultRefusal::NotVerified))?;
    molt_vault::open_payload(dep, republic_id, &s, file).map_err(|_| MoltError::Vault(VaultRefusal::NotVerified))
}

impl crate::State {
    /// D15: the depositor re-seals a current version under the same name
    /// and kind - a fresh nonce, so a fresh secret and fresh shares (plan
    /// 1.3.3) - proposed like any deposit. The held payload is read off
    /// the actor; the seal answers the caller.
    pub(crate) fn cmd_vault_reseal(&mut self, secret_id: String) -> Result<Reply, MoltError> {
        self.require_vault()?;
        let vs = self.vault_state();
        let me = self.member();
        let dep = vs
            .versions
            .get(&secret_id)
            .filter(|v| v.deposit.depositor == me && vs.is_current(&secret_id))
            .map(|v| v.deposit.clone())
            .ok_or_else(|| MoltError::BadPayload("no such deposit".to_string()))?;
        if dep.protected_at.is_some() {
            super::rotation::request(self, &secret_id).map_err(MoltError::Engine)?;
            return Ok(Reply::Ack);
        }
        let seed = self.vault_seed.clone().ok_or(MoltError::Vault(VaultRefusal::NoVaultKey))?;
        if !self.vault_payload_held(&secret_id) {
            return Err(MoltError::Vault(VaultRefusal::PayloadNotHeld));
        }
        let rid = self.republic_id();
        molt_vault::recover_secret(&dep, &rid, &seed).map_err(|_| MoltError::Vault(VaultRefusal::NotVerified))?;
        let storage = self.active.as_ref().ok_or(MoltError::Vault(VaultRefusal::PayloadNotHeld))?.handle.clone();
        let cmd_tx = self.cmd_tx.upgrade().ok_or_else(|| MoltError::Engine("engine stopped".to_string()))?;
        // taken LAST: every refusal above is answered by the actor loop
        let reply = self.deferred_reply.take().ok_or_else(|| MoltError::Engine("no reply channel".to_string()))?;
        tracing::info!(secret_id = %secret_id, "vault: re-seal");
        let workspace = self.session.active_workspace.clone();
        tokio::spawn(async move {
            let text = match storage.load_vault_payload(&secret_id).await {
                Some(file) => reseal_text(&dep, &rid, &seed, &file),
                None => Err(MoltError::Vault(VaultRefusal::PayloadNotHeld)),
            };
            match text {
                Ok(text) => {
                    let cmd = Command::VaultSeal { name: dep.name, kind: dep.kind, text };
                    // the text must not end up in another republic's vault
                    let _ = cmd_tx.send(crate::Envelope::internal_in(workspace, cmd, reply)).await;
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            }
        });
        Ok(Reply::Ack)
    }

    /// A holder's authenticated receipt: last wins by revision, a non-holder
    /// is dropped; a complaint on one of this seat's deposits is answered
    /// with a reveal.
    pub(crate) fn cmd_net_vault_receipt(
        &mut self,
        from: &MemberId,
        secret_id: String,
        verdict: String,
        rev: u64,
    ) -> Result<Reply, MoltError> {
        let Some(ctx) = self.vault_ctx() else {
            return Ok(Reply::Ack);
        };
        let verified = match verdict.as_str() {
            "verified" => true,
            "complaint" => false,
            _ => return Ok(Reply::Ack),
        };
        if *from == self.member() || !ctx.holders_in_genesis_order.iter().any(|(n, _, _)| n == from) {
            return Ok(Reply::Ack);
        }
        let dep = known_deposit(self, &secret_id);
        match &dep {
            Some(d) if !d.holders.contains(from) => {
                tracing::debug!(secret_id = %secret_id, from = %from, "vault: receipt from a non-holder");
                return Ok(Reply::Ack);
            }
            None if !self.vault_rx.status.receipts.contains_key(&secret_id)
                && self.vault_rx.status.receipts.len() >= UNKNOWN_MAX =>
            {
                return Ok(Reply::Ack);
            }
            _ => {}
        }
        let slot = self.vault_rx.status.receipts.entry(secret_id.clone()).or_default();
        if slot.get(from).is_some_and(|r| r.rev >= rev) {
            return Ok(Reply::Ack);
        }
        slot.insert(from.clone(), VaultReceipt { verified, rev });
        persist(self);
        tracing::info!(secret_id = %secret_id, from = %from, verified, "vault: receipt landed");
        if verified {
            // a replaced version may have waited for this one
            self.files.vault.retired_at = None;
        }
        if verified && dep.as_ref().is_some_and(|d| d.protected_at.is_some() && d.depositor == self.member()) {
            super::initial::on_deposit(self, &secret_id);
        }
        if let Some(dep) = dep.filter(|d| !verified && d.protected_at.is_none() && d.depositor == self.member()) {
            complaint::answer(self, &dep, &secret_id, from);
        }
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    pub(crate) fn cmd_net_vault_reveal(
        &mut self,
        from: &MemberId,
        secret_id: String,
        holder: MemberId,
        share: SecretHex,
        ikm: SecretHex,
    ) -> Result<Reply, MoltError> {
        let (Some(share), Some(ikm)) = (hex32(&share.0), hex32(&ikm.0)) else {
            return Ok(Reply::Ack);
        };
        complaint::take_reveal(self, from, &secret_id, &holder, share, ikm);
        Ok(Reply::Ack)
    }
}

fn hex32(s: &str) -> Option<zeroize::Zeroizing<[u8; 32]>> {
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(s, out.as_mut()).ok()?;
    Some(out)
}

/// Receipt counts, complaint lines and the re-seal offer (spec §7 table,
/// plan 1.3.18).
pub(crate) fn fill(st: &crate::State, view: &mut VaultView) {
    let Some(ctx) = st.vault_ctx() else {
        return;
    };
    let rx = &st.vault_rx;
    let me = st.member();
    let replacing: BTreeSet<String> = view
        .deposits
        .iter()
        .filter(|d| d.proposal.is_some())
        .filter_map(|d| d.replaces.clone())
        .collect();
    for card in &mut view.deposits {
        let holders: Vec<&String> = ctx
            .holders_in_genesis_order
            .iter()
            .map(|(n, _, _)| n)
            .filter(|n| **n != card.depositor)
            .collect();
        let receipts = rx.status.receipts.get(&card.secret_id);
        let reveals = rx.status.reveals.get(&card.secret_id);
        let shared = rx.status.valid_reveals.get(&card.secret_id);
        let mut verified = 0usize;
        let mut valid = 0usize;
        let mut lines = Vec::new();
        for h in &holders {
            let receipt = receipts.and_then(|r| r.get(*h));
            let outcome = reveals.and_then(|r| r.get(*h)).copied();
            // The local device can have lost custody since reporting.
            if receipt.is_some_and(|r| r.verified)
                && (**h != me || card.my_check == molt_core::vault::VaultMyCheck::Ok)
            {
                verified += 1;
            }
            let complained = receipt.is_some_and(|r| !r.verified);
            if outcome == Some(VaultRevealOutcome::FalseComplaint) || shared.is_some_and(|s| s.contains(*h)) {
                valid += 1;
            }
            let status = match outcome {
                Some(VaultRevealOutcome::Lie) => VaultComplaintStatus::Lie,
                Some(VaultRevealOutcome::BadShare) => VaultComplaintStatus::BadShare,
                // spec §7 decides a reveal only on a complaint
                Some(VaultRevealOutcome::FalseComplaint) if complained => VaultComplaintStatus::False,
                None if complained => VaultComplaintStatus::Open,
                _ => continue,
            };
            lines.push(VaultComplaintView { holder: (*h).clone(), status });
        }
        card.verified = u8::try_from(verified).unwrap_or(u8::MAX);
        card.readable_by = ctx.m.saturating_sub(u8::try_from(valid).unwrap_or(u8::MAX));
        card.complaints = lines;
        if card.state == VaultDepositState::Committed {
            if !holders.is_empty() && verified >= holders.len() {
                card.state = VaultDepositState::Hardened;
            } else if verified >= usize::from(ctx.m) {
                card.state = VaultDepositState::Sealed;
            }
        }
        card.reseal = card.mine && card.proposal.is_none() && valid > 0 && !replacing.contains(&card.secret_id);
    }
}

#[cfg(test)]
#[path = "receipts_tests.rs"]
mod tests;
