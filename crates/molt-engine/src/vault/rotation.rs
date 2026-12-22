// SPDX-License-Identifier: GPL-3.0-or-later
//! Device-bound refresh of protected deposits.
use crate::State;
use molt_core::vault::{
    rotation::{EpochCertificate, RotationAbort, RotationSchedule},
    VaultDeposit, VaultOp,
};
use molt_net::vault_frames::{VaultFrame, VaultRotationFrame, VAULT_FRAME_MAX_BYTES, VAULT_V};
use molt_storage::content_hash;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_rotation_requires_active_workspace_and_verified_roster() {
        let st = crate::tests::plain_state();
        assert!(!eligible(&st));
        assert!(devices(&st).is_none());
    }
    #[test]
    fn rotation_attempt_requires_all_seats_and_m_survivors() {
        let mut r = Round::new("parent", "devices").expect("rng");
        for x in 1..=4 {
            r.hello.insert(
                x,
                Hello {
                    has: x != 1,
                    ..Default::default()
                },
            );
        }
        assert!(r.sources(5, 3, 1).is_none());
        r.hello.insert(5, Hello::default());
        assert_eq!(r.sources(5, 3, 1), Some(vec![2, 3, 4]));
        r.hello.get_mut(&3).expect("third holder").has = false;
        assert!(r.sources(5, 3, 1).is_none());
    }
}

pub(super) fn devices(st: &State) -> Option<String> {
    let ctx = st.vault_ctx()?;
    let mut keys = Vec::new();
    for (seat, _, _) in ctx.holders_in_genesis_order {
        let pk = st.working_nostr_pk(&seat);
        if pk.is_empty() {
            return None;
        }
        keys.push((seat, pk));
    }
    Some(device_digest(&st.republic_id(), keys))
}

pub(super) fn eligible(st: &State) -> bool {
    st.vault_rotation_enabled()
        && st.active.is_some()
        && !st.vault_base_pending()
        && (st.nostr.is_none()
            || st
                .device_nostr_pk()
                .is_some_and(|pk| pk == st.working_nostr_pk(&st.member())))
        && !st.seat_stopped()
        && !st.cannot_reach_group()
        && !st.branch_abandoned()
        && !st.effects_fork_open(&st.fire_wait())
        && st.furthest_peer_ahead().is_none()
        && !matches!(st.session.net_health, molt_core::NetHealth::Down { .. })
}

pub(super) fn publish(st: &mut State, sid: &str, body: String) -> bool {
    let frame = VaultFrame::Rotation(VaultRotationFrame {
        v: VAULT_V,
        by: st.member(),
        secret_id: sid.into(),
        body,
    });
    eligible(st)
        && frame.to_frame().len() <= VAULT_FRAME_MAX_BYTES
        && super::receipts::publish(st, &frame)
}

pub(crate) fn device_digest(rid: &str, keys: Vec<(String, String)>) -> String {
    content_hash(&serde_json::to_vec(&("vault-devices-v1", rid, keys)).expect("string tuples"))
}

#[cfg(test)]
#[path = "rotation_tests.rs"]
mod integration;

use super::grant::{commitments, seat_x};
use molt_core::{
    vault::{SecretBytes, VaultCtx},
    ProposalId, ProposalState, Surface,
};
use molt_storage::{identity_sign, identity_verify};
use molt_vault::{RotationRound, RotationStage, Share};
use rand_chacha::{rand_core::SeedableRng, ChaCha20Rng};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

type Slots<T> = BTreeMap<u8, T>;
type Digest = [u8; 32];
type Sources = Vec<(u8, Vec<Digest>)>;
const CHUNK: usize = 24;
/// How far a peer's clock may run ahead of this one.
pub(super) const CLOCK_AHEAD: u64 = 300;

#[derive(Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Hello {
    has: bool,
    encryption: String,
    signing: String,
    started: u64,
}

#[derive(Serialize, Deserialize, Clone)]
enum Message {
    Abort(String),
    Join(Hello, String),
    Ready(String),
    Commit(String),
    Open(u8, Vec<String>),
    Agree(String),
    Private(u8, String),
    Stored(String),
    Confirm(String),
}

#[derive(Serialize, Deserialize)]
struct Packet {
    parent: String,
    devices: String,
    attempt: u64,
    msg: Message,
    signature: String,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Round {
    parent: String,
    devices: String,
    attempt: u64,
    disputed: bool,
    aborts: Slots<String>,
    cursor: usize,
    key: SecretBytes,
    randomness: SecretBytes,
    hello: Slots<Hello>,
    ready: Slots<String>,
    hashes: Slots<String>,
    vectors: Slots<Slots<Vec<String>>>,
    agreements: Slots<String>,
    private: Slots<SecretBytes>,
    stored: Slots<String>,
    confirmed: Slots<String>,
    candidate: Option<EpochCertificate>,
    sent: Vec<String>,
    /// The first distribution, unfinished: it outlives every attempt and
    /// goes only once delivered or once a covering epoch replaced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) initial: Option<super::initial::Journal>,
}

fn bytes(s: &str) -> Option<Digest> {
    hex::decode(s).ok()?.try_into().ok()
}
fn encode(t: impl Serialize) -> Vec<u8> {
    serde_json::to_vec(&t).expect("serializable protocol tuple")
}
fn fresh() -> Option<SecretBytes> {
    let mut secret = SecretBytes(vec![0; 32]);
    getrandom::getrandom(&mut secret.0).ok()?;
    Some(secret)
}

impl Round {
    fn new(parent: &str, devices: &str) -> Option<Self> {
        Some(Self {
            parent: parent.into(),
            devices: devices.into(),
            key: fresh()?,
            randomness: fresh()?,
            ..Default::default()
        })
    }
    fn sources(&self, n: usize, m: u8, depositor: u8) -> Option<Vec<u8>> {
        if self.hello.len() != n {
            return None;
        }
        let xs: Vec<_> = self
            .hello
            .iter()
            .filter_map(|(&x, h)| (x != depositor && h.has).then_some(x))
            .take(m.into())
            .collect();
        (xs.len() == usize::from(m)).then_some(xs)
    }
    pub(super) fn certificate(&self) -> Option<EpochCertificate> {
        if self.disputed {
            return None;
        }
        let mut c = self.candidate.clone()?;
        if self.confirmed.len() != self.hello.len() || self.stored.len() + 1 != self.hello.len() {
            return None;
        }
        c.ready = self.ready.values().cloned().collect();
        c.stored = self.stored.values().cloned().collect();
        c.confirmations = self.confirmed.values().cloned().collect();
        Some(c)
    }
    fn resend(&mut self, mut send: impl FnMut(&str) -> bool) {
        for _ in 0..self.sent.len() {
            let Some(packet) = self.sent.get(self.cursor) else {
                self.cursor = 0;
                break;
            };
            if !send(packet) {
                break;
            }
            self.cursor = (self.cursor + 1) % self.sent.len();
        }
    }
    fn abort(&self, sid: &str) -> RotationAbort {
        RotationAbort {
            secret_id: sid.into(),
            parent: self.parent.clone(),
            devices: self.devices.clone(),
            attempt: self.attempt,
            signatures: self.aborts.values().cloned().collect(),
        }
    }
    fn signed(&self, rid: &str, sid: &str, x: u8, msg: &Message) -> Vec<u8> {
        encode((
            "vault-refresh-v1",
            rid,
            sid,
            &self.parent,
            &self.devices,
            self.attempt,
            x,
            msg,
        ))
    }
    fn emit(&mut self, c: &Context, msg: Message) {
        let key = molt_storage::derive_identity_key(&self.key.0, "vault-refresh-v1").0;
        let signature = identity_sign(&key, &self.signed(&c.rid, c.sid, c.me, &msg));
        let p = Packet {
            attempt: self.attempt,
            parent: self.parent.clone(),
            devices: self.devices.clone(),
            msg,
            signature,
        };
        self.sent
            .push(format!("R{}", serde_json::to_string(&p).expect("packet")));
    }
}

struct Context<'a> {
    st: &'a State,
    rid: String,
    sid: &'a str,
    dep: &'a VaultDeposit,
    ctx: VaultCtx,
    me: u8,
    owner: u8,
    holders: Vec<u8>,
}

impl<'a> Context<'a> {
    fn new(st: &'a State, sid: &'a str, dep: &'a VaultDeposit) -> Option<Self> {
        dep.protected_at?;
        let ctx = st.vault_ctx()?;
        let me = seat_x(&ctx, &st.member())?;
        let owner = seat_x(&ctx, &dep.depositor)?;
        let n = u8::try_from(ctx.holders_in_genesis_order.len()).ok()?;
        let holders = (1..=n).filter(|x| *x != owner).collect();
        Some(Self {
            st,
            rid: st.republic_id(),
            sid,
            dep,
            ctx,
            me,
            owner,
            holders,
        })
    }
    fn n(&self) -> usize {
        self.holders.len() + 1
    }
    fn sign(&self, data: &[u8]) -> Option<String> {
        Some(identity_sign(self.st.identity_sk.as_ref()?, data))
    }
    fn verify(&self, x: u8, data: &[u8], sig: &str) -> bool {
        identity_verify(
            &self.ctx.holders_in_genesis_order[usize::from(x) - 1].1,
            data,
            sig,
        )
    }
    fn binding(&self, r: &Round, x: u8, h: &Hello) -> Vec<u8> {
        encode((
            "vault-join-v1",
            &self.rid,
            self.sid,
            &r.parent,
            &r.devices,
            r.attempt,
            x,
            h,
        ))
    }
    fn join(&self, r: &mut Round) -> Option<()> {
        if !r.hello.contains_key(&self.me) {
            let h = Hello {
                has: self.me != self.owner
                    && super::initial::held(self.st, self.dep, self.sid)?.is_some(),
                encryption: molt_vault::vault_keypair(&*super::seed_array(&r.key)?).1,
                signing: molt_storage::derive_identity_key(&r.key.0, "vault-refresh-v1").1,
                started: self.st.presence_now(),
            };
            let sig = self.sign(&self.binding(r, self.me, &h))?;
            r.hello.insert(self.me, h.clone());
            r.emit(self, Message::Join(h, sig));
        }
        Some(())
    }
    fn proposal(&self, r: &Round, xs: &[u8]) -> Option<EpochCertificate> {
        let h = r.hello.get(&self.owner)?;
        let counter = self
            .dep
            .epoch
            .as_ref()
            .map_or(0, |e| e.counter)
            .checked_add(1)?;
        let proposal = content_hash(&encode((
            "vault-proposal-v1",
            &self.rid,
            self.sid,
            &r.parent,
            counter,
            r.attempt,
            &r.devices,
            self.ctx.m,
            xs,
            &self.holders,
            &r.hello,
        )));
        Some(EpochCertificate {
            secret_id: self.sid.into(),
            depositor: self.dep.depositor.clone(),
            parent: r.parent.clone(),
            counter,
            nonce: content_hash(&encode(h)),
            proposal,
            devices: r.devices.clone(),
            attempt: r.attempt,
            activated_at: r.hello.values().map(|h| h.started).max()?,
            ..Default::default()
        })
    }
    fn attestation(&self, cert: &EpochCertificate, x: u8, stage: RotationStage) -> Option<Vec<u8>> {
        let rr = RotationRound {
            republic: &self.rid,
            deposit: bytes(self.sid)?,
            parent: bytes(&cert.parent)?,
            epoch: cert.counter,
            nonce: bytes(&cert.nonce)?,
            proposal: bytes(&cert.proposal)?,
            depositor: &cert.depositor,
        };
        Some(rr.signing_bytes(
            stage,
            &self.ctx.holders_in_genesis_order[usize::from(x) - 1].0,
        ))
    }
    fn vectors(&self, r: &Round, xs: &[u8]) -> Option<Sources> {
        let mut out = Vec::new();
        for &x in xs {
            let v: Vec<_> = r
                .vectors
                .get(&x)?
                .values()
                .flatten()
                .map(|s| bytes(s))
                .collect::<Option<_>>()?;
            if v.len() != usize::from(self.ctx.m)
                || &content_hash(&encode(&v)) != r.hashes.get(&x)?
            {
                return None;
            }
            out.push((x, v));
        }
        Some(out)
    }
    fn deal(&self, r: &Round) -> Option<molt_vault::Contribution> {
        let mut rng = ChaCha20Rng::from_seed(*super::seed_array(&r.randomness)?);
        molt_vault::reshare_deal(
            &super::initial::share(self.st, self.dep, self.sid)?,
            self.ctx.m,
            &self.holders,
            &mut rng,
        )
        .ok()
    }
}
fn agreement(c: &EpochCertificate) -> Vec<u8> {
    encode(("vault-agree-v1", c.digest()))
}
fn aad(c: &EpochCertificate, x: u8, y: u8) -> Vec<u8> {
    encode(("vault-private-v1", c.digest(), x, y))
}

fn insert<T>(map: &mut Slots<T>, x: u8, value: T) -> Option<()> {
    if map.contains_key(&x) {
        return None;
    }
    map.insert(x, value);
    Some(())
}
impl Context<'_> {
    fn accept(&self, r: &mut Round, from: &str, p: Packet) -> Option<()> {
        let x = seat_x(&self.ctx, from)?;
        if x == self.me || p.attempt != r.attempt || p.parent != r.parent || p.devices != r.devices
        {
            return None;
        }
        if let Message::Abort(sig) = p.msg {
            let a = r.abort(self.sid);
            if !self.verify(x, &a.signing_bytes(&self.rid, from), &sig) {
                return None;
            }
            r.disputed = true;
            return insert(&mut r.aborts, x, sig);
        }
        if r.disputed {
            return None;
        }
        let h = match &p.msg {
            Message::Join(h, _) => h,
            _ => r.hello.get(&x)?,
        };
        if !identity_verify(
            &h.signing,
            &r.signed(&self.rid, self.sid, x, &p.msg),
            &p.signature,
        ) {
            return None;
        }
        if let Message::Join(h, sig) = p.msg {
            if h.started > self.st.presence_now().saturating_add(CLOCK_AHEAD)
                || !self.verify(x, &self.binding(r, x, &h), &sig)
                || molt_vault::canonical_vault_pk(&h.encryption).ok()? != h.encryption
            {
                return None;
            }
            if r.hello.get(&x).is_some_and(|prior| prior != &h) {
                r.disputed = true;
                return Some(());
            }
            return insert(&mut r.hello, x, h);
        }
        let xs = r.sources(self.n(), self.ctx.m, self.owner)?;
        let m = xs.len();
        if let Message::Ready(sig) = p.msg {
            let c = self.proposal(r, &xs)?;
            if self.verify(x, &self.attestation(&c, x, RotationStage::Ready)?, &sig) {
                // the transcript commits to these signatures
                if r.ready.get(&x).is_some_and(|old| old != &sig) {
                    r.disputed = true;
                    return Some(());
                }
                return insert(&mut r.ready, x, sig);
            }
        } else if r.ready.len() == self.n() {
            match p.msg {
                Message::Commit(hash) if xs.contains(&x) => {
                    bytes(&hash)?;
                    if r.hashes.get(&x).is_some_and(|old| old != &hash) {
                        r.disputed = true;
                        return Some(());
                    }
                    return insert(&mut r.hashes, x, hash);
                }
                Message::Open(part, v) if xs.contains(&x) && r.hashes.len() == m => {
                    let offset = usize::from(part) * CHUNK;
                    if offset >= m
                        || v.len() != CHUNK.min(m - offset)
                        || v.iter().any(|s| bytes(s).is_none())
                    {
                        return None;
                    }
                    let pieces = r.vectors.entry(x).or_default();
                    if pieces.get(&part).is_some_and(|old| old != &v) {
                        r.disputed = true;
                        return Some(());
                    }
                    return insert(pieces, part, v);
                }
                msg => {
                    let cert = r.candidate.as_ref()?;
                    let digest = bytes(&cert.digest())?;
                    match msg {
                        Message::Agree(sig) if self.verify(x, &agreement(cert), &sig) => {
                            return insert(&mut r.agreements, x, sig)
                        }
                        Message::Private(y, ct)
                            if y == self.me
                                && y != self.owner
                                && xs.contains(&x)
                                && r.agreements.len() == self.n()
                                && !r.private.contains_key(&x) =>
                        {
                            let sk = molt_vault::vault_keypair(&*super::seed_array(&r.key)?).0;
                            let Ok(share) = molt_vault::open_resp(
                                &sk,
                                &hex::decode(ct).unwrap_or_default(),
                                &aad(cert, x, y),
                            ) else {
                                r.disputed = true;
                                return Some(());
                            };
                            let v = self.vectors(r, &xs)?.into_iter().find(|(i, _)| *i == x)?.1;
                            if molt_vault::verify_share(&v, y, &share) {
                                return insert(
                                    &mut r.private,
                                    x,
                                    SecretBytes(share.as_bytes().to_vec()),
                                );
                            }
                            r.disputed = true;
                            return Some(());
                        }
                        Message::Stored(sig)
                            if x != self.owner
                                && self.verify(
                                    x,
                                    &self.attestation(cert, x, RotationStage::Stored(digest))?,
                                    &sig,
                                ) =>
                        {
                            return insert(&mut r.stored, x, sig)
                        }
                        Message::Confirm(sig)
                            if r.stored.len() == self.holders.len()
                                && self.verify(
                                    x,
                                    &self.attestation(cert, x, RotationStage::Confirmed(digest))?,
                                    &sig,
                                ) =>
                        {
                            return insert(&mut r.confirmed, x, sig)
                        }
                        _ => {}
                    }
                }
            }
        }
        None
    }

    fn progress(&self, r: &mut Round) -> Option<()> {
        let x = self.me;
        let Some(xs) = r.sources(self.n(), self.ctx.m, self.owner) else {
            // too few shares joined, and this seat's arrived since
            r.disputed = x != self.owner
                && r.hello.len() == self.n()
                && r.hello.get(&x).is_some_and(|h| !h.has)
                && super::initial::share(self.st, self.dep, self.sid).is_some();
            return None;
        };
        let mut cert = self.proposal(r, &xs)?;
        if let std::collections::btree_map::Entry::Vacant(slot) = r.ready.entry(x) {
            let sig = self.sign(&self.attestation(&cert, x, RotationStage::Ready)?)?;
            slot.insert(sig.clone());
            r.emit(self, Message::Ready(sig));
        }
        if r.ready.len() != self.n() {
            return None;
        }
        if xs.contains(&x) && !r.hashes.contains_key(&x) {
            let hash = content_hash(&encode(self.deal(r)?.commitments));
            r.hashes.insert(x, hash.clone());
            r.emit(self, Message::Commit(hash));
        }
        if r.hashes.len() != xs.len() {
            return None;
        }
        if xs.contains(&x) && !r.vectors.contains_key(&x) {
            for (i, v) in self.deal(r)?.commitments.chunks(CHUNK).enumerate() {
                let part = u8::try_from(i).ok()?;
                let data: Vec<_> = v.iter().map(hex::encode).collect();
                r.vectors.entry(x).or_default().insert(part, data.clone());
                r.emit(self, Message::Open(part, data));
            }
        }
        if r.candidate.is_none() {
            if !xs.iter().all(|i| {
                r.vectors
                    .get(i)
                    .is_some_and(|v| v.len() == xs.len().div_ceil(CHUNK))
            }) {
                return None;
            }
            let Some(vectors) = self.vectors(r, &xs) else {
                r.disputed = true;
                return None;
            };
            let Ok(next) = molt_vault::reshare_commitments(&commitments(self.dep)?, &vectors)
            else {
                r.disputed = true;
                return None;
            };
            cert.commitments = next.iter().map(hex::encode).collect();
            cert.transcript = content_hash(&encode((&cert.proposal, &r.ready, &r.hashes, vectors)));
            if !cert.extends(&self.rid, self.dep) {
                return None;
            }
            let sig = self.sign(&agreement(&cert))?;
            r.candidate = Some(cert.clone());
            r.agreements.insert(x, sig.clone());
            r.emit(self, Message::Agree(sig));
        }
        if r.agreements.len() != self.n() {
            return None;
        }
        let cert = r.candidate.clone()?;
        if xs.contains(&x) && !r.private.contains_key(&x) {
            let mut rng = super::deposit::os_rng().ok()?;
            let mut packets = Vec::new();
            let mut own = None;
            for (y, share) in self.deal(r)?.shares {
                if y == x {
                    own = Some(SecretBytes(share.as_bytes().to_vec()));
                } else {
                    let ct = molt_vault::seal_resp(
                        &r.hello.get(&y)?.encryption,
                        &share,
                        &aad(&cert, x, y),
                        &mut rng,
                    )
                    .ok()?;
                    packets.push(Message::Private(y, hex::encode(ct)));
                }
            }
            r.private.insert(x, own?);
            for msg in packets {
                r.emit(self, msg)
            }
        }
        let digest = bytes(&cert.digest())?;
        if x != self.owner && !r.stored.contains_key(&x) {
            if r.private.len() != xs.len() {
                return None;
            }
            let private = r
                .private
                .iter()
                .map(|(&i, v)| Some((i, Share::from_bytes(*super::seed_array(v)?))))
                .collect::<Option<Vec<_>>>()?;
            let share = molt_vault::reshare_receive(
                &commitments(self.dep)?,
                &self.vectors(r, &xs)?,
                x,
                &private,
            )
            .ok()?;
            let handle = &self.st.active.as_ref()?.handle;
            let id = bytes(self.sid)?;
            let parent = bytes(&r.parent)?;
            let share = Zeroizing::new(*share.as_bytes());
            // the first share may have arrived after this seat's hello
            if super::initial::held(self.st, self.dep, self.sid)?.is_some() {
                handle
                    .stage_vault_epoch_blocking(id, Some(parent), digest, share)
                    .ok()?;
            } else {
                handle
                    .stage_recovered_vault_epoch_blocking(id, parent, digest, share)
                    .ok()?;
            }
            let sig = self.sign(&self.attestation(&cert, x, RotationStage::Stored(digest))?)?;
            r.stored.insert(x, sig.clone());
            r.emit(self, Message::Stored(sig));
        }
        if r.stored.len() == self.holders.len() && !r.confirmed.contains_key(&x) {
            let sig =
                self.sign(&self.attestation(&cert, x, RotationStage::Confirmed(digest))?)?;
            r.confirmed.insert(x, sig.clone());
            r.emit(self, Message::Confirm(sig));
        }
        Some(())
    }
}

pub(super) fn load(st: &State, sid: &str) -> Option<Round> {
    let raw = st
        .active
        .as_ref()?
        .handle
        .read_vault_round_blocking(bytes(sid)?)
        .ok()??;
    serde_json::from_slice(&raw).ok()
}

/// Write the one local journal slot of `sid`. Sized first: a growing
/// buffer would leave key material in freed memory.
pub(super) fn store(st: &State, sid: &str, journal: &impl Serialize) -> Option<()> {
    struct Len(usize);
    impl std::io::Write for Len {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut len = Len(0);
    serde_json::to_writer(&mut len, journal).ok()?;
    let mut raw = Zeroizing::new(Vec::with_capacity(len.0));
    serde_json::to_writer(&mut *raw, journal).ok()?;
    st.active
        .as_ref()?
        .handle
        .write_vault_round_blocking(bytes(sid)?, raw)
        .ok()
}

fn current(st: &State, sid: &str) -> Option<VaultDeposit> {
    let mut v = st.vault_state();
    if !v.is_current(sid) {
        return None;
    }
    let d = v.versions.remove(sid)?.deposit;
    d.protected_at?;
    Some(d)
}
fn parent(sid: &str, dep: &VaultDeposit) -> String {
    dep.epoch
        .as_ref()
        .map_or_else(|| sid.to_owned(), |e| e.digest())
}

fn advance(
    st: &mut State,
    sid: &str,
    dep: &VaultDeposit,
    incoming: Option<(&str, Packet)>,
    retry: bool,
) -> Option<()> {
    if !eligible(st) {
        return None;
    }
    let devices = devices(st)?;
    if incoming.as_ref().is_some_and(|(_, p)| {
        p.attempt != dep.attempt || p.devices != devices || p.parent != parent(sid, dep)
    }) {
        return None;
    }
    let previous = load(st, sid);
    if let Some(old) = previous
        .as_ref()
        .filter(|r| r.attempt != dep.attempt || r.devices != devices)
    {
        // only the beat replaces a round, never an unchecked packet
        if incoming.is_some()
            || st.vault_rotation_cut_due()
            || old.parent != parent(sid, dep)
            || !st.persist_vault_base(st.vault_base_now())
            || !st.persist_chain_now()
        {
            return None;
        }
        if let Some(cert) = &old.candidate {
            st.active
                .as_ref()?
                .handle
                .abort_vault_epoch_blocking(bytes(sid)?, bytes(&cert.digest())?)
                .ok()?;
        }
    }
    let c = Context::new(st, sid, dep)?;
    let parent = parent(sid, dep);
    let mut r = match previous {
        Some(old) if old.parent != parent => return None,
        Some(old) if old.devices == devices && old.attempt == dep.attempt => old,
        None if !super::initial::can_rotate(st, sid) => return None,
        _ => Round {
            attempt: dep.attempt,
            initial: super::initial::read(st, sid)?,
            ..Round::new(&parent, &devices)?
        },
    };
    let before = r.sent.len();
    if let Some((from, p)) = incoming {
        c.accept(&mut r, from, p)?;
    }
    c.join(&mut r)?;
    if !r.disputed {
        c.progress(&mut r);
    }
    if r.disputed && !r.aborts.contains_key(&c.me) {
        let sig = c.sign(&r.abort(sid).signing_bytes(&c.rid, &st.member()))?;
        r.aborts.insert(c.me, sig.clone());
        r.emit(&c, Message::Abort(sig));
    }
    if before != r.sent.len() || !retry {
        store(st, sid, &r)?;
        st.emit_session(molt_core::SessionScope::Full);
    }
    if r.disputed {
        publish(st, sid, r.sent.last()?.clone());
    } else if retry {
        let start = r.cursor;
        r.resend(|packet| publish(st, sid, packet.to_owned()));
        if r.cursor != start {
            store(st, sid, &r)?;
        }
    } else {
        for packet in &r.sent[before..] {
            if !publish(st, sid, packet.clone()) {
                break;
            }
        }
    }
    Some(())
}

#[cfg(test)]
impl Round {
    pub(super) fn attempt(&self) -> u64 {
        self.attempt
    }
    pub(super) fn on_devices(mut self, devices: &str) -> Self {
        self.devices = devices.into();
        self
    }
}

#[cfg(test)]
pub(super) fn retry_for_test(st: &mut State, sid: &str, dep: &VaultDeposit) -> Option<()> {
    advance(st, sid, dep, None, true)
}

pub(crate) fn receive(st: &mut State, from: &str, sid: &str, body: &str) {
    if !eligible(st) || !st.roster().iter().any(|s| s == from) || from == st.member() {
        return;
    }
    if let Some(digest) = body.strip_prefix('C') {
        if let Some(d) = current(st, sid) {
            if d.epoch.as_ref().is_some_and(|e| e.digest() == digest) {
                note_cleanup(st, sid, from, digest, None);
            }
        }
    } else if let Some(msg) = body.strip_prefix('G') {
        super::grant::on_session(st, from, sid, msg);
    } else if let Some(msg) = body.strip_prefix('I') {
        super::initial::on_initial(st, from, sid, msg);
    } else if let Some(msg) = body.strip_prefix('R') {
        let Ok(packet) = serde_json::from_str(msg) else {
            return;
        };
        if let Some(dep) = current(st, sid) {
            advance(st, sid, &dep, Some((from, packet)), false);
        }
    }
}

pub(super) fn request(st: &mut State, sid: &str) -> Result<(), String> {
    let dep = current(st, sid).ok_or("no current protected deposit")?;
    advance(st, sid, &dep, None, true).ok_or_else(|| {
        "rotation unavailable until synchronized and initial delivery complete".into()
    })
}

pub(super) fn approve(st: &State, cert: &EpochCertificate) -> Result<(), String> {
    let dep = current(st, &cert.secret_id).ok_or("not a current protected deposit")?;
    let ctx = st.vault_ctx().ok_or("no vault")?;
    let rid = st.republic_id();
    // the digest leaves out the signatures: a seat has more than one valid one
    if !eligible(st)
        || !cert.extends(&rid, &dep)
        || Some(cert.devices.clone()) != devices(st)
        || load(st, &cert.secret_id)
            .and_then(|r| r.certificate())
            .map(|own| own.digest())
            != Some(cert.digest())
    {
        return Err("unconfirmed rotation or changed device".into());
    }
    molt_vault::verify_epoch(cert, &rid, &ctx).map_err(|e| e.to_string())
}

pub(super) fn approve_abort(st: &State, a: &RotationAbort) -> Result<(), String> {
    let d = current(st, &a.secret_id).ok_or("obsolete deposit")?;
    let r = load(st, &a.secret_id).ok_or("no dispute")?;
    if !eligible(st)
        || !r.disputed
        || a.devices != devices(st).ok_or("no devices")?
        || !a.extends(&st.republic_id(), &d)
        || a.parent != r.parent
        || a.devices != r.devices
        || a.attempt != r.attempt
    {
        return Err("unconfirmed abort".into());
    }
    molt_vault::verify_abort(a, &st.republic_id(), &st.vault_ctx().ok_or("no vault")?)
        .map_err(|e| e.to_string())
}

fn vote(st: &mut State, sid: &str, d: &VaultDeposit, r: &Round) {
    let approved = |st: &State, op: &VaultOp| match op {
        VaultOp::AbortRotation(a) => a.secret_id == sid && approve_abort(st, a).is_ok(),
        VaultOp::Rotate(c) => c.secret_id == sid && approve(st, c).is_ok(),
        _ => false,
    };
    let op = if r.disputed {
        VaultOp::AbortRotation(Box::new(r.abort(sid)))
    } else if let Some(cert) = r.certificate() {
        VaultOp::Rotate(Box::new(cert))
    } else {
        return;
    };
    if !approved(st, &op) {
        return;
    }
    let owner = st.member() == d.depositor;
    let Ok(payload) = serde_json::to_value(op) else {
        return;
    };
    // every seat picks the same one of several equal cards
    let pending = st.proposals.iter().filter(|(_, p)| {
        p.surface == Surface::Vault
            && !p.withdrawn
            && p.state == ProposalState::Proposed
            && serde_json::from_value(p.payload.clone()).is_ok_and(|op| approved(st, &op))
    }).map(|(id, _)| *id).min();
    if let Some(id) = pending {
        let _ = st.cmd_approve(ProposalId(id), None);
    } else if owner && !st.vault_rotation_cut_due() {
        let _ = st.propose_payload(Surface::Vault, payload);
    }
}

// A later freeze vote can change the projection above the cut without
// changing the covered deposit or its epoch.
fn durable_epoch(st: &mut State, sid: &str, cert: &EpochCertificate) -> bool {
    let covered = st.vault_base_now().is_some_and(|base| {
        base.deposits.iter().any(|d| {
            molt_core::vault::secret_id(&st.republic_id(), &d.deposit) == sid
                && d.deposit.epoch.as_deref() == Some(cert)
        })
    });
    covered && st.persist_vault_base(st.vault_base_now()) && st.persist_chain_now()
}

// A crash can lose public status after the durable pointer switch.
// Never equate a failed journal read with an empty journal.
fn recover_cleanup(st: &mut State, sid: &str, d: &VaultDeposit) -> Option<()> {
    let cert = d.epoch.as_deref()?;
    if devices(st)? != cert.devices
        || st
            .active
            .as_ref()?
            .handle
            .read_vault_round_blocking(bytes(sid)?)
            .ok()?
            .is_some()
        || (st.member() != d.depositor && super::initial::share(st, d, sid).is_none())
        || !durable_epoch(st, sid, cert)
    {
        return None;
    }
    note_cleanup(
        st,
        sid,
        &st.member(),
        &cert.digest(),
        Some(cert.activated_at),
    );
    Some(())
}

fn activate(st: &mut State, sid: &str, dep: &VaultDeposit, r: &Round) -> Option<()> {
    let cert = dep.epoch.as_deref()?;
    if !durable_epoch(st, sid, cert) {
        return None;
    }
    let id = bytes(sid)?;
    let handle = &st.active.as_ref()?.handle;
    if cert.parent != r.parent
        || r.candidate
            .as_ref()
            .map_or(true, |old| old.digest() != cert.digest())
    {
        // An older device has missed a complete epoch. Its local candidate
        // cannot be promoted. Recover forward from the verified cut.
        if let Some(old) = &r.candidate {
            let stale = bytes(&old.digest())?;
            if handle.active_vault_epoch_blocking(id, stale).is_err() {
                handle.abort_vault_epoch_blocking(id, stale).ok()?;
            }
        }
        handle.clear_vault_round_blocking(id).ok()?;
        return Some(());
    }
    if st.member() != dep.depositor {
        handle
            .activate_vault_epoch_blocking(id, Some(bytes(&cert.parent)?), bytes(&cert.digest())?)
            .ok()?;
    }
    handle.clear_vault_round_blocking(id).ok()?;
    note_cleanup(
        st,
        sid,
        &st.member(),
        &cert.digest(),
        Some(st.presence_now()),
    );
    st.emit_session(molt_core::SessionScope::Full);
    Some(())
}

fn note_cleanup(st: &mut State, sid: &str, seat: &str, digest: &str, at: Option<u64>) {
    let device = st.working_nostr_pk(seat);

    let record = st
        .vault_rx
        .status
        .retirement
        .entry(sid.to_string())
        .or_default();
    if record.digest != digest {
        *record = molt_core::vault::rotation::Retirement {
            digest: digest.into(),
            ..Default::default()
        };
    }
    if record.devices.get(seat) == Some(&device) {
        return;
    }
    if let Some(t) = at {
        record.activated_at = t;
    }
    record.devices.insert(seat.into(), device);
    super::receipts::persist(st);
    st.emit_session(molt_core::SessionScope::Full);
}

// Reaching a checkpoint can take days after signatures are collected.
// Count from successful local activation, falling back conservatively
// to the signed time if public observations were lost.
fn origin(st: &State, sid: &str, d: &VaultDeposit, initial: u64) -> u64 {
    let Some(e) = &d.epoch else { return initial };
    st.vault_rx
        .status
        .retirement
        .get(sid)
        .filter(|r| r.digest == e.digest())
        .map_or(e.activated_at, |r| e.activated_at.max(r.activated_at))
}

pub(crate) fn tick(st: &mut State) {
    if !eligible(st) {
        return;
    }
    let now = st.presence_now();
    if st
        .vault_rotation_tick
        .as_ref()
        .is_some_and(|(rid, t)| rid == &st.republic_id() && now >= *t && now - t < 10)
    {
        return;
    }
    st.vault_rotation_tick = Some((st.republic_id(), now));
    let initial_first = st.vault_rotation_cursor % 2 == 0;
    if initial_first {
        super::initial::tick(st);
    }
    st.supersede_stale_vault_cards();
    let v = st.vault_state();
    // Give each current deposit first access to the bounded control queue.
    let mut live: Vec<_> = v.current.values().collect();
    if !live.is_empty() {
        let start = st.vault_rotation_cursor % live.len();
        live.rotate_left(start);
        st.vault_rotation_cursor = st.vault_rotation_cursor.wrapping_add(1);
    }
    let mut cleanup = Vec::new();
    for sid in live {
        let Some(version) = v.versions.get(sid) else {
            continue;
        };
        let d = &version.deposit;
        let Some(initial) = d.protected_at else {
            continue;
        };
        if !v.is_current(sid) {
            continue;
        }

        if let Some(e) = &d.epoch {
            let digest = e.digest();
            if st.vault_rx.status.retirement.get(sid).is_some_and(|r| {
                r.digest == digest
                    && r.devices.get(&st.member()) == Some(&st.working_nostr_pk(&st.member()))
            }) {
                cleanup.push((sid, digest));
            } else {
                recover_cleanup(st, sid, d);
            }
        }
        if let Some(r) = load(st, sid) {
            if r.parent != parent(sid, d) {
                activate(st, sid, d, &r);
                continue;
            }
            vote(st, sid, d, &r);
        } else if !RotationSchedule::at(origin(st, sid, d, initial), now).due()
            && !d
                .epoch
                .as_ref()
                .is_some_and(|e| Some(e.devices.clone()) != devices(st))
            && (st.member() == d.depositor || !matches!(super::initial::held(st, d, sid), Some(None)))
        {
            continue;
        }
        advance(st, sid, d, None, true);
    }
    // Cleanup reports must never consume the last slot needed to rotate.
    for (sid, digest) in cleanup {
        if !publish(st, sid, format!("C{digest}")) {
            break;
        }
    }
    if !initial_first {
        super::initial::tick(st);
    }
}
pub(super) fn status(
    st: &State,
    sid: &str,
    d: &VaultDeposit,
) -> Option<molt_core::vault::rotation::RotationStatus> {
    use molt_core::vault::rotation::{RotationPhase as Phase, RotationStatus};
    let now = st.presence_now();
    let activated_at = origin(st, sid, d, d.protected_at?);
    let schedule = RotationSchedule::at(activated_at, now);
    let digest = parent(sid, d);
    let roster = st.vault_ctx()?.holders_in_genesis_order;
    let mut s = RotationStatus {
        frozen: d.frozen,
        paused: st.vault_paused(sid),
        secret_id: sid.into(),
        name: d.name.clone(),
        epoch: d.epoch.as_ref().map_or(0, |e| e.counter),
        activated_at,
        due_at: schedule.due_at,
        overdue_days: now.saturating_sub(schedule.due_at) / 86400,
        phase: Phase::Scheduled,
        missing: Vec::new(),
        required: roster.len(),
        wait_seconds: 0,
        insufficient: false,
        digest: digest.clone(),
        cleanup_pending: Vec::new(),
    };
    if d.epoch.is_some() {
        let cleanup = st
            .vault_rx
            .status
            .retirement
            .get(sid)
            .filter(|r| r.digest == digest);
        s.cleanup_pending = st
            .roster()
            .into_iter()
            .filter(|seat| {
                cleanup.and_then(|r| r.devices.get(seat)) != Some(&st.working_nostr_pk(seat))
            })
            .collect();
    }
    let round = load(st, sid);
    let cut = st
        .applied_payloads(Surface::Vault)
        .any(|p| (p["op"] == "rotate" || p["op"] == "abort_rotation") && p["secret_id"] == sid);
    if let Some(r) = &round {
        if r.parent != digest {
            s.phase = Phase::Cleanup;
            s.missing.push(st.member());
            s.required = 1;
            return Some(s);
        }
        let me = seat_x(&st.vault_ctx()?, &st.member())?;
        if let Some(h) = r.hello.get(&me) {
            s.wait_seconds = now.saturating_sub(h.started)
        }
        s.insufficient = r.hello.len() == roster.len()
            && r.hello.values().filter(|h| h.has).count() < usize::from(d.m);
    }
    if cut {
        s.phase = Phase::Checkpoint;
        s.missing = st.cut_wait().into_iter().map(|w| w.seat).collect();
        if s.missing.is_empty() {
            s.missing = st.roster()
        }
    } else if let Some(r) = round {
        if !r.disputed && r.hello.len() < roster.len() {
            s.phase = Phase::Joining;
            for (i, (seat, _, _)) in roster.into_iter().enumerate() {
                if !r.hello.contains_key(&u8::try_from(i + 1).ok()?) {
                    s.missing.push(seat)
                }
            }
            return Some(s);
        }
        let (phase, map) = if r.disputed {
            (Phase::Aborting, &r.aborts)
        } else if r.ready.len() < roster.len() {
            (Phase::Ready, &r.ready)
        } else if r.agreements.len() < roster.len() {
            (Phase::Transcript, &r.agreements)
        } else if r.stored.len() + 1 < roster.len() {
            (Phase::Storage, &r.stored)
        } else {
            (Phase::Confirm, &r.confirmed)
        };
        s.phase = phase;
        if phase == Phase::Storage {
            s.required -= 1
        }
        for (i, (seat, _, _)) in roster.into_iter().enumerate() {
            if phase == Phase::Storage && seat == d.depositor {
                continue;
            }
            if !map.contains_key(&u8::try_from(i + 1).ok()?) {
                s.missing.push(seat)
            }
        }
    } else if schedule.due() {
        s.phase = Phase::Ready;
        s.missing = st.roster();
        s.wait_seconds = now.saturating_sub(schedule.due_at);
    }
    Some(s)
}

/// Enrollment requires room for one complete activation including every
/// attestation, even if all seats co-sign the outer block as well.
pub(crate) fn proof_fits(roster: &[String], m: u8) -> bool {
    let n = roster.len();
    let Some(owner) = roster.iter().max_by_key(|s| encode(s).len()) else {
        return false;
    };
    let digest = "f".repeat(64);
    let signatures = vec!["f".repeat(128); n];
    let cert = EpochCertificate {
        secret_id: digest.clone(),
        depositor: owner.clone(),
        parent: digest.clone(),
        counter: u64::MAX,
        attempt: u64::MAX,
        nonce: digest.clone(),
        proposal: digest.clone(),
        devices: digest.clone(),
        transcript: digest.clone(),
        activated_at: u64::MAX,
        commitments: vec![digest; usize::from(m)],
        ready: signatures.clone(),
        stored: signatures[1..].to_vec(),
        confirmations: signatures,
    };
    let Ok(payload) = serde_json::to_value(VaultOp::Rotate(Box::new(cert))) else {
        return false;
    };
    crate::proposals::proposal_wire_bytes(Surface::Vault, &payload, roster, true)
        <= molt_net::relay_runtime::DEFAULT_SIZE_BUDGET
}
