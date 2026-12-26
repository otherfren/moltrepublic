// SPDX-License-Identifier: GPL-3.0-or-later

//! The post to and from partners: what is due goes out by one seat at a time,
//! two seats listen at each mailbox, and what they hear is stored before it
//! counts as read. Sealing, opening and the sockets are off the actor.
//!
//! A statement is sent until the partner acknowledges it: a relay may drop
//! what it took. A receipt goes once, and again when the partner repeats.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use molt_core::diplomacy::{DiplomacyRefusal, ModeValue, Said, Statement, RELAYS_MAX};
use molt_core::ext_store::{Book, DipRecord, ExtText, Inbound, MemberSecret, Receipt, Sent, Side, EXT_FILES_CAP};
use molt_core::vault::SecretBytes;
use molt_core::{put_bytes, Command, MoltError, Reply};
use molt_daokey::rand_core::SeedableRng;
use molt_daokey::seal::{self, Assembly, InboxPublic, InboxSecret, Mailbox, MAX_SECRETS};
use molt_net::dip_frames::Hash;
use molt_net::dip_lane::{DipLane, Mail, Partner};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};

use super::beside::{letter, letter_of, Beside, Load};
use super::book::{content_hash, invite, marks, own, own_by, receipt, Diplomacy, End};
use super::contact::{is_acknowledged, refused, token_to, Gate};
use super::group::Party;
use super::inbox_key::{self, held};
use crate::chain::finality::AppliedAt;
use crate::ext_store::shelf::{hash_of, Stood};
use crate::ext_store::{NotPut, Open};
use crate::State;

/// A decision that is not final may leave after this.
const STOOD_SECS: u64 = 600;
/// One beat counts at most this much.
const BEAT_MAX_SECS: u64 = 60;
/// A restart costs a wait at most this much.
const STOOD_STEP_SECS: u64 = 60;
/// Before the next seat steps in.
const STEP_SECS: u64 = 60;
const WAIT_FIRST_SECS: u64 = 60;
const WAIT_LAST_SECS: u64 = 6 * 3_600;
/// A seat tries itself after this, whatever the others say they did.
const OWN_SECS: u64 = 86_400;
/// A partner that is heard is there: it gets what it lacks this soon.
const AGAIN_SECS: u64 = 3_600;
/// One that repeats itself lacks our receipt; it goes out again this often.
const RECEIPT_SECS: u64 = 600;
/// Repeats of deleted messages of one partner answered at once.
const ECHOES_PER_PARTNER: usize = 64;
const LISTENERS: usize = 2;
/// A seat silent for longer is off: every seat reports its head within
/// `CHAIN_BEACON_SECS` and a minute, and one report may be lost.
const OFF_SECS: u64 = 2 * crate::chain::CHAIN_BEACON_SECS + 120;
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
pub(super) fn pause(root: &str, k: u32) -> u64 {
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

/// A mailbox this seat may listen at.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Spot {
    pub(super) nonce: MemberSecret,
    pub(super) relays: Vec<String>,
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

/// One thing a partner is to hear.
enum What {
    /// The card, and the confirm that names it.
    Confirm,
    /// One of our statements, alone: an end, or a limit.
    Notice,
    /// Our new key and its card.
    Rekey,
    /// Our message of this id.
    Message(String),
    /// The receipt for the partner's statement under this root.
    Receipt,
    /// The same for a deleted one.
    Echo,
}

/// What is due, and how often it was tried.
struct Due {
    peer: String,
    relays: Vec<String>,
    /// The mailbox's nonce, or the link's token.
    nonce: MemberSecret,
    inbox: (u32, String),
    root: String,
    what: What,
    last: Option<Sent>,
    mine: Option<Sent>,
}

impl Due {
    fn k(&self) -> u32 {
        self.last.map_or(0, |s| s.k.saturating_add(1))
    }
}

/// A repeat of a deleted message, and the receipt for it.
struct Echo {
    peer: String,
    said: Statement,
    sig: String,
    heard: bool,
    sent: Option<u64>,
}

/// What leaves in one attempt.
pub(super) struct Parcel {
    pub(super) peer: String,
    pub(super) relays: Vec<String>,
    pub(super) nonce: MemberSecret,
    pub(super) inbox: InboxPublic,
    /// In this order, each with a time of its own.
    pub(super) envelopes: Vec<molt_daokey::SecretBytes>,
    pub(super) root: String,
    pub(super) k: u32,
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
    /// Attempts under way, one per partner, and what each sends.
    busy: BTreeMap<String, (String, Attempting)>,
    /// When a partner was heard last.
    pub(super) heard: BTreeMap<String, u64>,
    pub(super) beside: Beside,
    /// Statements of partners that came again, and when.
    again: BTreeMap<String, u64>,
    echoes: BTreeMap<String, Echo>,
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
pub(super) struct Attempting(Option<tokio::task::JoinHandle<()>>, Arc<AtomicBool>);

impl Attempting {
    #[cfg(test)]
    pub(super) fn endless() -> Self {
        Self(Some(tokio::spawn(std::future::pending())), Arc::default())
    }

    /// One that is over.
    #[cfg(test)]
    pub(super) fn done(went: bool) -> Self {
        Self(None, Arc::new(AtomicBool::new(went)))
    }

    pub(super) fn is_over(&self) -> bool {
        self.0.as_ref().map_or(true, tokio::task::JoinHandle::is_finished)
    }

    /// Whether a relay took all of it; only for [`Attempt::beside`].
    pub(super) fn went(&self) -> bool {
        self.1.load(Ordering::Acquire)
    }
}

impl Drop for Attempting {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

impl Parcel {
    fn mailbox(&self) -> Result<Mailbox, &'static str> {
        inbox_key::bytes(&self.nonce).map(|n| Mailbox::new(&n)).ok_or("no mailbox")
    }
}

pub(super) struct Attempt {
    lane: DipLane,
    parcel: Parcel,
    scope: u64,
    cmd_tx: mpsc::Sender<crate::Envelope>,
}

/// The way to one partner's mailbox.
pub(super) struct Line {
    lane: DipLane,
    partner: Partner,
    tags: Arc<Mailbox>,
    inbox: InboxPublic,
    rng: rand_chacha::ChaCha20Rng,
}

impl Line {
    fn new(lane: DipLane, p: &Parcel) -> Result<Self, String> {
        let seed = super::drive::random().ok_or("no random numbers")?;
        Ok(Self {
            lane,
            partner: Partner { id: p.peer.clone(), relays: p.relays.clone() },
            tags: Arc::new(p.mailbox()?),
            inbox: p.inbox.clone(),
            rng: rand_chacha::ChaCha20Rng::from_seed(*seed),
        })
    }

    pub(super) async fn send(&mut self, envelope: &molt_daokey::SecretBytes) -> Result<(), String> {
        let now = crate::now_secs();
        let tag = self.tags.tag(now);
        let mailbox = self.tags.clone();
        let prove = move |tag: &Hash, author: &Hash, event: &[u8]| mailbox.prove(tag, author, event).ok();
        let events = seal::seal(&self.inbox, &tag, envelope, &mut self.rng).map_err(|e| e.to_string())?;
        self.lane.send(&self.partner, &tag, now, &events, &prove).await.map_err(|e| e.to_string())
    }
}

impl Attempt {
    /// What nobody waits for: pieces, as long as their message is due, or a
    /// word that is said again.
    async fn beside(self, load: Option<Load>, went: Arc<AtomicBool>) {
        let done = match Line::new(self.lane.clone(), &self.parcel) {
            Ok(mut line) => match load {
                Some(load) => load.run(&mut line, &self).await,
                None => self.say(&mut line, false).await,
            },
            Err(e) => Err(e),
        };
        match done {
            Ok(()) => went.store(true, Ordering::Release),
            Err(error) => tracing::debug!(peer = %self.parcel.peer, %error, "diplomacy_post=not_sent"),
        }
    }

    async fn run(self) {
        let done = self.send().await;
        let Self { parcel: Parcel { peer, root, k, .. }, scope, cmd_tx, .. } = self;
        if let Err(error) = &done {
            tracing::debug!(%peer, k, %error, "diplomacy_post=not_sent");
        }
        crate::send_internal(&cmd_tx, Command::NetDipSent { peer, root, k, ok: done.is_ok(), scope: Some(scope) }).await;
    }

    async fn send(&self) -> Result<(), String> {
        self.say(&mut Line::new(self.lane.clone(), &self.parcel)?, true).await
    }

    async fn say(&self, line: &mut Line, asks: bool) -> Result<(), String> {
        for (i, envelope) in self.parcel.envelopes.iter().enumerate() {
            if i > 0 {
                // a relay hands out one second's events in any order
                tokio::time::sleep(Duration::from_millis(1_100)).await;
            }
            if asks && !self.due().await {
                return Err("no longer said".into());
            }
            line.send(envelope).await?;
        }
        Ok(())
    }
}

impl Attempt {
    /// Asked right before each envelope: the vote may be gone since.
    pub(super) async fn due(&self) -> bool {
        let (reply, answer) = oneshot::channel();
        let cmd = Command::NetDipDue { peer: self.parcel.peer.clone(), root: self.parcel.root.clone(), scope: Some(self.scope) };
        self.cmd_tx.send(crate::Envelope::internal(cmd, reply)).await.is_ok() && matches!(answer.await, Ok(Ok(_)))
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
        let Some(nonce) = inbox_key::bytes(&self.at.nonce) else { return };
        let mailbox = Arc::new(Mailbox::new(&nonce));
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
        let held = secrets.iter().filter_map(|(epoch, s)| Some(InboxSecret::new(*epoch, &*inbox_key::bytes(s)?))).collect::<Vec<_>>();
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
        cmd_tx.send(crate::Envelope::internal(cmd, reply)).await.is_ok() && matches!(answer.await, Ok(Ok(_)))
    }
}

fn envelope(stmt: Vec<u8>, sig: &str, second: Option<&str>, text: Option<ExtText>, json: Option<ExtText>) -> Option<molt_daokey::SecretBytes> {
    plain(stmt, sig, second, text, json)?.encode().ok()
}

fn plain(stmt: Vec<u8>, sig: &str, second: Option<&str>, text: Option<ExtText>, json: Option<ExtText>) -> Option<seal::Envelope> {
    let bytes64 = |sig: &str| {
        let mut out = [0; 64];
        hex::decode_to_slice(sig, &mut out).ok().map(|()| out)
    };
    let signature = bytes64(sig)?;
    let second = second.map(|s| bytes64(s).ok_or(())).transpose().ok()?;
    let bytes = |t: Option<ExtText>| t.map(|t| t.0.into_bytes()).unwrap_or_default();
    Some(seal::Envelope { statement: stmt, signature, text: bytes(text), json: bytes(json), second })
}

impl State {
    /// The running clock, at a height that leaves room for what was before
    /// the start.
    pub(super) fn dip_running(&self) -> u64 {
        self.ext_clock()
    }

    /// The seats heard lately, this one among them.
    pub(super) fn dip_online(&self) -> Vec<String> {
        self.roster().into_iter().filter(|m| self.member_online(m)).collect()
    }

    /// Whether this seat can be expected to do its part now: heard within
    /// [`OFF_SECS`], and not let back in without having shown that block yet.
    pub(super) fn dip_able(&self, member: &str) -> bool {
        let heard = || self.presence_now().saturating_sub(self.member_last_seen(member)) <= OFF_SECS;
        let level = || self.dip_group().restored.get(member).map_or(true, |at| self.on_branch_height(member).is_some_and(|h| h >= *at));
        member == self.member() || self.member_online(member) && heard() && level()
    }

    /// Two that see this differently both act: a partner takes in each statement
    /// once.
    pub(super) fn dip_near(&self, relays: &[String]) -> Vec<String> {
        self.roster().into_iter().filter(|m| self.dip_able(m)).filter(|m| self.member_relays(m).iter().any(|r| relays.contains(r))).collect()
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
        self.note_held(Book::Diplomacy);
        self.dip_draw(now);
        self.dip_count();
        self.dip_stop(now);
        self.dip_send_due(now);
        self.dip_beside_tick(now);
        self.dip_ears(now);
        if self.dip.ext.open.as_mut().is_some_and(|o| std::mem::take(&mut o.gone)) {
            self.check.pruned = false;
        }
        let news = self.dip.ext.open.as_mut().map(|o| o.take_news()).unwrap_or_default();
        if !news.is_empty() {
            self.emit_session(crate::SessionScope::Full);
            self.partner_woke(&news);
        }
    }

    /// How long each decision has stood here. One that was final has stood
    /// long enough: after a restart nothing is, until every seat is heard.
    fn dip_count(&mut self) {
        let passed = self.dip_running();
        let last = self.dip.post.beat.replace(passed);
        if last.is_none() {
            self.dip.post.stood = self.dip.ext.open.as_ref().map(|o| o.shelf.meta.stood.clone()).unwrap_or_default();
        }
        let step = last.map_or(0, |at| passed.saturating_sub(at).min(BEAT_MAX_SECS));
        let g = self.dip_group();
        let mode = g.modes.iter().rposition(|(id, _)| self.dip_gate(*id) == Gate::Due).unwrap_or(0);
        let modes = g.modes.iter().skip(mode).map(|(id, _)| (*id, true));
        let held: BTreeMap<u64, (String, bool, bool)> = self
            .dip_decisions()
            .into_iter()
            .chain(modes)
            .filter_map(|(id, ends)| match self.dip_applied(id) {
                (AppliedAt::Held(h), block) => Some((id, (block, ends, self.is_final(h)))),
                _ => None,
            })
            .collect();
        self.dip.post.stood.retain(|id, s| held.get(id).is_some_and(|(block, ..)| *block == s.block));
        self.dip.post.fork = held.values().any(|(.., is_final)| !is_final) && self.effects_fork_open(&self.fire_wait());
        let step = if self.dip.post.fork || self.dip_mute() { 0 } else { step };
        let paused = self.dip_silent();
        for (id, (block, ends, is_final)) in held {
            let step = if is_final { STOOD_SECS } else if paused && !ends { 0 } else { step };
            // the beat before did not see a new one
            let new = Stood { block, secs: if is_final { STOOD_SECS } else { 0 } };
            self.dip.post.stood.entry(id).and_modify(|s| s.secs = s.secs.saturating_add(step).min(STOOD_SECS)).or_insert(new);
        }
        let whole = |s: &Stood| Stood { block: s.block.clone(), secs: s.secs - s.secs % STOOD_STEP_SECS };
        let stood: BTreeMap<u64, Stood> = self.dip.post.stood.iter().map(|(id, s)| (*id, whole(s))).collect();
        if let Some(o) = self.dip.ext.open.as_mut().filter(|o| o.shelf.meta.stood != stood) {
            o.shelf.meta.stood = stood;
            o.shelf.touch();
        }
    }

    /// What each partner is to hear now, the first thing first. Built from
    /// the chain and the store alone, so a taken-back vote or an ended
    /// connection is gone from it at once.
    fn dip_dues(&self, o: &Open<Diplomacy>, now: u64, only: Option<&str>) -> Vec<Due> {
        let mut out = Vec::new();
        // a block this seat lacks may take back what it would say
        if self.dip_mute() || self.dao_chain_waits() {
            return out;
        }
        let (g, ix, mode) = (self.dip_group(), o.shelf.index(), self.dip_mode());
        let mut receipts: BTreeMap<&str, Vec<(String, What)>> = BTreeMap::new();
        let again = self.dip.post.again.keys().map(|r| hash_of(r)).filter(|r| !ix.unsaid.contains(r));
        for root in ix.unsaid.iter().copied().chain(again) {
            let signed = o.shelf.root(&root).is_some_and(|e| receipt(e, Side::Ours).is_some());
            let Some(t) = ix.inbound(&root).filter(|t| signed && (mode != ModeValue::Off || matches!(t.said.said(), Said::Separate))) else { continue };
            receipts.entry(t.said.from()).or_default().push((hex::encode(root), What::Receipt));
        }
        for p in g.parties().filter(|p| only.map_or(true, |peer| p.contact().peer == peer)) {
            let c = p.contact();
            let heard = match p {
                Party::Live(id, _) => self.dip_gate(id) == Gate::Due,
                Party::Ended(_) => self.dip_lingers(o, p, now),
            };
            let Some(theirs) = self.dip_card_of(o, c, now).filter(|_| heard) else { continue };
            let link = self.dip_link(o, c);
            let Some(nonce) = link.peer_nonce.clone().map(MemberSecret).or_else(|| token_to(o, &c.pk).filter(|_| p.is_live())) else {
                continue;
            };
            // signed, and the partner does not say it has it
            let open = |s: &Statement| {
                let root = s.reference();
                (o.shelf.root(&hash_of(&root)).is_some() && !is_acknowledged(o, &s.digest())).then_some(root)
            };
            let mut items: Vec<(String, What)> = Vec::new();
            if let Party::Ended(e) = p {
                let notice = self.dip_notice(o, c).filter(|_| self.dip_gate(e.id) == Gate::Due);
                items.extend(notice.and_then(|s| open(&s)).map(|root| (root, What::Notice)));
            } else if mode == ModeValue::On && !self.dip_ended_by_partner(o, c) {
                // first: the card that comes next is of the key it tells of
                let rekey = self.dip_rekey(o, c).filter(|s| heard && !self.dip_unsigned(o, s) && self.dip_own_card(o, now).is_some());
                items.extend(rekey.and_then(|s| open(&s)).map(|root| (root, What::Rekey)));
                let said = self.dip_confirm(o, c, now).map(|s| (s.reference(), is_acknowledged(o, &s.digest())));
                let said = said.filter(|(root, known)| o.shelf.root(&hash_of(root)).is_some() && !(*known && link.active));
                items.extend(said.map(|(root, _)| (root, What::Confirm)));
            }
            for pk in self.dip_priors(o, c).iter().chain([&c.pk]) {
                items.extend(receipts.remove(pk.as_str()).unwrap_or_default());
            }
            let echoes = self.dip.post.echoes.iter().filter(|(_, e)| e.peer == c.peer && e.heard && mode != ModeValue::Off);
            items.extend(echoes.map(|(root, _)| (root.clone(), What::Echo)));
            if mode == ModeValue::On && p.is_live() {
                items.extend(self.dip_limit(o, c).and_then(|s| open(&s)).map(|root| (root, What::Notice)));
                let to = g.messages.iter().filter(|d| d.message.peer == c.peer);
                let said = to.filter_map(|d| Some((self.dip_message_due(o, &g, d)?, d)));
                items.extend(said.filter_map(|(s, d)| Some((open(&s)?, What::Message(d.message.id.clone())))));
            }
            for (root, what) in items {
                let sent = |m: &molt_core::ext_store::DipMark| m.sent;
                let e = o.shelf.root(&hash_of(&root));
                // its mark may have found no room among the others'
                let tried = self.dip.post.tried.get(&(root.clone(), true)).map(|t| t.sent);
                out.push(Due {
                    peer: c.peer.clone(),
                    relays: c.relays.clone(),
                    nonce: nonce.clone(),
                    inbox: (theirs.card.inbox_epoch, theirs.card.inbox_pk.clone()),
                    last: e.into_iter().flat_map(marks).filter_map(sent).chain(tried).max_by_key(|s| (s.k, s.at)),
                    mine: e.into_iter().flat_map(marks).find(|m| m.by == self.member()).and_then(sent).or(tried),
                    root,
                    what,
                });
            }
        }
        out
    }

    #[cfg(test)]
    pub(super) fn dip_dues_len(&self, o: &Open<Diplomacy>, now: u64) -> usize {
        self.dip_dues(o, now, None).len()
    }

    fn dip_parcel(&self, o: &Open<Diplomacy>, due: &Due, now: u64) -> Option<Parcel> {
        let root = hash_of(&due.root);
        let ours = || {
            let s = own(o.shelf.root(&root)?)?;
            Some((hex::decode(&s.stmt).ok()?, s.sig.clone()))
        };
        let alone = |(stmt, sig): (Vec<u8>, String)| Some(vec![envelope(stmt, &sig, None, None, None)?]);
        let envelopes = match &due.what {
            What::Notice => alone(ours()?)?,
            What::Rekey => {
                let (e, card) = (o.shelf.root(&root)?, self.dip_own_card(o, now)?);
                let said = &o.shelf.index().own(&root)?.said;
                let sigs: Vec<&str> = said.signers().into_iter().filter_map(|k| Some(own_by(e, k)?.sig.as_str())).collect();
                let [old, new] = sigs.as_slice() else { return None };
                vec![
                    envelope(said.to_bytes(), old, Some(new), None, None)?,
                    envelope(hex::decode(&card.stmt).ok()?, &card.sig, None, None, None)?,
                ]
            }
            What::Confirm => {
                let card = self.dip_own_card(o, now)?;
                let mut both = vec![envelope(hex::decode(&card.stmt).ok()?, &card.sig, None, None, None)?];
                both.extend(alone(ours()?)?);
                both
            }
            What::Message(id) => {
                let bytes = self.ext_bytes(o, &content_hash(o.shelf.root(&hash_of(id))?)?)?;
                let DipRecord::Content(c) = DipRecord::from_bytes(&bytes).ok()? else { return None };
                let (stmt, sig) = ours()?;
                if c.files.is_empty() {
                    vec![envelope(stmt, &sig, None, c.text, c.json)?]
                } else {
                    vec![letter_of(plain(stmt, &sig, None, c.text, c.json)?, &c.files, &c.salt)?]
                }
            }
            What::Receipt => {
                let sig = receipt(o.shelf.root(&root)?, Side::Ours)?.sig.clone();
                alone((o.shelf.index().inbound(&root)?.said.receipt()?.to_bytes(), sig))?
            }
            What::Echo => {
                let e = self.dip.post.echoes.get(&due.root)?;
                alone((e.said.to_bytes(), e.sig.clone()))?
            }
        };
        Some(Parcel {
            peer: due.peer.clone(),
            relays: due.relays.clone(),
            nonce: due.nonce.clone(),
            inbox: InboxPublic::new(due.inbox.0, hash_of(&due.inbox.1)).ok()?,
            envelopes,
            root: due.root.clone(),
            k: due.k(),
        })
    }

    /// Ends attempts whose vote or connection is gone, or that a pause holds
    /// up.
    fn dip_stop(&mut self, now: u64) {
        if self.dip.post.busy.is_empty() {
            return;
        }
        let dues = self.dip.ext.open.as_ref().map(|o| self.dip_dues(o, now, None)).unwrap_or_default();
        self.dip.post.busy.retain(|peer, (root, _)| dues.iter().any(|d| d.peer == *peer && d.root == *root));
    }

    /// [`Command::NetDipDue`]: whether this statement is still what this
    /// partner is to hear.
    pub(crate) fn cmd_net_dip_due(&mut self, peer: &str, root: &str, scope: Option<u64>) -> Result<Reply, MoltError> {
        let now = self.presence_now();
        let said = || self.dip.ext.open.as_ref().is_some_and(|o| self.dip_dues(o, now, Some(peer)).iter().any(|d| d.root == root));
        if self.net_scope_current(scope) && said() { Ok(Reply::Ack) } else { Err(refused(DiplomacyRefusal::NoChange)) }
    }

    fn dip_send_due(&mut self, now: u64) {
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let (me, passed) = (self.member(), self.dip_running());
        let (mut parcels, mut tried, mut roots) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        let post = &self.dip.post;
        let mut near: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for due in self.dip_dues(o, now, None) {
            roots.insert(due.root.clone());
            let first = post.first.get(&due.root).copied().unwrap_or(passed);
            let mut note = |sent: Option<Sent>, own: bool| {
                let key = (due.root.clone(), own);
                let t = Tried::note(post.tried.get(&key).copied(), sent?, now, passed);
                tried.insert(key, t);
                Some(t.passed)
            };
            let (last_at, mine_at) = (note(due.last, false), note(due.mine, true));
            let failed = post.failed.get(&due.root).is_some_and(|until| passed < *until);
            if failed || post.busy.contains_key(&due.peer) || parcels.contains_key(&due.peer) {
                continue;
            }
            let near = near.entry(due.peer.clone()).or_insert_with(|| self.dip_near(&due.relays));
            let seats = order(&due.root, near);
            let Some(at) = seats.iter().position(|s| *s == me) else { continue };
            let turn = usize::try_from(due.k()).unwrap_or(0) % seats.len();
            let later = u64::try_from((at + seats.len() - turn) % seats.len()).unwrap_or(0) * STEP_SECS;
            let ready = match due.what {
                What::Echo => post.echoes.get(&due.root).is_some_and(|e| e.sent.map_or(true, |at| passed >= at.saturating_add(RECEIPT_SECS))),
                What::Receipt => {
                    let from = match (last_at, post.again.get(&due.root)) {
                        (None, _) => Some(first),
                        (Some(last), Some(heard)) if *heard > last => Some(last.saturating_add(RECEIPT_SECS).max(*heard)),
                        _ => None,
                    };
                    from.is_some_and(|from| passed >= from.saturating_add(later))
                }
                _ => {
                    let base = due.last.zip(last_at).map_or(first, |(s, at)| at.saturating_add(pause(&due.root, s.k)));
                    // the first ones spread over the day
                    let share = u64::try_from(at + 1).unwrap_or(1) * OWN_SECS / u64::try_from(seats.len()).unwrap_or(1);
                    let own = mine_at.map_or(first.saturating_add(share), |at| at.saturating_add(OWN_SECS));
                    let there = post.heard.get(&due.peer).zip(last_at).filter(|(heard, last)| *heard >= last);
                    passed >= base.saturating_add(later)
                        || passed >= own
                        || there.is_some_and(|(_, last)| passed >= last.saturating_add(AGAIN_SECS).saturating_add(later))
                }
            };
            if ready {
                match self.dip_parcel(o, &due, now) {
                    Some(parcel) => drop(parcels.insert(due.peer.clone(), parcel)),
                    None => tracing::warn!(peer = %due.peer, "diplomacy_post=not_built"),
                }
            }
        }
        let answered = |root: &String, heard: &u64| {
            let last = tried.get(&(root.clone(), false)).map(|t: &Tried| t.passed);
            last.map_or(roots.contains(root), |last| *heard > last)
        };
        let again: BTreeMap<String, u64> = post.again.iter().filter(|(r, h)| answered(r, h)).map(|(r, h)| (r.clone(), *h)).collect();
        let g = self.dip_group();
        let post = &mut self.dip.post;
        post.again = again;
        post.echoes.retain(|_, e| g.peer(&e.peer).is_some() && e.heard || e.sent.is_some_and(|at| passed < at.saturating_add(RECEIPT_SECS)));
        post.tried = tried;
        post.first.retain(|r, _| roots.contains(r));
        post.failed.retain(|r, _| roots.contains(r));
        for r in roots {
            post.first.entry(r).or_insert(passed);
        }
        for parcel in parcels.into_values() {
            self.dip_send(parcel);
        }
    }

    fn dip_send(&mut self, parcel: Parcel) {
        let (peer, root) = (parcel.peer.clone(), parcel.root.clone());
        #[cfg(test)]
        if let Some(out) = self.dip.post.out.as_mut() {
            let k = parcel.k;
            out.push(parcel);
            self.dip.post.busy.insert(peer.clone(), (root.clone(), Attempting::default()));
            let _ = self.cmd_net_dip_sent(&peer, &root, k, true, None);
            return;
        }
        let (Ok(lane), Some(cmd_tx)) = (self.dip_lane(), self.cmd_tx.upgrade()) else { return };
        let task = tokio::spawn(Attempt { lane, parcel, scope: self.net_scope, cmd_tx }.run());
        self.dip.post.busy.insert(peer, (root, Attempting(Some(task), Arc::default())));
    }

    /// Something that goes beside the statements.
    pub(super) fn dip_spawn(&self, parcel: Parcel, load: Option<Load>) -> Option<Attempting> {
        let (lane, cmd_tx) = (self.dip_lane().ok()?, self.cmd_tx.upgrade()?);
        let went = Arc::<AtomicBool>::default();
        let task = tokio::spawn(Attempt { lane, parcel, scope: self.net_scope, cmd_tx }.beside(load, went.clone()));
        Some(Attempting(Some(task), went))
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
        let passed = self.dip_running();
        if self.dip.post.busy.get(peer).is_some_and(|(r, _)| r == root) {
            self.dip.post.busy.remove(peer);
        }
        if let Some(e) = self.dip.post.echoes.get_mut(root) {
            (e.heard, e.sent) = (false, Some(passed));
        } else if ok {
            tracing::info!(%peer, k, "diplomacy_post=sent");
            let sent = Sent { k, at: now };
            self.dip.post.tried.insert((root.to_string(), true), Tried { sent, passed });
            self.with_ext::<Diplomacy, _>(|st, o| st.dip_mark(o, &hash_of(root), Some(sent)));
            let first = self.dip.post.first.get(root).copied();
            self.dip_push(peer, root, k, first);
        } else {
            let wait = pause(root, k.saturating_add(2));
            self.dip.post.failed.insert(root.to_string(), passed.saturating_add(wait));
        }
        Ok(Reply::Ack)
    }

    // --- listening ----------------------------------------------------------

    /// The DAO's mailboxes: one per contact, also of one that may not know
    /// yet that it ended, and one per open link of ours.
    pub(super) fn dip_mailboxes(&self, o: &Open<Diplomacy>, now: u64) -> BTreeMap<String, Spot> {
        let card = self.dip_own_card(o, now).map(|c| c.card.relays).unwrap_or_default();
        let mut out = BTreeMap::new();
        for p in self.dip_group().parties() {
            let hears = match p {
                Party::Live(id, _) => self.dip_gate(id) == Gate::Due,
                Party::Ended(_) => self.dip_lingers(o, p, now),
            };
            if hears {
                let c = p.contact();
                // it sends to what our card says; an older card may be all it has
                let mut relays = card.clone();
                relays.extend(c.relays.iter().filter(|r| !card.contains(r)).cloned());
                relays.truncate(RELAYS_MAX);
                out.insert(c.peer.clone(), Spot { nonce: MemberSecret(c.nonce.clone()), relays });
            }
        }
        if self.diplomacy_mode().value == ModeValue::Off || card.is_empty() {
            return out;
        }
        for id in &o.shelf.index().links {
            if let Some(i) = o.shelf.root(id).and_then(invite) {
                out.insert(hex::encode(id), Spot { nonce: i.token.clone(), relays: card.clone() });
            }
        }
        out
    }

    /// Two seats per mailbox and day; the next steps in for a silent one.
    /// Where one of them is on v0.2.1, a seat that knows the envelopes of files
    /// listens as well.
    pub(super) fn dip_listens(&self, mailbox: &str, relays: &[String], now: u64) -> bool {
        let line = self.dip_listeners(mailbox, relays, now);
        let is_old = |s: &String| self.seat_announced(s, EXT_FILES_CAP) == Some(false);
        line.contains(&self.member()) || line.iter().any(is_old) && self.dip_file_listeners(mailbox, relays, now).contains(&self.member())
    }

    pub(super) fn dip_listeners(&self, mailbox: &str, relays: &[String], now: u64) -> Vec<String> {
        let mut all = order(&format!("{mailbox}/{}", now / DAY), &self.dip_near(relays));
        all.truncate(LISTENERS);
        all
    }

    /// The two that files are left to: seats that know their envelopes.
    pub(super) fn dip_file_listeners(&self, mailbox: &str, relays: &[String], now: u64) -> Vec<String> {
        let mut near = self.dip_near(relays);
        near.retain(|s| self.dip_speaks_aside(s));
        let mut all = order(&format!("{mailbox}/{}", now / DAY), &near);
        all.truncate(LISTENERS);
        all
    }

    /// Paused, mail is still taken in; off, an end and receipts are.
    fn dip_ears(&mut self, now: u64) {
        #[cfg(test)]
        if self.dip.post.out.is_some() {
            return;
        }
        let Some(o) = self.dip.ext.open.as_ref().filter(|_| !self.dip_mute()) else {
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
        if !self.net_scope_current(scope) {
            return Ok(Reply::Ack);
        }
        let now = self.presence_now();
        let behind = refused(DiplomacyRefusal::StoreBehind);
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return Err(behind) };
        let text = |b: Vec<u8>| if b.is_empty() { Ok(None) } else { String::from_utf8(b).map(|t| Some(ExtText(t))) };
        let (plain, files, key) = match seal::Enclosure::decode(&envelope.0) {
            Ok(e @ seal::Enclosure::Letter { .. }) => match letter(e) {
                Some((e, files, key)) => (Ok(e), files, Some(key)),
                None => return Ok(Reply::Ack),
            },
            Ok(e) => return self.dip_enclosed(mailbox, e, now),
            Err(_) => (seal::Envelope::decode(&envelope.0), Vec::new(), None),
        };
        let read = plain.ok().and_then(|e| {
            Some(Inbound {
                stmt: hex::encode(&e.statement),
                sig: hex::encode(e.signature),
                new_sig: e.second.map(hex::encode),
                text: text(e.text).ok()?,
                json: text(e.json).ok()?,
                files,
                key,
            })
        });
        let Some((inbound, said)) = read.and_then(|i| i.statement().ok().map(|s| (i, s))) else {
            tracing::debug!("diplomacy_mail=malformed");
            return Ok(Reply::Ack);
        };
        let off = self.diplomacy_mode().value == ModeValue::Off;
        if off && !matches!(said.said(), Said::Separate | Said::Receipt { .. }) {
            return Ok(Reply::Ack);
        }
        let g = self.dip_group();
        let contact = g.peer(mailbox).map(|p| p.contact());
        let link = o.shelf.index().links.contains(&hash_of(mailbox));
        if contact.is_some_and(|c| !self.dip_heard(o, c, &said, now)) || contact.is_none() && !link {
            tracing::debug!("diplomacy_mail=another_sender");
            return Ok(Reply::Ack);
        }
        let digest = said.digest();
        let root = hash_of(&digest);
        // the card of one we ended may still be here, and come by a new link
        let anew = link && !super::contact::came_by(o, said.from(), mailbox);
        let repeated = !anew && o.shelf.index().inbound(&root).is_some();
        let deleted = o.shelf.tomb(&root).map(|t| t.kind.clone());
        let passed = self.dip_running();
        if let Some(c) = contact {
            self.dip.post.heard.insert(c.peer.clone(), passed);
            if let (Some(End::Heard { receipt: Some(sig), .. }), Some(receipt)) = (&deleted, said.receipt()) {
                let echoes = &mut self.dip.post.echoes;
                let taken = echoes.values().filter(|e| e.peer == c.peer).count();
                if taken < ECHOES_PER_PARTNER || echoes.contains_key(&digest) {
                    let e = echoes.entry(digest.clone());
                    e.or_insert_with(|| Echo { peer: c.peer.clone(), said: receipt, sig: sig.clone(), heard: true, sent: None }).heard = true;
                }
            }
        }
        if deleted.is_some() {
            return Ok(Reply::Ack);
        }
        if repeated {
            if contact.is_some() && said.to().is_some() {
                self.dip.post.again.insert(digest, passed);
            }
            return Ok(Reply::Ack);
        }
        if let Said::Receipt { digest: of } = said.said() {
            let r = Receipt { digest: of.clone(), side: Side::Theirs, sig: inbound.sig };
            return match self.ext_put::<Diplomacy>(vec![DipRecord::Receipt(r)]) {
                Ok(()) => {
                    tracing::info!(%mailbox, statement = %&of[..8], "diplomacy_post=acknowledged");
                    Ok(Reply::Ack)
                }
                Err(NotPut::Disk) => Err(refused(DiplomacyRefusal::NotWritten)),
                Err(NotPut::NotOpen) => Err(behind),
                Err(why) => {
                    tracing::debug!(statement = %&of[..8], %why, "diplomacy_receipt=refused");
                    Ok(Reply::Ack)
                }
            };
        }
        let from_link = if link { Some(mailbox.to_string()) } else { None };
        let Some(arrival) = self.dip_arrival(digest.clone(), from_link, now) else { return Err(behind) };
        match self.ext_put::<Diplomacy>(vec![DipRecord::Inbound(inbound), DipRecord::Arrival(arrival)]) {
            Ok(()) => {
                tracing::info!(statement = %&digest[..8], "diplomacy_mail=stored");
                self.dip_files_follow(&root);
            }
            Err(NotPut::Disk) => return Err(refused(DiplomacyRefusal::NotWritten)),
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

    /// What contact number `contact` is to hear first.
    pub(super) fn dip_parcel_of(&self, contact: usize) -> Option<Parcel> {
        let c = self.dip_contacts().into_iter().nth(contact)?.1;
        let (o, now) = (self.dip.ext.open.as_ref()?, self.presence_now());
        self.dip_parcel(o, self.dip_dues(o, now, Some(&c.peer)).first()?, now)
    }
}
