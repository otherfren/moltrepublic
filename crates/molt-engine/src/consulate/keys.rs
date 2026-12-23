// SPDX-License-Identifier: GPL-3.0-or-later

//! The API keys: a secret is drawn and sealed here before its card goes out,
//! shown once after the vote, erased when the card cannot pass any more;
//! and which keys this seat serves now.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::{
    redact_keys, settings_of, KeyLimits, KeyRevoke, KeySet, KeyText, KeyView, KeysView, OVERLAP_DEFAULT_SECS,
    OVERLAP_MAX_SECS, PAST_MAX,
};
use molt_core::ext_store::{Book, CONTENT_MAX};
use molt_core::ProposalState;
use molt_storage::consulate_key::{is_key_id, AcceptedKeys, ConsulateKey};
use molt_storage::StorageError;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::*;

/// How long a secret whose card is gone here waits for a peer to serve the
/// card again: a crash can lose it after it went out.
const CARDLESS_SECS: u64 = 86_400;
/// Between two tries to write an erasure that failed.
const RETRY_SECS: u64 = 60;

/// A secret not shown yet.
#[derive(Clone, Serialize, Deserialize)]
struct Sealed {
    key: String,
    pk: String,
    /// When it was drawn.
    at: u64,
    secret: KeyText,
}

/// `consulate/keys.state`.
#[derive(Clone, Default, Serialize, Deserialize)]
struct KeysFile {
    sealed: Vec<Sealed>,
    /// Public key -> when its renewal applied here. A restored seat has
    /// none, so an overlap is over there.
    renewed: BTreeMap<String, u64>,
    /// Those of them whose overlap was seen to be over: a clock set back
    /// does not start it again.
    #[serde(default)]
    over: BTreeSet<String>,
}

impl KeysFile {
    fn encode(&self) -> Option<Zeroizing<Vec<u8>>> {
        if self.sealed.is_empty() && self.renewed.is_empty() {
            return Some(Zeroizing::default());
        }
        // full size at once: a grown buffer leaves the old one behind
        let size = 64 + self.sealed.len() * 320 + (self.renewed.len() + self.over.len()) * 96;
        let mut out = Zeroizing::new(Vec::with_capacity(size));
        serde_json::to_writer(&mut *out, self).ok()?;
        Some(out)
    }
}

/// The keys file in memory. No `Debug`: it holds secrets.
#[derive(Default)]
pub(crate) struct KeysRuntime {
    file: KeysFile,
    /// The file is there but did not read: nothing is written over it.
    unread: bool,
    /// The disk still holds an erased secret; when to try again.
    retry_at: Option<u64>,
    /// Seen to be over, not in the file yet; when to try to write it.
    over: RefCell<BTreeSet<String>>,
    over_at: u64,
}

enum Fate {
    /// Its card is open.
    Waits,
    /// It is the key's current secret.
    Shows,
    Erase,
}

fn key_set(p: &Value) -> Option<(&str, &str)> {
    let field = |f: &str| p.get(f).and_then(Value::as_str);
    (field("op") == Some("key_set")).then(|| field("key").zip(field("pk")))?
}

impl crate::State {
    /// Takes over the keys file as read. A damaged one is given up: its
    /// secrets are lost either way, and a renewal replaces them.
    pub(crate) fn consulate_keys_load(&mut self, read: Result<Option<Zeroizing<Vec<u8>>>, StorageError>) {
        let parsed = match read {
            Ok(None) => Ok(KeysFile::default()),
            Ok(Some(bytes)) => {
                // serde's error can quote the input
                serde_json::from_slice(&bytes).map_err(|_| StorageError::Corrupt("keys file".to_string()))
            }
            Err(e) => Err(e),
        };
        self.consulate_keys = match parsed {
            Ok(file) => KeysRuntime { file, ..KeysRuntime::default() },
            Err(e) => {
                let unread = !matches!(e, StorageError::Corrupt(_) | StorageError::Crypto(_));
                tracing::warn!(error = %e, unread, "consulate_keys=unreadable");
                KeysRuntime { unread, ..KeysRuntime::default() }
            }
        };
    }

    fn consulate_keys_ready(&mut self) -> Result<(), MoltError> {
        if self.consulate_keys.unread {
            if let Some(read) = self.active.as_ref().map(|a| a.handle.load_ext_keys_blocking(Book::Consulate)) {
                self.consulate_keys_load(read);
            }
        }
        if self.consulate_keys.unread {
            return Err(refused(ConsulateRefusal::KeysFile));
        }
        Ok(())
    }

    /// Writes `file`; memory follows only once it is durable.
    fn put_consulate_keys(&mut self, file: KeysFile) -> bool {
        let written = file.encode().is_some_and(|bytes| match self.active.as_ref() {
            Some(a) => match a.handle.persist_ext_keys_blocking(Book::Consulate, bytes) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "consulate_keys=not_written");
                    false
                }
            },
            None => true,
        });
        if written {
            let over = self.consulate_keys.over.take();
            self.consulate_keys = KeysRuntime { file, over: RefCell::new(over), ..KeysRuntime::default() };
        }
        written
    }

    // --- the commands -------------------------------------------------------

    /// [`molt_core::Command::ConsulateKeyCreate`].
    pub(crate) fn cmd_consulate_key_create(&mut self, desc: &str, limits: KeyLimits) -> Result<Reply, MoltError> {
        Self::sendable(limits.bytes)?;
        let key = ConsulateKey::draw().map_err(|e| MoltError::Storage(e.to_string()))?;
        let set = KeySet {
            key: key.id().to_string(),
            rev: 1,
            gen: 1,
            pk: key.pk(),
            past: Vec::new(),
            overlap_secs: 0,
            desc: desc_of(desc)?,
            limits,
        };
        self.propose_secret(&key, set)
    }

    /// [`molt_core::Command::ConsulateKeyRenew`].
    pub(crate) fn cmd_consulate_key_renew(&mut self, key: &str, overlap_secs: Option<u32>) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Consulate)?;
        let cur = self.consulate_key(key)?;
        let new = ConsulateKey::draw_for(key).map_err(|e| MoltError::Storage(e.to_string()))?;
        let past = std::iter::once(cur.pk).chain(cur.past).take(PAST_MAX).collect();
        let set = KeySet {
            rev: next(cur.rev)?,
            gen: next(cur.gen)?,
            pk: new.pk(),
            past,
            overlap_secs: overlap_secs.unwrap_or(OVERLAP_DEFAULT_SECS),
            ..cur
        };
        self.propose_secret(&new, set)
    }

    /// Seals the secret, then opens the card: a card whose secret is on no
    /// disk would pass for nothing.
    fn propose_secret(&mut self, key: &ConsulateKey, set: KeySet) -> Result<Reply, MoltError> {
        let pk = set.pk.clone();
        let op = ConsulateOp::KeySet(set);
        let card = payload(&op)?;
        self.require_op(Surface::Consulate, &card)?;
        if let Some(r) = self.consulate_refusal(&card) {
            return Err(refused(r));
        }
        self.consulate_keys_ready()?;
        let mut file = self.consulate_keys.file.clone();
        file.sealed.push(Sealed {
            key: key.id().to_string(),
            pk: pk.clone(),
            at: molt_storage::now_secs(),
            secret: KeyText(key.to_text().to_string()),
        });
        if !self.put_consulate_keys(file) {
            return Err(refused(ConsulateRefusal::KeysFile));
        }
        let put_up = self.propose_payload(Surface::Consulate, card);
        if put_up.is_err() {
            self.erase_sealed(|s| s.pk == pk);
        }
        put_up
    }

    /// [`molt_core::Command::ConsulateKeyEdit`].
    pub(crate) fn cmd_consulate_key_edit(
        &mut self,
        key: &str,
        desc: Option<String>,
        limits: Option<KeyLimits>,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Consulate)?;
        let cur = self.consulate_key(key)?;
        Self::sendable(limits.and_then(|l| l.bytes))?;
        let desc = desc.map_or(Ok(cur.desc.clone()), |d| desc_of(&d))?;
        let limits = limits.unwrap_or(cur.limits);
        if desc == cur.desc && limits == cur.limits {
            return Err(refused(ConsulateRefusal::NoChange));
        }
        self.propose_consulate(&ConsulateOp::KeySet(KeySet { rev: next(cur.rev)?, desc, limits, ..cur }))
    }

    /// [`molt_core::Command::ConsulateKeyRevoke`]; passes while off.
    pub(crate) fn cmd_consulate_key_revoke(&mut self, key: &str) -> Result<Reply, MoltError> {
        self.require_consulate()?;
        self.consulate_key(key)?;
        self.propose_consulate(&ConsulateOp::KeyRevoke(KeyRevoke { key: key.to_string() }))
    }

    /// [`molt_core::Command::ConsulateKeyReveal`]: erased, durably, before
    /// the answer leaves. No trace says whether it was fetched.
    pub(crate) fn cmd_consulate_key_reveal(&mut self, key: &str) -> Result<Reply, MoltError> {
        self.require_consulate()?;
        self.consulate_keys_ready()?;
        let sealed = &self.consulate_keys.file.sealed;
        let Some(at) = sealed.iter().position(|s| s.key == key && matches!(self.sealed_fate(s), Fate::Shows)) else {
            let waits = sealed.iter().any(|s| s.key == key && matches!(self.sealed_fate(s), Fate::Waits));
            return Err(refused(if waits { ConsulateRefusal::VoteOpen } else { ConsulateRefusal::NoSecret }));
        };
        let mut file = self.consulate_keys.file.clone();
        let shown = file.sealed.remove(at);
        if !self.put_consulate_keys(file) {
            return Err(refused(ConsulateRefusal::KeysFile));
        }
        Ok(Reply::ConsulateKey { key: shown.key, secret: shown.secret })
    }

    /// [`molt_core::Command::ConsulateKeys`].
    pub(crate) fn cmd_consulate_keys(&mut self) -> Result<Reply, MoltError> {
        self.require_consulate()?;
        let group = &self.chain.consulate.group;
        let mut settings = settings_of(group);
        settings.limits.bytes = settings.limits.bytes.min(CONTENT_MAX);
        let now = molt_storage::now_secs();
        let ids = |op: &str| -> Vec<String> {
            let of = |f: &str, p: &Value| p.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
            group.iter().filter(|(_, p)| of("op", p) == op).map(|(_, p)| of("key", p)).collect()
        };
        let open = self.open_per_key();
        let keys = ids("key_set")
            .iter()
            .filter_map(|id| key_of(group, id))
            .map(|k| KeyView {
                effective: k.limits.over(&settings.limits),
                stopped: self.consulate_accepts(&k.key, now).is_none(),
                overlap_until: self.overlap_until(&k, now),
                open: open.get(&k.key).copied().unwrap_or_default(),
                to_reveal: self.consulate_keys.file.sealed.iter().any(|s| s.pk == k.pk),
                key: k.key,
                desc: k.desc,
                rev: k.rev,
                gen: k.gen,
                limits: KeyLimits { bytes: k.limits.bytes.map(|b| b.min(CONTENT_MAX)), ..k.limits },
            })
            .collect();
        let revoked = ids("key_revoke");
        Ok(Reply::ConsulateKeys(Box::new(KeysView { mode: self.consulate_mode(), settings, keys, revoked })))
    }

    /// The current record; what is no key id is not echoed.
    pub(super) fn consulate_key(&self, key: &str) -> Result<KeySet, MoltError> {
        let group = &self.chain.consulate.group;
        let why = if molt_core::consulate::is_revoked(group, key) { VoidReason::Revoked } else { VoidReason::UnknownKey };
        key_of(group, key).filter(|_| is_key_id(key)).ok_or(refused(ConsulateRefusal::Void(why)))
    }

    // --- a sealed secret's end ----------------------------------------------

    fn sealed_fate(&self, s: &Sealed) -> Fate {
        if key_of(&self.chain.consulate.group, &s.key).is_some_and(|k| k.pk == s.pk) {
            return Fate::Shows;
        }
        let me = self.member();
        // another seat can put the same public key on a card of its own
        let card = self.proposals.iter().find(|(id, p)| {
            p.surface == Surface::Consulate
                && key_set(&p.payload) == Some((&s.key, &s.pk))
                && self.minting_seat(**id).map_or(p.by == me, |by| by == me)
        });
        match card {
            Some((_, p)) if p.state == ProposalState::Proposed && self.consulate_moot(&p.payload).is_none() => Fate::Waits,
            Some(_) => Fate::Erase,
            None if molt_storage::now_secs().abs_diff(s.at) < CARDLESS_SECS => Fate::Waits,
            None => Fate::Erase,
        }
    }

    /// After every command: erases the secrets whose card was rejected,
    /// withdrawn, superseded or void.
    pub(crate) fn settle_consulate_keys(&mut self) {
        self.settle_overlaps();
        let rt = &self.consulate_keys;
        let retry = rt.retry_at.is_some_and(|at| at <= molt_storage::now_secs());
        if (rt.file.sealed.is_empty() && !retry) || !self.is_chain_governed() {
            return;
        }
        let gone: Vec<String> =
            rt.file.sealed.iter().filter(|s| matches!(self.sealed_fate(s), Fate::Erase)).map(|s| s.pk.clone()).collect();
        if retry || !gone.is_empty() {
            self.erase_sealed(|s| gone.contains(&s.pk));
        }
    }

    /// Notes every overlap that is over, for good.
    fn settle_overlaps(&mut self) {
        let rt = &self.consulate_keys;
        let now = molt_storage::now_secs();
        let waits = rt.over_at.saturating_sub(RETRY_SECS) <= now && now < rt.over_at;
        if rt.file.renewed.len() == rt.file.over.len() || waits || !self.consulate_enabled() {
            return;
        }
        for (_, p) in &self.chain.consulate.group {
            let id = p.get("key").and_then(Value::as_str).filter(|_| key_set(p).is_some());
            if let Some(k) = id.and_then(|id| key_of(&self.chain.consulate.group, id)) {
                self.overlap_until(&k, now);
            }
        }
        if self.consulate_keys.over.borrow().is_empty() {
            return;
        }
        let mut file = self.consulate_keys.file.clone();
        file.over.append(&mut self.consulate_keys.over.borrow().clone());
        if self.put_consulate_keys(file) {
            self.consulate_keys.over.take();
        } else {
            self.consulate_keys.over_at = now.saturating_add(RETRY_SECS);
        }
    }

    /// Drops them from memory at once; a write that fails is tried again.
    fn erase_sealed(&mut self, which: impl Fn(&Sealed) -> bool) {
        let mut file = self.consulate_keys.file.clone();
        file.sealed.retain(|s| !which(s));
        if !self.put_consulate_keys(file.clone()) {
            self.consulate_keys.file = file;
            self.consulate_keys.retry_at = Some(molt_storage::now_secs().saturating_add(RETRY_SECS));
        }
    }

    // --- what this seat serves ----------------------------------------------

    /// The applied block `id` renewed a key: its overlap runs from now.
    pub(crate) fn note_key_renewal(&mut self, id: u64) {
        if !self.chain.consulate.renewals.contains(&id) || self.consulate_keys_ready().is_err() {
            return;
        }
        let group = &self.chain.consulate.group;
        let Some((_, pk)) = group.iter().find(|(i, _)| *i == id).and_then(|(_, p)| key_set(p)) else {
            return;
        };
        // a branch that applies it again does not start the overlap again
        if self.consulate_keys.file.renewed.contains_key(pk) {
            return;
        }
        let now = molt_storage::now_secs();
        let current: Vec<&str> = group.iter().filter_map(|(_, p)| key_set(p)).map(|(_, pk)| pk).collect();
        let mut file = self.consulate_keys.file.clone();
        file.renewed.retain(|k, at| now.abs_diff(*at) <= u64::from(OVERLAP_MAX_SECS) || current.contains(&k.as_str()));
        file.renewed.insert(pk.to_string(), now);
        file.over.retain(|k| file.renewed.contains_key(k));
        self.put_consulate_keys(file);
    }

    fn overlap_until(&self, k: &KeySet, now: u64) -> Option<u64> {
        let rt = &self.consulate_keys;
        let from = *rt.file.renewed.get(&k.pk)?;
        let until = from.saturating_add(u64::from(k.overlap_secs));
        if now >= until && !rt.file.over.contains(&k.pk) {
            rt.over.borrow_mut().insert(k.pk.clone());
        }
        let over = rt.file.over.contains(&k.pk) || rt.over.borrow().contains(&k.pk);
        (!over && now >= from).then_some(until)
    }

    /// This seat approved an open revoke of `key`.
    fn revoke_approved(&self, key: &str) -> bool {
        self.proposals.iter().any(|(id, p)| {
            let field = |f: &str| p.payload.get(f).and_then(Value::as_str);
            p.surface == Surface::Consulate
                && p.state == ProposalState::Proposed
                && field("op") == Some("key_revoke")
                && field("key") == Some(key)
                && self.approves(*id)
        })
    }

    /// The public keys `key` authenticates here at `now`; `None` for one
    /// unknown, revoked, or stopped by this seat's own approval. The lookup
    /// of [`molt_storage::consulate_key::check_key`].
    pub(crate) fn consulate_accepts(&self, key: &str, now: u64) -> Option<AcceptedKeys> {
        if !self.consulate_enabled() || self.revoke_approved(key) {
            return None;
        }
        let k = key_of(&self.chain.consulate.group, key)?;
        let previous = self.overlap_until(&k, now).and_then(|_| k.past.first().cloned());
        Some(AcceptedKeys { pk: k.pk, previous })
    }
}

/// A block is permanent and every member reads it: no key belongs there.
fn desc_of(text: &str) -> Result<String, MoltError> {
    let text = text.trim();
    if redact_keys(text).is_some() {
        return Err(refused(ConsulateRefusal::Malformed("desc: holds an API key".to_string())));
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod tests;
