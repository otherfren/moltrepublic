// SPDX-License-Identifier: GPL-3.0-or-later
//! One volatile session per protected version. Only a current grant and an
//! authenticated reader request can cause a holder to send a response.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use molt_core::vault::{VaultCtx, VaultDeposit, VaultGrant};
use molt_vault::{Share, VaultSecretKey};
use serde::{Deserialize, Serialize};

use super::{commitments, os_rng, seat_x, LiveGrant, ASK_EVERY_SECS, FINAL_WAIT_MAX_SECS};
use crate::{vault::rotation, State};

// Leave the existing finality wait intact, with room for a retry.
const LIFETIME: Duration = Duration::from_secs(FINAL_WAIT_MAX_SECS + 3600);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Frame {
    Ask(Request),
    Reply { gid: String, enc: String },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    gid: String,
    pub(super) epoch: String,
    pub(super) devices: String,
    pub(super) nonce: String,
    pub(super) pk: String,
    sig: String,
}

pub(super) struct ReaderSession {
    pub(super) request: Request,
    pub(super) sk: VaultSecretKey,
    started: Instant,
    answers: BTreeMap<String, Share>,
}

fn epoch(dep: &VaultDeposit, sid: &str) -> String {
    dep.epoch.as_ref().map_or_else(|| sid.to_string(), |e| e.digest())
}

impl Request {
    // The empty holder names the reader's signed request. Each response
    // uses the authenticated MLS sender as its holder.
    pub(super) fn binding(&self, st: &State, grant: &VaultGrant, holder: &str) -> Vec<u8> {
        let mut bytes = b"molt-vault-grant-session-v1\0".to_vec();
        for field in [
            st.republic_id().as_str(),
            &grant.secret_id,
            &self.epoch,
            &self.gid,
            &grant.reader,
            &self.devices,
            &self.pk,
            &self.nonce,
            holder,
        ] {
            molt_core::put_bytes(&mut bytes, field.as_bytes());
        }
        bytes
    }

    pub(super) fn authentic(&self, st: &State, grant: &VaultGrant, ctx: &VaultCtx) -> bool {
        let Some((_, identity, _)) = ctx
            .holders_in_genesis_order
            .iter()
            .find(|(seat, _, _)| seat == &grant.reader)
        else {
            return false;
        };
        self.gid == grant.grant_id
            && self.nonce.len() == 64
            && hex::decode(&self.nonce).is_ok()
            && molt_storage::identity_verify(identity, &self.binding(st, grant, ""), &self.sig)
            && molt_vault::canonical_vault_pk(&self.pk).is_ok()
    }

    fn matches(&self, st: &State, sid: &str, dep: &VaultDeposit) -> bool {
        dep.protected_at.is_some()
            && !dep.frozen
            && !st.vault_paused(sid)
            && self.epoch == epoch(dep, sid)
            && rotation::devices(st).as_ref() == Some(&self.devices)
    }
}

impl ReaderSession {
    pub(super) fn new(st: &State, g: &VaultGrant, epoch: String, devices: String) -> Option<Self> {
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        getrandom::getrandom(seed.as_mut()).ok()?;
        let (sk, pk) = molt_vault::vault_keypair(&seed);
        let mut nonce = [0u8; 32];
        getrandom::getrandom(&mut nonce).ok()?;
        let mut request = Request {
            gid: g.grant_id.clone(),
            epoch,
            devices,
            pk,
            nonce: hex::encode(nonce),
            sig: String::new(),
        };
        request.sig = molt_storage::identity_sign(st.identity_sk.as_ref()?, &request.binding(st, g, ""));
        Some(Self {
            request,
            sk,
            started: Instant::now(),
            answers: BTreeMap::new(),
        })
    }

    fn current(&self, st: &State, g: &VaultGrant, dep: &VaultDeposit) -> bool {
        self.started.elapsed() < LIFETIME
            && g.grant_id == self.request.gid
            && g.reader == st.member()
            && self.request.matches(st, &g.secret_id, dep)
    }

    pub(super) fn answers(&self, st: &State, g: &VaultGrant, dep: &VaultDeposit) -> Option<&BTreeMap<String, Share>> {
        self.current(st, g, dep).then_some(&self.answers)
    }
}

fn send(st: &mut State, sid: &str, frame: &Frame) -> bool {
    serde_json::to_string(frame).is_ok_and(|body| rotation::publish(st, sid, format!("G{body}")))
}

pub(super) fn ask(st: &mut State, g: &VaultGrant, dep: &VaultDeposit) {
    if !rotation::eligible(st) || dep.frozen || st.vault_paused(&g.secret_id) {
        return;
    }
    let sid = &g.secret_id;
    if !st
        .grants_rt_ref()
        .and_then(|rt| rt.sessions.get(sid))
        .is_some_and(|s| s.current(st, g, dep))
    {
        st.end_vault_session(sid);
        let Some(session) = rotation::devices(st).and_then(|d| ReaderSession::new(st, g, epoch(dep, sid), d)) else {
            return;
        };
        st.grants_rt().sessions.insert(sid.clone(), session);
    }
    let now = crate::now_secs();
    let rt = st.grants_rt();
    if rt
        .last_ask
        .get(&g.grant_id)
        .is_some_and(|t| now.saturating_sub(*t) < ASK_EVERY_SECS)
    {
        return;
    }
    let Some(frame) = rt.sessions.get(sid).map(|s| Frame::Ask(s.request.clone())) else {
        return;
    };
    if send(st, sid, &frame) {
        st.grants_rt().last_ask.insert(g.grant_id.clone(), now);
    }
}

pub(super) fn answer(st: &mut State, live: &LiveGrant, ctx: &VaultCtx) -> bool {
    let g = &live.grant;
    let Some((started, req)) = st.grants_rt().requests.get(&g.grant_id).cloned() else {
        return false;
    };
    if started.elapsed() >= LIFETIME || !rotation::eligible(st) || !req.matches(st, &g.secret_id, &live.deposit) {
        return false;
    }
    let Some(share) = st.vault_my_share(&live.deposit, ctx) else {
        return false;
    };
    let aad = req.binding(st, g, &st.member());
    let Some(enc) = os_rng().and_then(|mut rng| molt_vault::seal_resp(&req.pk, &share, &aad, &mut rng).ok()) else {
        return false;
    };
    if !send(
        st,
        &g.secret_id,
        &Frame::Reply {
            gid: g.grant_id.clone(),
            enc: hex::encode(enc),
        },
    ) {
        return false;
    }
    let rt = st.grants_rt();
    rt.requests.remove(&g.grant_id);
    rt.asked
        .insert((g.grant_id.clone(), g.reader.clone()), crate::now_secs());
    true
}

pub(in crate::vault) fn on_session(st: &mut State, from: &str, sid: &str, body: &str) {
    if !rotation::eligible(st) {
        return;
    }
    let (Some(ctx), Ok(frame)) = (st.vault_ctx(), serde_json::from_str::<Frame>(body)) else {
        return;
    };
    let gid = match &frame {
        Frame::Ask(req) => &req.gid,
        Frame::Reply { gid, .. } => gid,
    };
    let Some(live) = st.live_grant(gid) else {
        return;
    };
    let g = &live.grant;
    if !live.valid || g.secret_id != sid || live.deposit.protected_at.is_none() {
        return;
    }
    match frame {
        Frame::Ask(req) => {
            if from != g.reader || !live.deposit.holders.contains(&st.member()) || !req.matches(st, sid, &live.deposit)
            {
                return;
            }
            let now = crate::now_secs();
            let rt = st.grants_rt();
            rt.asked.retain(|_, t| now.saturating_sub(*t) < ASK_EVERY_SECS);
            if rt.asked.contains_key(&(g.grant_id.clone(), g.reader.clone())) || !req.authentic(st, g, &ctx) {
                return;
            }
            let rt = st.grants_rt();
            rt.requests.insert(g.grant_id.clone(), (Instant::now(), req));
            rt.refused.remove(&g.grant_id);
            st.vault_answer_if_due(&live);
        }
        Frame::Reply { enc, .. } => {
            if from == g.reader || !live.deposit.holders.iter().any(|h| h == from) {
                return;
            }
            let Some(s) = st.grants_rt_ref().and_then(|rt| rt.sessions.get(sid)) else {
                return;
            };
            if !s.current(st, g, &live.deposit) || s.answers.contains_key(from) {
                return;
            }
            let aad = s.request.binding(st, g, from);
            let Some(share) = hex::decode(enc)
                .ok()
                .and_then(|b| molt_vault::open_resp(&s.sk, &b, &aad).ok())
            else {
                return;
            };
            let (Some(c), Some(x)) = (commitments(&live.deposit), seat_x(&ctx, from)) else {
                return;
            };
            if !molt_vault::verify_share(&c, x, &share) {
                return;
            }
            let Some(s) = st.grants_rt().sessions.get_mut(sid) else {
                return;
            };
            s.answers.insert(from.to_string(), share);
            if st.vault_have(sid) >= live.deposit.m && st.grants_rt().readable.insert(sid.to_string()) {
                st.emit(molt_core::Event::VaultReadable {
                    secret_id: sid.to_string(),
                });
            }
            st.emit_session(crate::SessionScope::Full);
        }
    }
}

impl State {
    pub(in crate::vault) fn end_vault_session(&mut self, sid: &str) {
        let rt = self.grants_rt();
        if let Some(s) = rt.sessions.remove(sid) {
            rt.last_ask.remove(&s.request.gid);
            rt.readable.remove(sid);
        }
    }
}

pub(super) fn displaced(st: &mut State, gid: &str) {
    let rt = st.grants_rt();
    rt.requests.remove(gid);
    let stale = rt
        .sessions
        .iter()
        .find(|(_, s)| s.request.gid == gid)
        .map(|(sid, _)| sid.clone());
    if let Some(sid) = stale {
        st.end_vault_session(&sid);
    }
}

pub(super) fn prune(st: &mut State) {
    let Some(rt) = st.grants_rt_ref() else {
        return;
    };
    if rt.sessions.is_empty() && rt.requests.is_empty() {
        return;
    }
    let vs = st.vault_state();
    let live = |gid: &str| State::live_grant_in(&vs, gid).filter(|l| l.valid);
    let stale: Vec<_> = rt
        .sessions
        .iter()
        .filter(|(_, s)| !live(&s.request.gid).is_some_and(|l| s.current(st, &l.grant, &l.deposit)))
        .map(|(sid, _)| sid.clone())
        .collect();
    let expired: Vec<_> = rt
        .requests
        .iter()
        .filter(|(gid, (t, r))| {
            t.elapsed() >= LIFETIME || !live(gid).is_some_and(|l| r.matches(st, &l.grant.secret_id, &l.deposit))
        })
        .map(|(gid, _)| gid.clone())
        .collect();
    for sid in stale {
        st.end_vault_session(&sid);
    }
    for gid in expired {
        st.grants_rt().requests.remove(&gid);
    }
}

impl State {
    /// Local custody failures prevent responses, never redistribution.
    pub(crate) fn vault_paused(&self, sid: &str) -> bool {
        if self.grants_rt_ref().is_some_and(|rt| rt.pause_failed.contains(sid)) {
            return true;
        }
        let Some(id) = hex::decode(sid).ok().and_then(|b| b.try_into().ok()) else {
            return true;
        };
        self.active
            .as_ref()
            .and_then(|a| a.handle.vault_paused_blocking(id).ok())
            != Some(false)
    }

    fn set_vault_pause(&mut self, sid: &str, pause: bool) -> Result<(), molt_core::MoltError> {
        if pause {
            self.grants_rt().pause_failed.insert(sid.to_string());
            prune(self);
        }
        let id = hex::decode(sid).ok().and_then(|b| b.try_into().ok());
        if let Some((id, a)) = id.zip(self.active.as_ref()) {
            if a.handle.set_vault_paused_blocking(id, pause).is_ok() {
                self.grants_rt().pause_failed.remove(sid);
                return Ok(());
            }
        }
        Err(molt_core::MoltError::Engine(
            "vault: could not persist local pause".into(),
        ))
    }

    pub(in crate::vault) fn check_vault_freeze(
        &self,
        payload: &serde_json::Value,
    ) -> Result<(String, bool), molt_core::MoltError> {
        use molt_core::{
            vault::{VaultOp, VaultRefusal},
            MoltError,
        };
        let ctx = self.require_vault()?;
        let VaultOp::Freeze { secret_id, frozen } =
            crate::vault::deposit::check_vault_op(&self.republic_id(), 0, payload, &ctx)
                .map_err(MoltError::BadPayload)?
        else {
            return Err(MoltError::Vault(VaultRefusal::UnknownOp));
        };
        self.check_rotation_transition(payload).map_err(MoltError::BadPayload)?;
        Ok((secret_id, frozen))
    }

    pub(crate) fn propose_vault_freeze(
        &mut self,
        payload: serde_json::Value,
    ) -> Result<molt_core::Reply, molt_core::MoltError> {
        let (sid, frozen) = self.check_vault_freeze(&payload)?;
        if frozen {
            // A failed vote or interrupted send leaves this device paused.
            self.set_vault_pause(&sid, true)?;
            let _ = rotation::request(self, &sid);
        }
        self.propose_payload(molt_core::Surface::Vault, payload)
    }

    /// Whether this seat asked for a freeze of `sid` after card `id` was
    /// made: a new id is above every id its seat has seen.
    fn pause_newer_than(&self, id: u64, sid: &str) -> bool {
        let me = self.member();
        self.proposals.iter().any(|(card, p)| {
            *card > id
                && p.surface == molt_core::Surface::Vault
                && p.by == me
                && p.payload["op"] == "freeze"
                && p.payload["frozen"] == true
                && p.payload["secret_id"] == sid
        })
    }

    pub(in crate::vault) fn apply_vault_freeze(&mut self, id: u64, sid: &str, frozen: bool) {
        let vs = self.vault_state();
        if !vs.is_current(sid)
            || !vs
                .versions
                .get(sid)
                .is_some_and(|v| v.deposit.protected_at.is_some() && v.deposit.frozen == frozen)
        {
            return;
        }
        if !frozen && self.vault_paused(sid) && !self.pause_newer_than(id, sid) && self.set_vault_pause(sid, false).is_err() {
            tracing::warn!(secret_id=%sid, "vault: local replies still paused");
        }
        prune(self);
    }
}
