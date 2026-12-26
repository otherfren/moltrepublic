// SPDX-License-Identifier: GPL-3.0-or-later

//! What goes between two DAOs beside the signed statements
//! (`docs/16_external_files.md`, "Between DAOs"): the pieces of a message's
//! files, the question for those that stay away, what the builds can take, and
//! the logo. All but the pieces may be lost: it is said again.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use base64::Engine as _;
use molt_core::diplomacy::{profile_of, Contact, ModeValue};
use molt_core::ext_store::{
    abilities_ok, DipRecord, ExtFile, ExtText, MemberSecret, PartnerAbilities, PartnerLogo, EXT_FILES_CAP, LOGO_MAX, LOGO_MIME,
    LOGO_NAME,
};
use molt_core::{MoltError, Reply};
use molt_daokey::seal::{Enclosure, InboxPublic, Range, MAX_PIECES};
use molt_net::ext_frames::Hash;
use molt_net::file_plane::{ext_file_key, ext_files_key, seal_piece, Manifest};
use molt_storage::ext_blobs::ExtBlobs;
use molt_storage::identity_sign;
use sha2::{Digest, Sha256};

use super::book::{abilities, content, logo, Diplomacy};
use super::contact::{card_of, Gate, Signed};
use super::group::Party;
use super::post::{order, Attempting, Parcel};
use crate::ext_store::files::FileId;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// Between two enclosures of pieces, 300 KB each: an eighth of what a partner
/// reads.
const PIECES_EVERY: Duration = Duration::from_secs(8);
/// After a relay took nothing, and how often in a row.
const TRY_AGAIN: Duration = Duration::from_secs(60);
const TRIES: u32 = 5;
/// A partner is asked for what stays away, then half as often each time.
const WANT_SECS: u64 = 600;
const WANT_LAST_SECS: u64 = 6 * 3_600;
/// A file nobody asks for goes out again.
const AGAIN_SECS: u64 = 86_400;
/// Of each piece a partner gets so many a day.
const SERVED_A_DAY: u64 = 4;
/// What our builds can take is said this often.
const ABLE_SECS: u64 = 3 * 86_400;
/// Not believed any more after this.
const ABLE_LAST_SECS: u64 = 30 * 86_400;
/// A newer word for the same is written down only so often.
const ABLE_NOTE_SECS: u64 = 86_400;
/// The logo goes along so often, in turns of [`ABLE_SECS`].
const LOGO_TURNS: u64 = 5;

/// What our seat said last to a partner, and what it knew then.
#[derive(Clone, PartialEq, Eq)]
struct Told {
    turn: u64,
    names: Vec<String>,
    card: String,
    theirs: Option<Vec<String>>,
}

/// The question for the pieces of one message.
struct Lack {
    held: usize,
    since: u64,
    asked: u32,
}

/// The wants of a partner for one message.
#[derive(Default)]
struct Wants {
    times: usize,
    /// When it was counted last.
    heard: u64,
    served: Option<u64>,
    day: u64,
    pieces: u64,
}

/// This traffic's place in the engine.
#[derive(Default)]
pub(super) struct Beside {
    told: BTreeMap<String, Told>,
    /// By message; and when its files went out unasked, from this seat.
    lacks: BTreeMap<Hash, Lack>,
    wants: BTreeMap<Hash, Wants>,
    pushed: BTreeMap<Hash, u64>,
    /// Pieces under way: one message per partner.
    loads: BTreeMap<String, (Hash, Attempting)>,
    /// The rest that is under way.
    small: Vec<(String, Attempting)>,
    /// Our logo as last looked at: its proposal, and its hash if it may be shown.
    logo: std::sync::Mutex<Option<(u64, Option<String>)>>,
    /// Instead of the lane.
    #[cfg(test)]
    pub(super) out: Vec<Parcel>,
}

/// Pieces of one file, `first` to `last`, to send.
struct Item {
    place: u8,
    id: FileId,
    name: String,
    key: [u8; 32],
    ranges: Vec<(u32, u32)>,
}

/// Pieces on their way to a partner.
pub(super) struct Load {
    blobs: ExtBlobs,
    message: [u8; 32],
    items: Vec<Item>,
}

impl Load {
    /// Sends it, an enclosure at a time, as long as the partner is to hear it.
    pub(super) async fn run(self, line: &mut super::post::Line, due: &super::post::Attempt) -> Result<(), String> {
        let load = std::sync::Arc::new(self);
        for (item, pieces) in load.plan() {
            let mut tries = 0;
            loop {
                if !due.due().await {
                    return Err("no longer said".into());
                }
                let (l, p) = (load.clone(), pieces.clone());
                let sealed = tokio::task::spawn_blocking(move || l.enclose(item, &p)).await.map_err(|e| e.to_string())??;
                let sent = line.send(&sealed).await;
                tries += 1;
                match sent {
                    Ok(()) => break,
                    Err(e) if tries >= TRIES => return Err(e),
                    Err(_) => tokio::time::sleep(TRY_AGAIN).await,
                }
            }
            tokio::time::sleep(PIECES_EVERY).await;
        }
        Ok(())
    }

    /// The pieces of each enclosure, by item.
    fn plan(&self) -> Vec<(usize, Vec<u32>)> {
        let of = |i: &Item| -> Vec<Vec<u32>> {
            let all: Vec<u32> = i.ranges.iter().flat_map(|(a, b)| *a..=*b).collect();
            all.chunks(MAX_PIECES).map(<[u32]>::to_vec).collect()
        };
        self.items.iter().enumerate().flat_map(|(n, i)| of(i).into_iter().map(move |c| (n, c))).collect()
    }

    fn enclose(&self, item: usize, pieces: &[u32]) -> Result<molt_daokey::SecretBytes, String> {
        let i = self.items.get(item).ok_or("no such file")?;
        let count = Manifest::piece_count_for(i.id.size);
        let mut file = self.blobs.read(&i.name, &i.id.sha256, i.id.size).map_err(|e| e.to_string())?;
        let mut sealed = Vec::with_capacity(pieces.len());
        for n in pieces {
            let plain = file.piece(*n).map_err(|e| e.to_string())?;
            let text = seal_piece(&i.key, *n, count, &plain).map_err(|e| e.to_string())?;
            sealed.push(base64::engine::general_purpose::STANDARD.decode(text).map_err(|e| e.to_string())?);
        }
        Enclosure::Pieces { message: self.message, file: i.place, sealed }.encode().map_err(|e| e.to_string())
    }
}

/// An image that may be shown: PNG, JPEG or WebP, within bounds, and it opens.
pub(super) fn is_logo(bytes: &[u8]) -> bool {
    use image::ImageFormat::{Jpeg, Png, WebP};
    const EDGE_MAX: u32 = 2_048;
    if bytes.is_empty() || u64::try_from(bytes.len()).map_or(true, |n| n > LOGO_MAX) {
        return false;
    }
    let Ok(format) = image::guess_format(bytes) else { return false };
    if !matches!(format, Png | Jpeg | WebP) {
        return false;
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(EDGE_MAX), Some(EDGE_MAX));
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    reader.decode().is_ok_and(|i| i.width() > 0 && i.height() > 0)
}

/// A message with files as the partner's DAO sent it.
pub(super) fn letter(e: Enclosure) -> Option<(molt_daokey::seal::Envelope, Vec<ExtFile>, MemberSecret)> {
    let Enclosure::Letter { envelope, files, key } = e else { return None };
    let files: Vec<ExtFile> = serde_json::from_slice(&files).ok()?;
    (!files.is_empty()).then(|| (envelope, files, MemberSecret(hex::encode(key))))
}

fn sha256(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

impl State {
    /// Our image as the chain holds it: its proposal and its bytes.
    fn dip_image(&self) -> Option<(u64, &serde_json::Value)> {
        let all = self.chain.applied.get(&molt_core::Surface::Organization)?;
        let op = |v: &serde_json::Value| v.get("op").and_then(serde_json::Value::as_str).map(str::to_string);
        let (id, v) = all.iter().rev().find(|(_, v)| matches!(op(v).as_deref(), Some("set_image" | "remove_image")))?;
        (op(v).as_deref() == Some("set_image")).then_some(((*id)?, v))
    }

    /// The hash of the logo our next card names: the profile shows it, its
    /// block is final, and it may be shown.
    pub(super) fn dip_logo_hash(&self) -> Option<String> {
        profile_of(&self.chain.diplomacy.group).filter(|p| p.logo)?;
        let (id, v) = self.dip_image()?;
        if !self.dao_settled(id) {
            return None;
        }
        let mut seen = self.dip.post.beside.logo.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.as_ref().map_or(true, |(of, _)| *of != id) {
            let hash = crate::proposals::image_bytes(v).filter(|b| is_logo(b)).map(|b| sha256(&b));
            *seen = Some((id, hash));
        }
        seen.as_ref().and_then(|(_, hash)| hash.clone())
    }

    /// The profile is to show the logo, and no card can: it is over 200 KB, or
    /// no PNG, JPEG or WebP.
    #[cfg_attr(not(test), allow(dead_code))] // shown by F6
    pub(crate) fn dip_logo_unfit(&self) -> bool {
        self.dip_image().is_some_and(|(id, _)| self.dao_settled(id)) && self.dip_logo_hash().is_none()
    }

    /// The partner's logo, checked again: who took it in is not relied on.
    #[cfg_attr(not(test), allow(dead_code))] // shown by F6
    pub(crate) fn dip_logo_of(&self, peer: &str) -> Option<Vec<u8>> {
        let o = self.dip.ext.open.as_ref()?;
        let root = hash_of(&molt_core::ext_store::beside_root(peer));
        let e = o.shelf.root(&root)?;
        let l = logo(e)?;
        let rec = e.records().find(|h| matches!(h.rec, DipRecord::Logo(_)))?.hash;
        let mut file = self.ext_file_at(o, &root, &rec, &l.file.sha256)?.open().ok()?;
        let mut out = Vec::new();
        for i in 0..molt_storage::ext_blobs::blob_pieces(l.file.size) {
            out.extend(file.piece(i).ok()?);
        }
        (sha256(&out) == l.file.sha256 && is_logo(&out)).then_some(out)
    }

    /// Whether this partner said lately that its builds take files.
    pub(crate) fn dip_takes_files(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> bool {
        let e = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(&c.peer)));
        let rev = card_of(o, &c.pk).map(|s| s.card.rev);
        e.and_then(abilities).is_some_and(|a| {
            Some(a.card) == rev && now < u64::from(a.at).saturating_add(ABLE_LAST_SECS) && a.names.iter().any(|n| n == EXT_FILES_CAP)
        })
    }

    /// The live partners that hear of us now, with the card to seal to.
    fn dip_hearers<'a>(&'a self, o: &'a Open<Diplomacy>, now: u64) -> Vec<(Contact, Signed)> {
        if self.dip_silent() || self.dao_chain_waits() {
            return Vec::new();
        }
        let g = self.dip_group();
        let live = g.parties().filter_map(|p| match p {
            Party::Live(id, c) if self.dip_gate(id) == Gate::Due && self.dip_open(o, c) => Some(c.clone()),
            _ => None,
        });
        live.filter_map(|c| Some((c.clone(), self.dip_card_of(o, &c, now)?))).collect()
    }

    fn dip_aside(&self, o: &Open<Diplomacy>, c: &Contact, theirs: &Signed, root: String, say: Vec<Enclosure>) -> Option<Parcel> {
        Some(Parcel {
            peer: c.peer.clone(),
            relays: c.relays.clone(),
            nonce: MemberSecret(self.dip_link(o, c).peer_nonce?),
            inbox: InboxPublic::new(theirs.card.inbox_epoch, hash_of(&theirs.card.inbox_pk)).ok()?,
            envelopes: say.iter().map(Enclosure::encode).collect::<Result<_, _>>().ok()?,
            root,
            k: 0,
        })
    }

    /// The beat of all this.
    pub(super) fn dip_beside_tick(&mut self, now: u64) {
        let passed = self.dip_running();
        let b = &mut self.dip.post.beside;
        b.small.retain(|(_, a)| !a.is_over());
        b.loads.retain(|_, (_, a)| !a.is_over());
        b.wants.retain(|_, w| passed.saturating_sub(w.heard) < 2 * AGAIN_SECS);
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let hearers = self.dip_hearers(o, now);
        let peers: BTreeSet<&String> = hearers.iter().map(|(c, _)| &c.peer).collect();
        let stopped: Vec<String> = self.dip.post.beside.loads.keys().filter(|p| !peers.contains(p)).cloned().collect();
        let mut out = Vec::new();
        for (c, theirs) in &hearers {
            out.extend(self.dip_word(o, c, theirs, now));
        }
        let (wants, lacks) = self.dip_lacking(o, &hearers, now, passed);
        self.dip.post.beside.lacks = lacks;
        for p in stopped {
            self.dip.post.beside.loads.remove(&p);
        }
        for (parcel, told) in out {
            self.dip.post.beside.told.insert(parcel.peer.clone(), told);
            self.dip_say(parcel);
        }
        for parcel in wants {
            self.dip_say(parcel);
        }
    }

    /// What our builds can take, for this partner: said by one seat, every
    /// three days and when something about it changes on either side.
    fn dip_word(&self, o: &Open<Diplomacy>, c: &Contact, theirs: &Signed, now: u64) -> Option<(Parcel, Told)> {
        let card = self.dip_own_card(o, now)?;
        let e = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(&c.peer)));
        let told = Told {
            turn: now / ABLE_SECS,
            names: if self.ext_files_unready().is_none() { vec![EXT_FILES_CAP.to_string()] } else { Vec::new() },
            card: card.digest.clone(),
            theirs: e.and_then(abilities).map(|a| a.names.clone()),
        };
        let before = self.dip.post.beside.told.get(&c.peer);
        if before == Some(&told) {
            return None;
        }
        let first = order(&format!("able/{}/{}", c.peer, told.turn), &self.dip_near(&c.relays)).into_iter().next();
        if first != Some(self.member()) {
            return None;
        }
        let mut say = vec![Enclosure::Abilities {
            conn: hash_of(&self.dip_conn(o, c)?),
            card: card.card.rev,
            at: u32::try_from(now).ok()?,
            names: told.names.join("\n"),
        }];
        if let Some(hash) = card.card.logo.filter(|_| before.map_or(true, |b| b.card != told.card) || told.turn % LOGO_TURNS == 0) {
            let bytes = self.dip_image().and_then(|(_, v)| crate::proposals::image_bytes(v)).filter(|b| sha256(b) == hash);
            say.extend(bytes.map(Enclosure::Logo));
        }
        Some((self.dip_aside(o, c, theirs, String::new(), say)?, told))
    }

    /// The questions for pieces that stay away. Only a seat that listens to
    /// that partner asks it: the others ask that seat.
    fn dip_lacking(&self, o: &Open<Diplomacy>, hearers: &[(Contact, Signed)], now: u64, passed: u64) -> (Vec<Parcel>, BTreeMap<Hash, Lack>) {
        let (mut out, mut lacks) = (Vec::new(), BTreeMap::new());
        let Some(book) = o.files.as_ref() else { return (out, lacks) };
        let awaited = book.awaited();
        if awaited.is_empty() {
            return (out, lacks);
        }
        let mailboxes = self.dip_mailboxes(o, now);
        for root in awaited {
            let Some(t) = o.shelf.index().inbound(&root) else { continue };
            let from = hearers.iter().find(|(c, _)| self.dip_says(o, c, t.said.from()));
            let Some((c, theirs)) = from.filter(|(c, _)| mailboxes.get(&c.peer).is_some_and(|m| self.dip_listens(&c.peer, &m.relays, now))) else {
                continue;
            };
            let old = self.dip.post.beside.lacks.get(&root);
            let Some((ranges, held)) = book.mail_lacks(&root) else {
                lacks.extend(old.map(|l| (root, Lack { ..*l })));
                continue;
            };
            let mut l = old.filter(|l| l.held == held).map_or(Lack { held, since: passed, asked: 0 }, |l| Lack { ..*l });
            let wait = (WANT_SECS << l.asked.min(6)).min(WANT_LAST_SECS);
            if passed.saturating_sub(l.since) >= wait {
                (l.since, l.asked) = (passed, l.asked.saturating_add(1));
                let ranges = ranges.into_iter().map(|(file, first, end)| Range { file, first, end }).collect();
                out.extend(self.dip_aside(o, c, theirs, String::new(), vec![Enclosure::Want { message: root, ranges }]));
            }
            lacks.insert(root, l);
        }
        (out, lacks)
    }

    // --- a message's files ---------------------------------------------------

    /// The message with files under the statement `root`, if this partner still
    /// is to hear it.
    fn dip_loaded(&self, o: &Open<Diplomacy>, peer: &str, is_it: impl Fn(&molt_core::diplomacy::Statement) -> bool) -> Option<(Hash, Load)> {
        let g = self.dip_group();
        let said = g.messages.iter().filter(|d| d.message.peer == peer).filter_map(|d| Some((self.dip_message_due(o, &g, d)?, d)));
        let (s, d) = said.into_iter().find(|(s, _)| is_it(s))?;
        if super::contact::is_acknowledged(o, &s.digest()) {
            return None;
        }
        let c = content(o.shelf.root(&hash_of(&d.message.id))?)?;
        let (book, base) = (o.files.as_ref()?, ext_files_key(&hash_of(&c.salt)));
        let items = c.files.iter().zip(0u8..).map(|(f, place)| {
            let id = FileId::new(&c.peer, true, f);
            let count = Manifest::piece_count_for(f.size);
            let (name, key) = (id.name(&book.blobs), ext_file_key(&base, &hash_of(&f.sha256)));
            Some(Item { place, name, id, key, ranges: vec![(0, count.checked_sub(1)?)] })
        });
        let items: Option<Vec<Item>> = items.collect();
        let load = Load { blobs: book.blobs.clone(), message: hash_of(&s.digest()), items: items? };
        (!load.items.is_empty()).then(|| (hash_of(&s.reference()), load))
    }

    /// The letter went out from here: its files follow, the first time, and
    /// after a day in which the partner did not say it has them.
    pub(super) fn dip_push(&mut self, peer: &str, root: &str, k: u32, first: Option<u64>) {
        let (root, passed) = (hash_of(root), self.dip_running());
        let last = self.dip.post.beside.pushed.get(&root).copied().or(first);
        if k > 0 && last.map_or(true, |at| passed.saturating_sub(at) < AGAIN_SECS) {
            return;
        }
        let Some((_, load)) = self.dip.ext.open.as_ref().and_then(|o| self.dip_loaded(o, peer, |s| hash_of(&s.reference()) == root)) else { return };
        self.dip.post.beside.pushed.insert(root, passed);
        self.dip_load(peer, root, load);
    }

    /// A partner lacks pieces. Both listening seats may hear so: the second
    /// answers what the first left open.
    fn dip_serve(&mut self, peer: &str, message: [u8; 32], ranges: &[Range], now: u64) {
        let passed = self.dip_running();
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let Some((root, mut load)) = self.dip_loaded(o, peer, |s| hash_of(&s.digest()) == message) else { return };
        let relays = self.dip_mailboxes(o, now).remove(peer).map(|m| m.relays).unwrap_or_default();
        let place = self.dip_listeners(peer, &relays, now).iter().position(|s| *s == self.member());
        let whole: u64 = load.items.iter().flat_map(|i| &i.ranges).map(|(a, b)| u64::from(b - a) + 1).sum();
        for i in &mut load.items {
            let last = i.ranges.first().map_or(0, |(_, b)| *b);
            let asked = ranges.iter().filter(|r| r.file == i.place && r.first < r.end && r.first <= last);
            // one that names a piece twice gets it once
            let pieces: BTreeSet<u32> = asked.flat_map(|r| r.first..=last.min(r.end - 1)).collect();
            i.ranges = pieces.into_iter().map(|n| (n, n)).collect();
        }
        let more: u64 = load.items.iter().map(|i| u64::try_from(i.ranges.len()).unwrap_or(u64::MAX)).sum();
        let is_busy = self.dip.post.beside.loads.contains_key(peer);
        let w = self.dip.post.beside.wants.entry(root).or_default();
        let quiet = passed.saturating_sub(w.heard);
        if quiet > WANT_LAST_SECS + WANT_SECS {
            w.times = 0;
        }
        // both listening seats of the partner ask: that is one want
        if w.times == 0 || quiet >= WANT_SECS / 2 {
            (w.heard, w.times) = (passed, w.times.saturating_add(1));
        }
        if w.day != passed / AGAIN_SECS {
            (w.day, w.pieces) = (passed / AGAIN_SECS, 0);
        }
        let rests = w.served.is_some_and(|at| passed.saturating_sub(at) < WANT_SECS / 2);
        if more == 0 || is_busy || rests || place.map_or(true, |p| p >= w.times) || w.pieces.saturating_add(more) > whole.saturating_mul(SERVED_A_DAY) {
            return;
        }
        (w.served, w.pieces) = (Some(passed), w.pieces.saturating_add(more));
        self.dip_load(peer, root, load);
    }

    fn dip_load(&mut self, peer: &str, root: Hash, load: Load) {
        let now = self.presence_now();
        if self.dip.post.beside.loads.contains_key(peer) {
            return;
        }
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let to = self.dip_hearers(o, now).into_iter().find(|(c, _)| c.peer == peer);
        let Some(parcel) = to.and_then(|(c, theirs)| self.dip_aside(o, &c, &theirs, hex::encode(root), Vec::new())) else { return };
        #[cfg(test)]
        if self.dip.post.out.is_some() {
            let enclosures: Vec<_> = load.plan().iter().map(|(i, p)| load.enclose(*i, p).expect("a held file")).collect();
            self.dip.post.beside.out.push(Parcel { envelopes: enclosures, ..parcel });
            return;
        }
        tracing::info!(%peer, "diplomacy_files=sending");
        if let Some(task) = self.dip_spawn(parcel, Some(load)) {
            self.dip.post.beside.loads.insert(peer.to_string(), (root, task));
        }
    }

    fn dip_say(&mut self, parcel: Parcel) {
        #[cfg(test)]
        if self.dip.post.out.is_some() {
            return self.dip.post.beside.out.push(parcel);
        }
        let peer = parcel.peer.clone();
        if let Some(task) = self.dip_spawn(parcel, None) {
            self.dip.post.beside.small.push((peer, task));
        }
    }

    // --- what comes in -------------------------------------------------------

    /// Something unsigned came to the mailbox of a partner.
    pub(super) fn dip_enclosed(&mut self, mailbox: &str, e: Enclosure, now: u64) -> Result<Reply, MoltError> {
        let passed = self.dip_running();
        let g = self.dip_group();
        let party = g.peer(mailbox).filter(|p| p.is_live());
        let Some(c) = party.map(|p| p.contact().clone()).filter(|_| self.diplomacy_mode().value != ModeValue::Off) else { return Ok(Reply::Ack) };
        self.dip.post.heard.insert(c.peer.clone(), passed);
        match e {
            Enclosure::Pieces { message, file, sealed } => {
                let clock = self.ext_clock();
                let said = |st: &Self, o: &Open<Diplomacy>| o.shelf.index().inbound(&message).is_some_and(|t| st.dip_says(o, &c, t.said.from()));
                self.with_ext::<Diplomacy, _>(|st, o| {
                    if said(st, o) && !o.files.as_mut().is_some_and(|b| b.mailed(&message, file, sealed, clock)) {
                        tracing::debug!("diplomacy_pieces=not_taken");
                    }
                });
            }
            Enclosure::Want { message, ranges } => self.dip_serve(&c.peer, message, &ranges, now),
            Enclosure::Abilities { conn, card, at, names } => self.dip_note_abilities(&c, conn, (card, at), &names, now),
            Enclosure::Logo(image) => self.dip_note_logo(&c, &image),
            Enclosure::Letter { .. } => {}
        }
        Ok(Reply::Ack)
    }

    fn dip_note_abilities(&mut self, c: &Contact, conn: [u8; 32], (card, at): (u32, u32), names: &str, now: u64) {
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let names: Vec<String> = names.lines().map(str::to_string).collect();
        if self.dip_conn(o, c).map(|h| hash_of(&h)) != Some(conn) || abilities_ok(&names).is_err() {
            return tracing::debug!(peer = %c.peer, "diplomacy_abilities=malformed");
        }
        let held = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(&c.peer))).and_then(abilities);
        // the same again is news only now and then
        if held.is_some_and(|a| (a.card, a.at) >= (card, at) || a.card == card && a.names == names && u64::from(at - a.at) < ABLE_NOTE_SECS) {
            return;
        }
        let Some(sk) = self.identity_sk.as_ref() else { return };
        let mut r = PartnerAbilities { peer: c.peer.clone(), card, at, names, via: self.member(), sig: String::new() };
        r.sig = identity_sign(sk, &r.signed_bytes(&self.republic_id()));
        match self.ext_put::<Diplomacy>(vec![DipRecord::Abilities(r)]) {
            Ok(()) => tracing::info!(peer = %c.peer, "diplomacy_abilities=stored"),
            Err(why) => tracing::debug!(peer = %c.peer, %why, ahead = u64::from(at).saturating_sub(now), "diplomacy_abilities=refused"),
        }
    }

    fn dip_note_logo(&mut self, c: &Contact, image: &[u8]) {
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let hash = sha256(image);
        let Some(card) = card_of(o, &c.pk).filter(|s| s.card.logo.as_deref() == Some(hash.as_str())) else { return };
        let root = hash_of(&molt_core::ext_store::beside_root(&c.peer));
        if o.shelf.root(&root).and_then(logo).is_some_and(|l| l.file.sha256 == hash) || !is_logo(image) || self.ext_files_unready().is_some() {
            return;
        }
        let Ok(size) = u64::try_from(image.len()) else { return };
        let Ok((ticket, blobs)) = self.ext_file_begin::<Diplomacy>(&c.peer, false, size) else { return };
        let blob = blobs.stage(size).and_then(|mut w| w.push(image).and_then(|()| w.finish()));
        if self.ext_file_staged::<Diplomacy>(ticket, blob.ok()).is_err() {
            return;
        }
        let Some(sk) = self.identity_sk.as_ref() else { return };
        let file = ExtFile { name: ExtText(LOGO_NAME.into()), mime: ExtText(LOGO_MIME.into()), size, sha256: hash };
        let mut r = PartnerLogo { peer: c.peer.clone(), card: card.digest, file, via: self.member(), sig: String::new() };
        r.sig = identity_sign(sk, &r.signed_bytes(&self.republic_id()));
        match self.ext_put::<Diplomacy>(vec![DipRecord::Logo(r)]) {
            Ok(()) => tracing::info!(peer = %c.peer, "diplomacy_logo=stored"),
            Err(why) => tracing::debug!(peer = %c.peer, %why, "diplomacy_logo=refused"),
        }
    }

    /// The letter under `root` came over the mailbox; its files follow there.
    pub(super) fn dip_files_follow(&mut self, root: &Hash) {
        let clock = self.ext_clock();
        self.with_ext::<Diplomacy, _>(|_, o| {
            if let Some(b) = o.files.as_mut() {
                b.expect_mail(root, clock);
            }
        });
    }
}

/// What goes out for a message with files.
pub(super) fn letter_of(envelope: molt_daokey::seal::Envelope, files: &[ExtFile], salt: &str) -> Option<molt_daokey::SecretBytes> {
    Enclosure::Letter { envelope, files: serde_json::to_vec(files).ok()?, key: ext_files_key(&hash_of(salt)) }.encode().ok()
}
