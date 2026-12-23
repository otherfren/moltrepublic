// SPDX-License-Identifier: GPL-3.0-or-later

//! The post to and from partners: what is due goes out by one seat at a time,
//! two seats listen at each mailbox, and what they hear is stored before it
//! counts as read. Sealing, opening and the sockets are off the actor.
//!
//! Sending repeats until the DAO has nothing to say to that partner any more:
//! a relay may drop what it took.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use molt_core::diplomacy::{Contact, ModeValue, RELAYS_MAX};
use molt_core::ext_store::{DipRecord, ExtText, Inbound, MemberSecret, Sent};
use molt_core::vault::SecretBytes;
use molt_core::{put_bytes, Command, MoltError, Reply};
use molt_daokey::rand_core::SeedableRng;
use molt_daokey::seal::{self, Assembly, InboxPublic, InboxSecret, Mailbox, MAX_SECRETS};
use molt_net::dip_frames::Hash;
use molt_net::dip_lane::{DipLane, Mail, Partner};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};

use super::book::{invite, marks, own, Diplomacy};
use super::contact::{card_of, link_of, token_to, Gate};
use super::inbox_key::{self, held};
use crate::chain::finality::AppliedAt;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::{NotPut, Open};
use crate::State;

/// A decision that is not final may leave after this.
const STOOD_SECS: u64 = 600;
/// One beat counts at most this much.
const BEAT_MAX_SECS: u64 = 60;
/// Before the next seat steps in.
const STEP_SECS: u64 = 60;
const WAIT_FIRST_SECS: u64 = 60;
const WAIT_LAST_SECS: u64 = 6 * 3_600;
/// A seat tries itself after this, whatever the others say they did.
const OWN_SECS: u64 = 7 * 86_400;
/// A partner that repeats itself lacks our answer; answered this often.
const AGAIN_SECS: u64 = 3_600;
const LISTENERS: usize = 2;
const DAY: u64 = 86_400;
/// After a listener ended or could not start.
const RETRY_SECS: u64 = 60;
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// The seats in the order `about` gives them.
pub(super) fn order(about: &str, seats: &[String]) -> Vec<String> {
    let rank = |seat: &String| -> Hash {
        let mut pre = Vec::new();
        for part in ["molt-dip-order-v1", about, seat] {
            put_bytes(&mut pre, part.as_bytes());
        }
        Sha256::digest(&pre).into()
    };
    let mut out = seats.to_vec();
    out.sort_by_key(rank);
    out
}

/// The wait after attempt `k`: doubling, and off by up to a fifth.
fn pause(root: &str, k: u32) -> u64 {
    let wait = WAIT_FIRST_SECS.checked_shl(k.min(16)).unwrap_or(WAIT_LAST_SECS).min(WAIT_LAST_SECS);
    let roll = u64::from(Sha256::digest(format!("{root}/{k}").as_bytes())[0]);
    wait - wait / 5 + wait * 2 / 5 * roll / 255
}

/// An attempt as a mark tells of it, and when it was made on the running
/// clock: older than it says, as far as the other clocks tell when it is seen.
#[derive(Clone, Copy)]
struct Tried {
    sent: Sent,
    passed: u64,
}

impl Tried {
    fn note(old: Option<Self>, sent: Sent, now: u64, passed: u64) -> Self {
        let new = Self { sent, passed: passed.saturating_sub(now.saturating_sub(sent.at)) };
        old.filter(|t| t.sent == sent).unwrap_or(new)
    }
}

struct Stood {
    block: String,
    secs: u64,
}

/// A mailbox this seat may listen at.
#[derive(Clone, PartialEq, Eq)]
struct Spot {
    nonce: MemberSecret,
    relays: Vec<String>,
}

type Secrets = Vec<(u32, MemberSecret)>;

struct Ear {
    at: Spot,
    task: tokio::task::JoinHandle<()>,
    secrets: watch::Sender<Secrets>,
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What leaves in one attempt.
pub(super) struct Parcel {
    pub(super) peer: String,
    pub(super) relays: Vec<String>,
    /// The mailbox's nonce, or the link's token.
    pub(super) nonce: MemberSecret,
    inbox: InboxPublic,
    /// In this order, each with a time of its own.
    pub(super) envelopes: Vec<molt_daokey::SecretBytes>,
    root: String,
    k: u32,
}

/// The post's place in the engine.
#[derive(Default)]
pub(super) struct Post {
    /// The last beat, on the running clock, as `first`, `failed` and `ears_at`.
    beat: Option<u64>,
    /// By proposal: a number alone says nothing, another branch gives it to
    /// another vote.
    stood: BTreeMap<u64, Stood>,
    /// No time counts and nothing leaves.
    fork: bool,
    /// When a statement was first due here, and until when a failed attempt
    /// keeps this seat from it.
    first: BTreeMap<String, u64>,
    /// The latest attempt of anybody, and this seat's.
    tried: BTreeMap<(String, bool), Tried>,
    failed: BTreeMap<String, u64>,
    /// Attempts under way.
    busy: BTreeMap<String, Attempting>,
    /// Partners that repeated themselves.
    again: BTreeSet<String>,
    ears: BTreeMap<String, Ear>,
    ears_at: BTreeMap<String, u64>,
    /// Instead of the lane.
    #[cfg(test)]
    pub(super) out: Option<Vec<Parcel>>,
}

impl Post {
    pub(super) fn stood(&self, id: u64, block: &str) -> bool {
        !self.fork && self.stood.get(&id).is_some_and(|s| s.block == block && s.secs >= STOOD_SECS)
    }
}

/// Dropped, it says nothing more.
#[derive(Default)]
struct Attempting(Option<tokio::task::JoinHandle<()>>);

impl Drop for Attempting {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

struct Attempt {
    lane: DipLane,
    parcel: Parcel,
    scope: u64,
    cmd_tx: mpsc::Sender<crate::Envelope>,
}

impl Attempt {
    async fn run(self) {
        let done = self.send().await;
        let Self { parcel: Parcel { peer, root, k, .. }, scope, cmd_tx, .. } = self;
        if let Err(error) = &done {
            tracing::debug!(%peer, k, %error, "diplomacy_post=not_sent");
        }
        crate::send_internal(&cmd_tx, Command::NetDipSent { peer, root, k, ok: done.is_ok(), scope: Some(scope) }).await;
    }

    async fn send(&self) -> Result<(), String> {
        let p = &self.parcel;
        let mailbox = Mailbox::new(&hash_of(&p.nonce.0));
        let partner = Partner { id: p.peer.clone(), relays: p.relays.clone() };
        let seed = super::drive::random().ok_or("no random numbers")?;
        let mut rng = rand_chacha::ChaCha20Rng::from_seed(*seed);
        let prove = move |tag: &Hash, author: &Hash, event: &[u8]| mailbox.prove(tag, author, event).ok();
        let tags = Mailbox::new(&hash_of(&p.nonce.0));
        for (i, envelope) in p.envelopes.iter().enumerate() {
            if i > 0 {
                // a relay hands out one second's events in any order
                tokio::time::sleep(Duration::from_millis(1_100)).await;
            }
            if !self.due().await {
                return Err("no longer said".into());
            }
            let now = crate::now_secs();
            let tag = tags.tag(now);
            let events = seal::seal(&p.inbox, &tag, envelope, &mut rng).map_err(|e| e.to_string())?;
            self.lane.send(&partner, &tag, now, &events, &prove).await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

impl Attempt {
    /// Asked right before each envelope: the vote may be gone since.
    async fn due(&self) -> bool {
        let (reply, answer) = oneshot::channel();
        let cmd = Command::NetDipDue { peer: self.parcel.peer.clone(), root: self.parcel.root.clone(), scope: Some(self.scope) };
        self.cmd_tx.send(crate::Envelope { cmd, reply }).await.is_ok() && matches!(answer.await, Ok(Ok(_)))
    }
}

/// One mailbox's listener.
struct Listening {
    lane: DipLane,
    mailbox: String,
    at: Spot,
    since: u64,
    scope: u64,
    secrets: watch::Receiver<Secrets>,
    cmd_tx: mpsc::WeakSender<crate::Envelope>,
}

impl Listening {
    /// Ends when something was not stored: whoever comes next reads from the
    /// last time all was.
    async fn run(self) {
        let mailbox = Arc::new(Mailbox::new(&hash_of(&self.at.nonce.0)));
        let (tags, proves) = (mailbox.clone(), mailbox);
        let (tx, mut rx) = mpsc::channel(1);
        let partner = Partner { id: self.mailbox.clone(), relays: self.at.relays.clone() };
        let started = self.lane.listen(
            partner,
            Arc::new(move |since, now| tags.tags(since, now)),
            Arc::new(move |tag, author, event, proof| proves.proves(tag, author, event, proof)),
            self.since,
            tx,
        );
        let listener = match started {
            Ok(l) => l,
            Err(error) => return tracing::debug!(%error, "diplomacy_ear=not_started"),
        };
        let mut assembly = Assembly::default();
        let mut saved = self.since;
        let mut beat = tokio::time::interval(SAVE_EVERY);
        loop {
            tokio::select! {
                mail = rx.recv() => {
                    let Some(mail) = mail else { return };
                    if !self.take(&mut assembly, mail).await {
                        return;
                    }
                }
                _ = beat.tick() => {
                    // read before the queue is: it covers what is in there
                    let at = listener.read_to();
                    while let Ok(mail) = rx.try_recv() {
                        if !self.take(&mut assembly, mail).await {
                            return;
                        }
                    }
                    if at > saved && assembly.held() == 0 {
                        saved = at;
                        let read = Command::NetDipRead { mailbox: self.mailbox.clone(), at, scope: Some(self.scope) };
                        if !self.tell(read).await {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// `false`: not stored.
    async fn take(&self, assembly: &mut Assembly, mail: Mail) -> bool {
        let secrets = self.secrets.borrow().clone();
        let held = secrets.iter().filter_map(|(epoch, s)| Some(InboxSecret::new(*epoch, &hash_of_secret(s)?))).collect::<Vec<_>>();
        let part = held.chunks(MAX_SECRETS).find_map(|some| seal::open(some, &mail.tag, &mail.event).ok());
        let Some(part) = part else {
            tracing::debug!("diplomacy_mail=unopened");
            return true;
        };
        match assembly.add(part, crate::now_secs()) {
            Ok(Some(envelope)) => {
                let mail = Command::NetDipMail {
                    mailbox: self.mailbox.clone(),
                    envelope: SecretBytes(envelope.to_vec()),
                    scope: Some(self.scope),
                };
                self.tell(mail).await
            }
            _ => true,
        }
    }

    async fn tell(&self, cmd: Command) -> bool {
        let Some(cmd_tx) = self.cmd_tx.upgrade() else { return false };
        let (reply, answer) = oneshot::channel();
        cmd_tx.send(crate::Envelope { cmd, reply }).await.is_ok() && matches!(answer.await, Ok(Ok(_)))
    }
}

fn hash_of_secret(s: &MemberSecret) -> Option<Hash> {
    inbox_key::bytes(s).map(|b| *b)
}

fn envelope(stmt: &str, sig: &str) -> Option<molt_daokey::SecretBytes> {
    let mut signature = [0; 64];
    hex::decode_to_slice(sig, &mut signature).ok()?;
    let e = seal::Envelope { statement: hex::decode(stmt).ok()?, signature, text: Vec::new(), json: Vec::new(), second: None };
    e.encode().ok()
}

impl State {
    /// The running clock, at a height that leaves room for what was before
    /// the start.
    pub(super) fn dip_running(&self) -> u64 {
        self.passed_secs().saturating_add(1 << 40)
    }

    /// The seats heard lately, this one among them.
    pub(super) fn dip_online(&self) -> Vec<String> {
        self.roster().into_iter().filter(|m| self.member_online(m)).collect()
    }

    fn dip_near(&self, relays: &[String]) -> Vec<String> {
        self.dip_online().into_iter().filter(|m| self.member_relays(m).iter().any(|r| relays.contains(r))).collect()
    }

    /// Diplomacy's beat.
    pub(crate) fn dip_tick(&mut self, now: u64) {
        self.ext_beat::<Diplomacy>(now);
        if self.dip.ext.open.is_none() {
            self.dip.post = Post {
                #[cfg(test)]
                out: self.dip.post.out.take(),
                ..Post::default()
            };
            return;
        }
        self.dip_draw(now);
        self.dip_count();
        self.dip_stop();
        self.dip_send_due(now);
        self.dip_ears(now);
    }

    /// How long each decision that is not final has stood here.
    fn dip_count(&mut self) {
        let passed = self.dip_running();
        let step = self.dip.post.beat.replace(passed).map_or(0, |at| passed.saturating_sub(at).min(BEAT_MAX_SECS));
        let open: BTreeMap<u64, String> = self
            .dip_contacts()
            .iter()
            .filter_map(|(id, _)| match self.applied_at(*id) {
                AppliedAt::Held(h) if !self.is_final(h) => Some((*id, self.dip_block(h))),
                _ => None,
            })
            .collect();
        self.dip.post.stood.retain(|id, s| open.get(id) == Some(&s.block));
        self.dip.post.fork = !open.is_empty() && self.effects_fork_open(&self.fire_wait());
        let step = if self.dip.post.fork || self.dip_silent() { 0 } else { step };
        for (id, block) in open {
            let s = self.dip.post.stood.entry(id);
            // the beat before did not see a new one
            s.and_modify(|s| s.secs = s.secs.saturating_add(step)).or_insert(Stood { block, secs: 0 });
        }
    }

    /// What to say to `c` now, and the attempt it is at.
    fn dip_parcel(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> Option<(Parcel, Option<Sent>, Option<Sent>)> {
        let theirs = card_of(o, &c.pk).filter(|t| now < t.card.inbox_not_after)?;
        let said = self.dip_confirm(o, c, now)?;
        let root = said.reference();
        let entry = o.shelf.root(&hash_of(&root))?;
        let (confirm, _) = own(entry)?;
        let card = self.dip_own_card(o, now)?;
        let nonce = link_of(o, c).peer_nonce.map(MemberSecret).or_else(|| token_to(o, &c.pk))?;
        let sent = |m: &molt_core::ext_store::DipMark| m.sent;
        let last = marks(entry).filter_map(sent).max_by_key(|s| (s.k, s.at));
        let mine = marks(entry).find(|m| m.by == self.member()).and_then(sent);
        let parcel = Parcel {
            peer: c.peer.clone(),
            relays: c.relays.clone(),
            nonce,
            inbox: InboxPublic::new(theirs.card.inbox_epoch, hash_of(&theirs.card.inbox_pk)).ok()?,
            envelopes: vec![envelope(&card.stmt, &card.sig)?, envelope(&confirm.stmt, &confirm.sig)?],
            root,
            k: last.map_or(0, |s| s.k.saturating_add(1)),
        };
        Some((parcel, last, mine))
    }

    /// Ends attempts whose vote is gone or that a pause holds up.
    fn dip_stop(&mut self) {
        let mut said = BTreeSet::new();
        if !self.dip_silent() {
            said.extend(self.dip_contacts().into_iter().filter(|(id, _)| self.dip_gate(*id) == Gate::Due).map(|(_, c)| c.peer));
        }
        self.dip.post.busy.retain(|peer, _| said.contains(peer));
    }

    /// [`Command::NetDipDue`]: whether this statement is still what this
    /// partner is to hear.
    pub(crate) fn cmd_net_dip_due(&mut self, peer: &str, root: &str, scope: Option<u64>) -> Result<Reply, MoltError> {
        let now = self.presence_now();
        let said = || {
            let o = self.dip.ext.open.as_ref()?;
            let (_, c) = self.dip_contacts().into_iter().find(|(id, c)| c.peer == peer && self.dip_gate(*id) == Gate::Due)?;
            self.dip_parcel(o, &c, now)
        };
        let due = self.net_scope_current(scope) && !self.dip_silent() && said().is_some_and(|(p, ..)| p.root == root);
        if due { Ok(Reply::Ack) } else { Err(MoltError::Diplomacy(molt_core::diplomacy::DiplomacyRefusal::NoChange)) }
    }

    fn dip_send_due(&mut self, now: u64) {
        if self.dip_silent() {
            return;
        }
        let (me, passed) = (self.member(), self.dip_running());
        let mut due = Vec::new();
        let mut tried = BTreeMap::new();
        let mut roots = BTreeSet::new();
        for (id, c) in self.dip_contacts() {
            let Some(o) = self.dip.ext.open.as_ref().filter(|_| self.dip_gate(id) == Gate::Due) else { continue };
            let Some((parcel, last, mine)) = self.dip_parcel(o, &c, now) else { continue };
            roots.insert(parcel.root.clone());
            let post = &self.dip.post;
            let first = post.first.get(&parcel.root).copied().unwrap_or(passed);
            let mut note = |sent: Option<Sent>, own: bool| {
                let key = (parcel.root.clone(), own);
                let t = Tried::note(post.tried.get(&key).copied(), sent?, now, passed);
                tried.insert(key, t);
                Some(t.passed)
            };
            let (last_at, mine_at) = (note(last, false), note(mine, true));
            let seats = order(&parcel.root, &self.dip_near(&c.relays));
            let Some(at) = seats.iter().position(|s| *s == me) else { continue };
            let turn = usize::try_from(parcel.k).unwrap_or(0) % seats.len();
            let place = u64::try_from((at + seats.len() - turn) % seats.len()).unwrap_or(0);
            let base = last.zip(last_at).map_or(first, |(s, at)| at.saturating_add(pause(&parcel.root, s.k)));
            let asked = post.again.contains(&c.peer) && last_at.map_or(true, |at| passed >= at.saturating_add(AGAIN_SECS));
            let ready = passed >= base.saturating_add(place * STEP_SECS)
                || passed >= mine_at.unwrap_or(first).saturating_add(OWN_SECS)
                || asked;
            let held_up = post.busy.contains_key(&c.peer) || post.failed.get(&parcel.root).is_some_and(|until| passed < *until);
            if ready && !held_up {
                due.push(parcel);
            }
        }
        let post = &mut self.dip.post;
        post.again.clear();
        post.tried = tried;
        post.first.retain(|r, _| roots.contains(r));
        post.failed.retain(|r, _| roots.contains(r));
        for r in roots {
            post.first.entry(r).or_insert(passed);
        }
        for parcel in due {
            self.dip_send(parcel);
        }
    }

    fn dip_send(&mut self, parcel: Parcel) {
        #[cfg(test)]
        if let Some(out) = self.dip.post.out.as_mut() {
            let (peer, root, k) = (parcel.peer.clone(), parcel.root.clone(), parcel.k);
            out.push(parcel);
            self.dip.post.busy.insert(peer.clone(), Attempting::default());
            let _ = self.cmd_net_dip_sent(&peer, &root, k, true, None);
            return;
        }
        let (Ok(lane), Some(cmd_tx)) = (self.dip_lane(), self.cmd_tx.upgrade()) else { return };
        let peer = parcel.peer.clone();
        let task = tokio::spawn(Attempt { lane, parcel, scope: self.net_scope, cmd_tx }.run());
        self.dip.post.busy.insert(peer, Attempting(Some(task)));
    }

    fn dip_lane(&self) -> Result<DipLane, molt_net::NetError> {
        Ok(DipLane::new(self.dialer_for()?, self.relay_gate.gate()))
    }

    /// [`Command::NetDipSent`].
    pub(crate) fn cmd_net_dip_sent(&mut self, peer: &str, root: &str, k: u32, ok: bool, scope: Option<u64>) -> Result<Reply, MoltError> {
        if !self.net_scope_current(scope) {
            return Ok(Reply::Ack);
        }
        let now = self.presence_now();
        self.dip.post.busy.remove(peer);
        if ok {
            tracing::info!(%peer, k, "diplomacy_post=sent");
            self.with_ext::<Diplomacy, _>(|st, o| st.dip_mark(o, &hash_of(root), Some(Sent { k, at: now })));
        } else {
            let wait = pause(root, k.saturating_add(2));
            self.dip.post.failed.insert(root.to_string(), self.dip_running().saturating_add(wait));
        }
        Ok(Reply::Ack)
    }

    // --- listening ----------------------------------------------------------

    /// The DAO's mailboxes: one per contact, and one per open link of ours.
    fn dip_mailboxes(&self, o: &Open<Diplomacy>, now: u64) -> BTreeMap<String, Spot> {
        let card = self.dip_own_card(o, now).map(|c| c.card.relays).unwrap_or_default();
        let mut out = BTreeMap::new();
        for (id, c) in self.dip_contacts() {
            if self.dip_gate(id) == Gate::Due {
                // it sends to what our card says; an older card may be all it has
                let mut relays = card.clone();
                relays.extend(c.relays.into_iter().filter(|r| !card.contains(r)));
                relays.truncate(RELAYS_MAX);
                out.insert(c.peer, Spot { nonce: MemberSecret(c.nonce), relays });
            }
        }
        for (id, e) in o.shelf.roots() {
            if let Some(i) = invite(e).filter(|i| i.card.is_none() && !card.is_empty()) {
                out.insert(hex::encode(id), Spot { nonce: i.token.clone(), relays: card.clone() });
            }
        }
        out
    }

    /// Two seats per mailbox and day; the next steps in for a silent one.
    fn dip_listens(&self, mailbox: &str, relays: &[String], now: u64) -> bool {
        let me = self.member();
        order(&format!("{mailbox}/{}", now / DAY), &self.dip_near(relays)).iter().take(LISTENERS).any(|s| *s == me)
    }

    /// Paused, mail is still taken in; off, it is not.
    fn dip_ears(&mut self, now: u64) {
        #[cfg(test)]
        if self.dip.post.out.is_some() {
            return;
        }
        let ready = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced);
        let Some(o) = ready.filter(|_| self.diplomacy_mode().value != ModeValue::Off && !self.branch_abandoned()) else {
            self.dip.post.ears.clear();
            return;
        };
        let all = self.dip_mailboxes(o, now);
        let secrets: Secrets = held(o).into_iter().map(|k| (k.epoch, k.secret.clone())).collect();
        let mut read = o.shelf.meta.read.clone();
        let kept = read.len();
        read.retain(|m, _| all.contains_key(m));
        let pruned = read.len() != kept;
        let mine: BTreeMap<String, Spot> = all.into_iter().filter(|(m, b)| self.dip_listens(m, &b.relays, now)).collect();
        if let Some(o) = self.dip.ext.open.as_mut().filter(|_| pruned) {
            o.shelf.meta.read = read.clone();
            o.shelf.touch();
        }
        let passed = self.dip_running();
        let post = &mut self.dip.post;
        post.ears.retain(|m, ear| {
            let ended = ear.task.is_finished();
            if ended {
                post.ears_at.insert(m.clone(), passed.saturating_add(RETRY_SECS));
            }
            !ended && mine.get(m) == Some(&ear.at)
        });
        post.ears_at.retain(|_, until| passed < *until);
        for ear in post.ears.values() {
            ear.secrets.send_if_modified(|s| {
                let new = *s != secrets;
                if new {
                    s.clone_from(&secrets);
                }
                new
            });
        }
        let missing: Vec<(String, Spot)> =
            mine.into_iter().filter(|(m, _)| !post.ears.contains_key(m) && !post.ears_at.contains_key(m)).collect();
        if missing.is_empty() {
            return;
        }
        let Ok(lane) = self.dip_lane() else { return };
        for (mailbox, at) in missing {
            let (tx, rx) = watch::channel(secrets.clone());
            let since = read.get(&mailbox).copied().unwrap_or(0);
            let listening = Listening {
                lane: lane.clone(),
                mailbox: mailbox.clone(),
                at: at.clone(),
                since,
                scope: self.net_scope,
                secrets: rx,
                cmd_tx: self.cmd_tx.clone(),
            };
            self.dip.post.ears.insert(mailbox, Ear { at, task: tokio::spawn(listening.run()), secrets: tx });
        }
    }

    /// [`Command::NetDipRead`].
    pub(crate) fn cmd_net_dip_read(&mut self, mailbox: String, at: u64, scope: Option<u64>) -> Result<Reply, MoltError> {
        if self.net_scope_current(scope) {
            if let Some(o) = self.dip.ext.open.as_mut() {
                o.shelf.meta.read.insert(mailbox, at);
                o.shelf.touch();
            }
        }
        Ok(Reply::Ack)
    }

    /// [`Command::NetDipMail`]. An error means it was not stored and has to
    /// be read again; what is refused is done with.
    pub(crate) fn cmd_net_dip_mail(&mut self, mailbox: &str, envelope: &SecretBytes, scope: Option<u64>) -> Result<Reply, MoltError> {
        if !self.net_scope_current(scope) || self.diplomacy_mode().value == ModeValue::Off {
            return Ok(Reply::Ack);
        }
        let now = self.presence_now();
        let behind = MoltError::Diplomacy(molt_core::diplomacy::DiplomacyRefusal::StoreBehind);
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return Err(behind) };
        let text = |b: Vec<u8>| if b.is_empty() { Ok(None) } else { String::from_utf8(b).map(|t| Some(ExtText(t))) };
        let read = seal::Envelope::decode(&envelope.0).ok().and_then(|e| {
            Some(Inbound {
                stmt: hex::encode(&e.statement),
                sig: hex::encode(e.signature),
                new_sig: e.second.map(hex::encode),
                text: text(e.text).ok()?,
                json: text(e.json).ok()?,
            })
        });
        let Some((inbound, said)) = read.and_then(|i| i.statement().ok().map(|s| (i, s))) else {
            tracing::debug!("diplomacy_mail=malformed");
            return Ok(Reply::Ack);
        };
        let contact = self.dip_contacts().into_iter().map(|(_, c)| c).find(|c| c.peer == mailbox);
        let link = o.shelf.root(&hash_of(mailbox)).and_then(invite).is_some();
        if contact.as_ref().is_some_and(|c| c.pk != said.from()) || contact.is_none() && !link {
            tracing::debug!("diplomacy_mail=another_sender");
            return Ok(Reply::Ack);
        }
        let digest = said.digest();
        if o.shelf.root(&hash_of(&digest)).is_some() {
            if let Some(c) = contact.filter(|_| said.to().is_some()) {
                self.dip.post.again.insert(c.peer);
            }
            return Ok(Reply::Ack);
        }
        let from_link = if link { Some(mailbox.to_string()) } else { None };
        let Some(arrival) = self.dip_arrival(digest.clone(), from_link, now) else { return Err(behind) };
        match self.ext_put::<Diplomacy>(vec![DipRecord::Inbound(inbound), DipRecord::Arrival(arrival)]) {
            Ok(()) => tracing::info!(statement = %&digest[..8], "diplomacy_mail=stored"),
            Err(NotPut::Disk) => return Err(MoltError::Diplomacy(molt_core::diplomacy::DiplomacyRefusal::NotWritten)),
            Err(NotPut::NotOpen) => return Err(behind),
            // the partner says it again
            Err(why) => tracing::info!(statement = %&digest[..8], %why, "diplomacy_mail=refused"),
        }
        Ok(Reply::Ack)
    }
}

#[cfg(test)]
impl Parcel {
    pub(super) fn attempt(&self) -> u32 {
        self.k
    }

    pub(super) fn root(&self) -> &str {
        &self.root
    }
}

#[cfg(test)]
impl State {
    pub(super) fn dip_mailbox_of(&self, nonce: &MemberSecret) -> Option<String> {
        let o = self.dip.ext.open.as_ref()?;
        self.dip_mailboxes(o, self.presence_now()).into_iter().find(|(_, at)| at.nonce == *nonce).map(|(m, _)| m)
    }

    pub(super) fn dip_parcel_of(&self, contact: usize) -> Option<Parcel> {
        let c = self.dip_contacts().into_iter().nth(contact)?.1;
        self.dip_parcel(self.dip.ext.open.as_ref()?, &c, self.presence_now()).map(|(p, ..)| p)
    }
}
