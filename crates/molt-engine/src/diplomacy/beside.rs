// SPDX-License-Identifier: GPL-3.0-or-later

//! What goes between two DAOs beside the signed statements
//! (`docs_archive/consulate/external_files.md`, "Between DAOs"): the pieces of a message's
//! files, the question for those that stay away, what the builds can take, and
//! the logo. All but the pieces may be lost: it is said again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::PoisonError;
use std::time::Duration;

use base64::Engine as _;
use molt_core::diplomacy::{profile_of, Contact, Mode, ModeValue};
use molt_core::ext_store::{
    abilities_ok, DipRecord, ExtFile, ExtText, MemberSecret, PartnerAbilities, PartnerLogo, Side, EXT_FILES_CAP, LOGO_MIME,
    LOGO_NAME, SAYS_OFF, SAYS_PAUSED,
};
use molt_core::{MoltError, Reply};
use molt_daokey::seal::{Enclosure, InboxPublic, Range, MAX_PIECES};
use molt_net::ext_frames::Hash;
use molt_net::file_plane::{ext_file_key, ext_files_key, seal_piece, Manifest};
use molt_storage::ext_blobs::{ExtBlobs, StagedBlob, BLOB_PIECE};
use molt_storage::identity_sign;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::book::{abilities, content, logo, logos, receipt, Diplomacy, ABLE_AHEAD_SECS};
use super::contact::{card_of, Gate, Signed};
use super::group::Party;
use super::logo_check::is_logo;
use super::post::{order, pause, Attempting, Parcel};
use crate::ext_store::files::{off_actor, BlobAt, FileId, Placed};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::{NotPut, Open};
use crate::State;

/// Between two enclosures of pieces, 300 KB each: an eighth of what a partner
/// reads.
pub(crate) const PIECES_EVERY: Duration = Duration::from_secs(8);
/// After a relay took nothing, and how often in a row.
const TRY_AGAIN: Duration = Duration::from_secs(60);
const TRIES: u32 = 5;
/// A partner is asked for what stays away, then half as often each time.
const WANT_SECS: u64 = 600;
const WANT_LAST_SECS: u64 = 6 * 3_600;
/// A file nobody asks for goes out again.
const AGAIN_SECS: u64 = 86_400;
/// Of a message a partner gets so many times its bytes a day, from each seat
/// that answers.
const SERVED_A_DAY: u64 = 4;
/// What our builds can take is said this often.
const ABLE_SECS: u64 = 3 * 86_400;
/// Not believed any more after this.
const ABLE_LAST_SECS: u64 = 30 * 86_400;
/// The logo goes along so often, in turns of [`ABLE_SECS`].
const LOGO_TURNS: u64 = 5;

/// What our seat said last to a partner, and what it knew then.
#[derive(Clone, PartialEq, Eq)]
struct Told {
    /// The number of the switch's last vote.
    switch: u32,
    /// Said once more after a change, when no clock ahead hides it.
    again: bool,
    /// The number of the card it was said under.
    under: u32,
    turn: u64,
    names: Vec<String>,
    card: String,
    theirs: Option<Vec<String>>,
}

/// A word that did not go out.
#[derive(Clone, Copy)]
struct Unsaid {
    switch: u32,
    times: u32,
    until: u64,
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
    /// What went out then.
    last: Pieces,
    day: u64,
    bytes: u64,
}

/// An image a partner sent, until it is a record: it may be ahead of the card
/// that names it.
struct Image {
    bytes: std::sync::Arc<Vec<u8>>,
    sha256: String,
    step: Step,
    /// The disk or the store failed on it so often.
    failed: usize,
    /// It rests until then, on the running clock.
    after: u64,
}

/// How long an image rests after each failure; the partner sends it again only
/// with its next turn.
const LOGO_RESTS: [u64; 4] = [60, 300, 1_800, 7_200];

impl Image {
    fn new(bytes: Vec<u8>) -> Self {
        Self { sha256: sha256(&bytes), bytes: std::sync::Arc::new(bytes), step: Step::Waits, failed: 0, after: 0 }
    }
}

/// What the disk does with it, under its ticket.
enum Step {
    Waits,
    Staging(u64, oneshot::Receiver<std::io::Result<StagedBlob>>),
    Keeping(u64, oneshot::Receiver<std::io::Result<()>>),
}

type Due = (Hash, Option<Pieces>);
/// Pieces of a message, by file and number.
type Pieces = BTreeSet<(u8, u32)>;
type Left = std::sync::Arc<std::sync::Mutex<Pieces>>;

/// This traffic's place in the engine.
#[derive(Default)]
pub(super) struct Beside {
    told: BTreeMap<String, Told>,
    /// What is being said to a partner now, and what was before.
    saying: BTreeMap<String, (Option<Told>, Attempting)>,
    /// How often in a row it did not go out, and until when it rests.
    unsaid: BTreeMap<String, Unsaid>,
    /// The switch's last vote this seat saw released, and when, if in this run.
    switched: Option<(u32, Option<u64>)>,
    /// By message; and when its files went out unasked, from this seat.
    lacks: BTreeMap<Hash, Lack>,
    wants: BTreeMap<Hash, Wants>,
    pushed: BTreeMap<Hash, u64>,
    /// Pieces under way: one message per partner, and which still come.
    loads: BTreeMap<String, (Hash, Attempting, Left)>,
    /// Messages whose pieces go out next, by partner; `None`: all of them.
    due: BTreeMap<String, Vec<Due>>,
    /// The one the newest card names, on its way to the disk.
    images: BTreeMap<String, Image>,
    /// One that no card names yet: the last that came.
    early: BTreeMap<String, Image>,
    /// The newest word of a partner about a card that is not here yet.
    words: BTreeMap<String, (u32, u32, Vec<String>)>,
    /// How often files had to wait for others.
    #[cfg(test)]
    pub(super) waited: usize,
    /// This seat signs cards as v0.2.1 does.
    #[cfg(test)]
    pub(super) v021: bool,
    /// The rest that is under way.
    small: Vec<(String, Attempting)>,
    /// Our logo as last looked at: its proposal, and its hash if it may be shown.
    logo: std::sync::Mutex<Option<(u64, Option<String>)>>,
    /// Instead of the lane.
    #[cfg(test)]
    pub(super) out: Vec<Parcel>,
    /// So many words are lost on the way there.
    #[cfg(test)]
    pub(super) lost: usize,
    /// No relay takes anything.
    #[cfg(test)]
    pub(super) away: bool,
}

#[cfg(test)]
impl Beside {
    pub(super) fn asked(&self, peer: &str) -> Vec<(u8, u32)> {
        self.due.get(peer).into_iter().flatten().filter_map(|(_, p)| p.as_ref()).flatten().copied().collect()
    }

    /// The lane to `peer` is taken by the files under `root`, until [`Self::release`].
    pub(super) fn occupy(&mut self, peer: &str, root: Hash, left: &[(u8, u32)]) {
        let left = Left::new(std::sync::Mutex::new(left.iter().copied().collect()));
        self.loads.insert(peer.to_string(), (root, Attempting::endless(), left));
    }

    pub(super) fn release(&mut self, peer: &str) {
        self.loads.remove(peer);
    }

    /// The disk still works on an image of `peer`, under `ticket`.
    pub(super) fn staging(&mut self, peer: &str, ticket: u64, bytes: &[u8]) -> oneshot::Sender<std::io::Result<StagedBlob>> {
        let (say, hear) = oneshot::channel();
        let image = Image { step: Step::Staging(ticket, hear), ..Image::new(bytes.to_vec()) };
        self.images.insert(peer.to_string(), image);
        say
    }

    /// The same at the last step.
    pub(super) fn keeping(&mut self, peer: &str, ticket: u64, bytes: &[u8]) -> oneshot::Sender<std::io::Result<()>> {
        let (say, hear) = oneshot::channel();
        let image = Image { step: Step::Keeping(ticket, hear), ..Image::new(bytes.to_vec()) };
        self.images.insert(peer.to_string(), image);
        say
    }
}

impl Beside {
    /// What did not go out counts as not said, and is due again after a pause.
    /// Whom a word reached under which vote on the switch.
    fn settle(&mut self, passed: u64) -> Vec<(String, u32)> {
        let mut said = Vec::new();
        let over: Vec<String> = self.saying.iter().filter(|(_, (_, a))| a.is_over()).map(|(p, _)| p.clone()).collect();
        for peer in over {
            let Some((before, task)) = self.saying.remove(&peer) else { continue };
            if task.went() {
                self.unsaid.remove(&peer);
                said.extend(self.told.get(&peer).map(|t| t.switch).map(|rev| (peer, rev)));
                continue;
            }
            let switch = self.told.get(&peer).map_or(0, |t| t.switch);
            let times = self.unsaid.get(&peer).filter(|u| u.switch == switch).map_or(0, |u| u.times);
            self.unsaid.insert(peer.clone(), Unsaid { switch, times: times.saturating_add(1), until: passed.saturating_add(pause(&peer, times)) });
            match before {
                Some(b) => self.told.insert(peer, b),
                None => self.told.remove(&peer),
            };
        }
        said
    }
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
    left: Left,
}

impl Beside {
    /// The pieces of the message under `root` go out when their turn comes.
    fn queue(&mut self, peer: &str, root: Hash, mut pieces: Option<Pieces>) {
        #[cfg(test)]
        {
            self.waited += usize::from(self.loads.contains_key(peer));
        }
        if let Some((_, _, left)) = self.loads.get(peer).filter(|(r, ..)| *r == root) {
            let left = left.lock().unwrap_or_else(PoisonError::into_inner);
            pieces.iter_mut().for_each(|p| p.retain(|n| !left.contains(n)));
            if pieces.is_none() {
                return;
            }
        }
        if pieces.as_ref().is_some_and(BTreeSet::is_empty) {
            return;
        }
        let due = self.due.entry(peer.to_string()).or_default();
        match due.iter_mut().find(|(r, _)| *r == root) {
            Some((_, old)) => match (old.as_mut(), pieces) {
                (Some(old), Some(more)) => old.extend(more),
                _ => *old = None,
            },
            None => due.push((root, pieces)),
        }
    }
}

impl Beside {
    /// The newest word of `peer` that is not written down yet.
    fn keep_word(&mut self, peer: &str, word: (u32, u32, Vec<String>)) {
        if self.words.get(peer).map_or(true, |w| *w < word) {
            self.words.insert(peer.to_string(), word);
        }
    }
}

impl Wants {
    /// An answer went out a moment ago.
    fn rests(&self, passed: u64) -> bool {
        self.served.is_some_and(|at| passed.saturating_sub(at) < WANT_SECS / 2)
    }
}

impl Load {
    /// The pieces that `ranges` ask for; one that names a piece twice gets it
    /// once.
    fn asked(&self, ranges: &[Range]) -> Pieces {
        let of = |i: &Item| -> Vec<(u8, u32)> {
            let last = i.ranges.first().map_or(0, |(_, b)| *b);
            let asked = ranges.iter().filter(|r| r.file == i.place && r.first < r.end && r.first <= last);
            asked.flat_map(|r| r.first..=last.min(r.end - 1)).map(|n| (i.place, n)).collect()
        };
        self.items.iter().flat_map(of).collect()
    }

    fn pieces(&self) -> Pieces {
        self.items.iter().flat_map(|i| i.ranges.iter().flat_map(|(a, b)| *a..=*b).map(|n| (i.place, n))).collect()
    }

    fn only(&mut self, pieces: &Pieces) {
        for i in &mut self.items {
            i.ranges = pieces.range((i.place, 0)..=(i.place, u32::MAX)).map(|(_, n)| (*n, *n)).collect();
        }
    }

    /// As they travel: the last piece of a file is padded to a whole one.
    fn bytes(&self) -> u64 {
        let pieces: u64 = self.items.iter().flat_map(|i| &i.ranges).map(|(a, b)| u64::from(b - a) + 1).sum();
        pieces.saturating_mul(u64::try_from(BLOB_PIECE).unwrap_or(u64::MAX))
    }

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
                    Ok(()) => {
                        let place = load.items.get(item).map_or(0, |i| i.place);
                        load.left.lock().unwrap_or_else(PoisonError::into_inner).retain(|(p, n)| *p != place || !pieces.contains(n));
                        break;
                    }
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

/// The bytes of [`State::dip_logo_at`], checked again: who took it in is not
/// relied on.
pub(crate) fn read_logo(at: &BlobAt, f: &ExtFile) -> Option<Vec<u8>> {
    at.read_all(f).filter(|b| is_logo(b))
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
        if !self.dip_shows_logo() {
            return None;
        }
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

    /// The DAO's image is decided for good, and every seat can show it.
    #[cfg(test)]
    pub(super) fn dip_image_stands(&self) -> bool {
        self.dip_image().is_some_and(|(id, _)| self.dao_settled(id)) && self.ext_files_unready().is_none()
    }

    /// The logo a card names now. v0.2.1 names none: with a seat on it all agree
    /// on a card without. `out`, the one on the signed card, stays while the
    /// profile shows it.
    pub(super) fn dip_card_logo(&self, out: Option<&str>) -> Option<String> {
        #[cfg(test)]
        if self.dip.post.beside.v021 {
            return None;
        }
        self.dip_logo_hash().filter(|l| out == Some(l.as_str()) || self.ext_files_unready().is_none())
    }

    /// The seats whose build keeps the profile's logo off the card.
    pub(super) fn dip_logo_waits(&self, o: &Open<Diplomacy>, now: u64) -> Option<String> {
        let logo = self.dip_logo_hash()?;
        let shown = self.dip_own_card(o, now).is_some_and(|c| c.card.logo.as_ref() == Some(&logo));
        self.ext_files_unready().filter(|_| !shown)
    }

    /// The profile is to show the logo, and no card can: it is over 200 KB, or
    /// no PNG, JPEG or WebP.
    pub(crate) fn dip_logo_unfit(&self) -> bool {
        self.dip_shows_logo() && self.dip_image().is_some_and(|(id, _)| self.dao_settled(id)) && self.dip_logo_hash().is_none()
    }

    /// The partner's logo, if its newest card names it; [`read_logo`] reads it
    /// off the actor.
    pub(crate) fn dip_logo_at(&self, peer: &str) -> Option<(BlobAt, ExtFile)> {
        let o = self.dip.ext.open.as_ref()?;
        let root = hash_of(&molt_core::ext_store::beside_root(peer));
        let e = o.shelf.root(&root)?;
        let l = logo(o, e)?;
        let (_, card) = self.dip_beside(o, peer).ok()?;
        if card.digest != l.card || card.card.logo.as_deref() != Some(l.file.sha256.as_str()) {
            return None;
        }
        let rec = e.records().find(|h| matches!(&h.rec, DipRecord::Logo(x) if x == l))?.hash;
        Some((self.ext_file_at(o, &root, &rec, &l.file.sha256)?, l.file.clone()))
    }

    /// [`molt_core::Command::ReadPartnerLogo`].
    pub(crate) fn cmd_read_partner_logo(&mut self, peer: &str) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let bad = |why: &str| MoltError::BadPayload(format!("logo: {why}"));
        let (at, file) = self.dip_logo_at(peer).ok_or_else(|| bad("not here"))?;
        let Some(reply) = self.deferred_reply.take() else {
            return Err(MoltError::Engine("no reply channel".to_string()));
        };
        drop(crate::ext_store::files::off_actor(move || {
            let bytes = read_logo(&at, &file).map(|bytes| Reply::UploadBytes { bytes });
            drop(reply.send(bytes.ok_or_else(|| bad("not readable"))));
        }));
        Ok(Reply::Ack)
    }

    /// The profile is to show partners our logo.
    pub(super) fn dip_shows_logo(&self) -> bool {
        profile_of(&self.chain.diplomacy.group).is_some_and(|p| p.logo)
    }

    /// What this partner said of itself lately, under its newest card.
    fn dip_word_of<'a>(&self, o: &'a Open<Diplomacy>, c: &Contact, now: u64) -> Option<&'a PartnerAbilities> {
        let e = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(&c.peer)));
        let rev = card_of(o, &c.pk).map(|s| s.card.rev);
        e.and_then(abilities).filter(|a| Some(a.card) == rev && now < u64::from(a.at).saturating_add(ABLE_LAST_SECS))
    }

    /// Whether this partner said lately that its builds take files.
    pub(crate) fn dip_takes_files(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> bool {
        self.dip_word_of(o, c, now).is_some_and(|a| a.names.iter().any(|n| n == EXT_FILES_CAP))
    }

    /// Whether it said lately that it is paused or off. Only shown.
    pub(super) fn dip_mode_said(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> Option<ModeValue> {
        let a = self.dip_word_of(o, c, now)?;
        let says = |name: &str| a.names.iter().any(|n| n == name);
        says(SAYS_OFF).then_some(ModeValue::Off).or(says(SAYS_PAUSED).then_some(ModeValue::Paused))
    }

    /// The live partners that hear of us now, with the card to seal to.
    fn dip_hearers(&self, o: &Open<Diplomacy>, now: u64) -> Vec<(Contact, Signed)> {
        if self.dip_silent() { Vec::new() } else { self.dip_audience(o, now) }
    }

    /// The live partners, with the card to seal to, whatever our switch says.
    fn dip_audience(&self, o: &Open<Diplomacy>, now: u64) -> Vec<(Contact, Signed)> {
        if self.dip_mute() || self.dao_chain_waits() {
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

    /// Whether `seat` runs a build that knows these envelopes.
    pub(super) fn dip_speaks_aside(&self, seat: &str) -> bool {
        seat == self.member() || self.seat_announced(seat, EXT_FILES_CAP) == Some(true)
    }

    /// This seat's place among those that pass on what came under `root`.
    /// `None`: our receipt shows that another seat has it whole.
    pub(super) fn dip_hands_on(&self, o: &Open<Diplomacy>, root: &Hash) -> Option<u64> {
        let now = self.presence_now();
        let e = o.shelf.root(root)?;
        let relays = self.dip_mailboxes(o, now).remove(&e.group).map(|m| m.relays).unwrap_or_default();
        let line = self.dip_file_listeners(&e.group, &relays, now);
        let place = line.iter().position(|s| *s == self.member()).unwrap_or(line.len());
        let is_receipted = self.threshold() > 1 && receipt(e, Side::Ours).is_some();
        (place == 0 || !is_receipted).then(|| u64::try_from(place).unwrap_or(u64::MAX))
    }

    /// The beat of all this.
    pub(super) fn dip_beside_tick(&mut self, now: u64) {
        let passed = self.dip_running();
        let b = &mut self.dip.post.beside;
        b.small.retain(|(_, a)| !a.is_over());
        b.loads.retain(|_, (_, a, _)| !a.is_over());
        b.wants.retain(|_, w| passed.saturating_sub(w.heard) < 2 * AGAIN_SECS);
        let said = b.settle(passed);
        self.dip_note_off_said(said);
        self.dip_note_known_cards();
        let switch = self.dip_switch();
        if let Some(rev) = switch.as_ref().map(|m| m.rev) {
            let b = &mut self.dip.post.beside;
            if b.switched.map(|(r, _)| r) != Some(rev) {
                b.switched = Some((rev, b.switched.map(|_| passed)));
            }
        }
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let hearers = self.dip_hearers(o, now);
        let peers: BTreeSet<&String> = hearers.iter().map(|(c, _)| &c.peer).collect();
        let stopped: Vec<String> = self.dip.post.beside.loads.keys().filter(|p| !peers.contains(p)).cloned().collect();
        let mut out = Vec::new();
        if let Some(switch) = switch {
            for (c, theirs) in &self.dip_audience(o, now) {
                out.extend(self.dip_word(o, c, theirs, &switch, now));
            }
        }
        let (wants, lacks) = self.dip_lacking(o, &hearers, now, passed);
        self.dip.post.beside.lacks = lacks;
        for p in stopped {
            self.dip.post.beside.loads.remove(&p);
        }
        for (parcel, told) in out {
            let peer = parcel.peer.clone();
            if let Some(task) = self.dip_say(parcel) {
                let b = &mut self.dip.post.beside;
                let last = b.told.insert(peer.clone(), told);
                // one that is still under way was not heard
                let last = b.saying.remove(&peer).map_or(last, |(before, _)| before);
                b.saying.insert(peer, (last, task));
            }
        }
        for parcel in wants {
            let peer = parcel.peer.clone();
            let task = self.dip_say(parcel);
            self.dip.post.beside.small.extend(task.map(|t| (peer, t)));
        }
        let g = self.dip_group();
        let b = &mut self.dip.post.beside;
        b.due.retain(|p, _| g.peer(p).is_some_and(|p| p.is_live()));
        b.images.retain(|p, _| g.peer(p).is_some_and(|p| p.is_live()));
        b.early.retain(|p, _| g.peer(p).is_some_and(|p| p.is_live()));
        b.words.retain(|p, _| g.peer(p).is_some_and(|p| p.is_live()));
        b.unsaid.retain(|p, _| g.peer(p).is_some_and(|p| p.is_live()));
        for (peer, word) in b.words.clone() {
            self.dip_put_abilities(&peer, word);
        }
        let b = &mut self.dip.post.beside;
        let (due, images): (Vec<String>, Vec<String>) = (b.due.keys().cloned().collect(), b.images.keys().cloned().collect());
        due.iter().for_each(|p| self.dip_start(p));
        images.iter().for_each(|p| self.dip_take_logo(p));
        for (peer, image) in std::mem::take(&mut self.dip.post.beside.early) {
            self.dip_sort_logo(&peer, image);
        }
        self.dip_renew_logos(&hearers);
    }

    /// Remembers under which card each partner knows us: in a pause none newer
    /// reaches it, and the store drops the old ones.
    fn dip_note_known_cards(&mut self) {
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let g = self.dip_group();
        let mut known = o.shelf.meta.known_cards.clone();
        known.retain(|p, _| g.peer(p).is_some_and(|p| p.is_live()));
        for (_, c) in &g.contacts {
            let Some((key, rev)) = self.dip_card_known(o, c) else { continue };
            // the newer card may be dropped before an older one
            if known.get(&c.peer).is_none_or(|(k, r)| *k != key || *r < rev) {
                known.insert(c.peer.clone(), (key, rev));
            }
        }
        if let Some(o) = self.dip.ext.open.as_mut().filter(|o| o.shelf.meta.known_cards != known) {
            o.shelf.meta.known_cards = known;
            o.shelf.touch();
        }
    }

    /// Remembers whom the last word before we went off has reached.
    fn dip_note_off_said(&mut self, said: Vec<(String, u32)>) {
        let m = self.diplomacy_mode();
        let said: BTreeSet<String> = said.into_iter().filter(|(_, rev)| *rev == m.rev && m.value == ModeValue::Off).map(|(p, _)| p).collect();
        let Some(o) = self.dip.ext.open.as_mut().filter(|_| !said.is_empty()) else { return };
        let before = o.shelf.meta.off_said.take().filter(|(rev, _)| *rev == m.rev).map(|(_, to)| to).unwrap_or_default();
        o.shelf.meta.off_said = Some((m.rev, before.into_iter().chain(said).collect()));
        o.shelf.touch();
    }

    /// What our builds can take, and whether we are paused or off, for this
    /// partner: said by one seat, every three days and when something about it
    /// changes on either side; once a seat after a switch-off.
    fn dip_word(&self, o: &Open<Diplomacy>, c: &Contact, theirs: &Signed, switch: &Mode, now: u64) -> Option<(Parcel, Told)> {
        let (is_on, is_off) = (switch.value == ModeValue::On, switch.value == ModeValue::Off);
        if is_off && o.shelf.meta.off_said.as_ref().is_some_and(|(rev, to)| *rev == switch.rev && to.contains(&c.peer)) {
            return None;
        }
        // no card goes out in a pause: the partner reads the word under the last it has
        let card = if is_on { self.dip_own_card(o, now) } else { self.dip_own_cards(o).next() }?;
        let known = o.shelf.meta.known_cards.get(&c.peer).filter(|(key, _)| !is_on && *key == card.pk);
        let under = known.map_or(card.card.rev, |(_, rev)| *rev);
        let since = self.dip.post.beside.switched.and_then(|(rev, at)| at.filter(|_| rev == switch.rev));
        let before = self.dip.post.beside.told.get(&c.peer);
        let says = match switch.value {
            ModeValue::On => None,
            ModeValue::Paused => Some(SAYS_PAUSED),
            ModeValue::Off => Some(SAYS_OFF),
        };
        let e = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(&c.peer)));
        let told = Told {
            switch: switch.rev,
            again: !is_off && since.map_or(true, |at| self.dip_running().saturating_sub(at) > ABLE_AHEAD_SECS),
            under,
            turn: if is_off { 0 } else { now / ABLE_SECS },
            names: says.into_iter().chain(self.ext_files_unready().is_none().then_some(EXT_FILES_CAP)).map(str::to_string).collect(),
            // the logo that goes with a card waits until we are on
            card: if is_on { card.digest.clone() } else { before.map(|b| b.card.clone()).unwrap_or_default() },
            theirs: e.and_then(abilities).map(|a| a.names.clone()),
        };
        let rests = self.dip.post.beside.unsaid.get(&c.peer).is_some_and(|u| u.switch == switch.rev && self.dip_running() < u.until);
        if before == Some(&told) || rests {
            return None;
        }
        let mut near = self.dip_near(&c.relays);
        near.retain(|s| self.dip_speaks_aside(s) && self.seat_tells_switch(s) != Some(false));
        let first = order(&format!("able/{}/{}", c.peer, told.turn), &near).into_iter().next();
        if first != Some(self.member()) {
            return None;
        }
        let mut say = vec![Enclosure::Abilities {
            conn: hash_of(&self.dip_conn(o, c)?),
            card: under,
            at: u32::try_from(now).ok()?,
            names: told.names.join("\n"),
        }];
        if let Some(hash) = card.card.logo.filter(|_| is_on).filter(|_| before.map_or(true, |b| b.card != told.card) || told.turn % LOGO_TURNS == 0) {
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
            let Some((ranges, held)) = book.mail_lacks(&root, self.ext_clock()) else {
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
    pub(super) fn dip_loaded(&self, o: &Open<Diplomacy>, peer: &str, is_it: impl Fn(&molt_core::diplomacy::Statement) -> bool) -> Option<(Hash, Load)> {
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
        let load = Load { blobs: book.blobs.clone(), message: hash_of(&s.digest()), items: items?, left: Left::default() };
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
        self.dip.post.beside.queue(peer, root, None);
        self.dip_start(peer);
    }

    /// A partner lacks pieces. Both listening seats may hear so: the second
    /// answers what the first left open.
    fn dip_serve(&mut self, peer: &str, message: [u8; 32], ranges: Vec<Range>, now: u64) {
        let passed = self.dip_running();
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let Some((root, load)) = self.dip_loaded(o, peer, |s| hash_of(&s.digest()) == message) else { return };
        let mut pieces = load.asked(&ranges);
        let relays = self.dip_mailboxes(o, now).remove(peer).map(|m| m.relays).unwrap_or_default();
        let place = self.dip_file_listeners(peer, &relays, now).iter().position(|s| *s == self.member());
        let w = self.dip.post.beside.wants.entry(root).or_default();
        let quiet = passed.saturating_sub(w.heard);
        if quiet > WANT_LAST_SECS + WANT_SECS {
            w.times = 0;
        }
        // both listening seats of the partner ask: that is one want
        if w.times == 0 || quiet >= WANT_SECS / 2 {
            (w.heard, w.times) = (passed, w.times.saturating_add(1));
        }
        if w.rests(passed) {
            // these are on their way
            pieces.retain(|n| !w.last.contains(n));
        }
        if place.is_some_and(|p| p < w.times) {
            self.dip.post.beside.queue(peer, root, Some(pieces));
            self.dip_start(peer);
        }
    }

    /// Sends the pieces that are due next to this partner, if none are under
    /// way.
    fn dip_start(&mut self, peer: &str) {
        for (root, pieces) in self.dip.post.beside.due.get(peer).cloned().unwrap_or_default() {
            if self.dip.post.beside.loads.contains_key(peer) {
                break;
            }
            if !self.dip_load(peer, root, pieces.as_ref()) {
                continue;
            }
            if let Some(due) = self.dip.post.beside.due.get_mut(peer) {
                due.retain(|(r, _)| *r != root);
            }
        }
        self.dip.post.beside.due.retain(|_, d| !d.is_empty());
    }

    /// `false`: it cannot go now, but later.
    fn dip_load(&mut self, peer: &str, root: Hash, pieces: Option<&Pieces>) -> bool {
        let (now, passed) = (self.presence_now(), self.dip_running());
        let Some(o) = self.dip.ext.open.as_ref() else { return false };
        let to = self.dip_hearers(o, now).into_iter().find(|(c, _)| c.peer == peer);
        let Some(parcel) = to.and_then(|(c, theirs)| self.dip_aside(o, &c, &theirs, hex::encode(root), Vec::new())) else { return false };
        let Some((_, mut load)) = self.dip_loaded(o, peer, |s| hash_of(&s.reference()) == root) else { return true };
        let whole = load.bytes();
        let mut served = None;
        if let Some(pieces) = pieces {
            load.only(pieces);
            let (more, day) = (load.bytes(), passed / AGAIN_SECS);
            let w = self.dip.post.beside.wants.get(&root);
            let spent = w.filter(|w| w.day == day).map_or(0, |w| w.bytes).saturating_add(more);
            if w.is_some_and(|w| w.rests(passed)) {
                return false;
            }
            if more == 0 || spent > whole.saturating_mul(SERVED_A_DAY) {
                return true;
            }
            served = Some((day, spent, pieces.clone()));
        }
        if !self.dip_send_load(peer, root, parcel, load) {
            return false;
        }
        let b = &mut self.dip.post.beside;
        if let Some((day, bytes, last)) = served {
            let w = b.wants.entry(root).or_default();
            (w.served, w.day, w.bytes, w.last) = (Some(passed), day, bytes, last);
        } else {
            b.pushed.insert(root, passed);
        }
        true
    }

    fn dip_send_load(&mut self, peer: &str, root: Hash, parcel: Parcel, load: Load) -> bool {
        #[cfg(test)]
        if self.dip.post.out.is_some() {
            let enclosures: Vec<_> = load.plan().iter().map(|(i, p)| load.enclose(*i, p).expect("a held file")).collect();
            self.dip.post.beside.out.push(Parcel { envelopes: enclosures, ..parcel });
            return true;
        }
        let left = load.left.clone();
        *left.lock().unwrap_or_else(PoisonError::into_inner) = load.pieces();
        let Some(task) = self.dip_spawn(parcel, Some(load)) else { return false };
        tracing::info!(%peer, "diplomacy_files=sending");
        self.dip.post.beside.loads.insert(peer.to_string(), (root, task, left));
        true
    }

    fn dip_say(&mut self, parcel: Parcel) -> Option<Attempting> {
        #[cfg(test)]
        if self.dip.post.out.is_some() {
            let b = &mut self.dip.post.beside;
            if b.away {
                return Some(Attempting::done(false));
            }
            let went = b.lost == 0 || parcel.envelopes.len() < 2;
            if went {
                b.out.push(parcel);
            } else {
                b.lost -= 1;
            }
            return Some(Attempting::done(went));
        }
        self.dip_spawn(parcel, None)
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
            Enclosure::Want { message, ranges } => self.dip_serve(&c.peer, message, ranges, now),
            Enclosure::Abilities { conn, card, at, names } => self.dip_note_abilities(&c, conn, (card, at), &names, now),
            Enclosure::Logo(image) => self.dip_note_logo(&c, image),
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
        let word = (card, at, names);
        if u64::from(at) <= now.saturating_add(ABLE_AHEAD_SECS) {
            self.dip_put_abilities(&c.peer, word);
        }
    }

    fn dip_put_abilities(&mut self, peer: &str, word: (u32, u32, Vec<String>)) {
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let known = self.dip_beside(o, peer).ok().map(|(_, known)| known.card.rev);
        if known.map_or(true, |rev| word.0 > rev) {
            // the card comes another way, and maybe later
            return self.dip.post.beside.keep_word(peer, word);
        }
        let words = &mut self.dip.post.beside.words;
        if words.get(peer).is_some_and(|w| *w <= word) {
            words.remove(peer);
        }
        // the newest is kept though it says the same: an older word may come after
        let held = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(peer))).and_then(abilities);
        if held.is_some_and(|a| (a.card, a.at, &a.names) >= (word.0, word.1, &word.2)) {
            return;
        }
        let Some(sk) = self.identity_sk.as_ref() else { return };
        let (card, at, names) = word.clone();
        let mut r = PartnerAbilities { peer: peer.to_string(), card, at, names, via: self.member(), sig: String::new() };
        r.sig = identity_sign(sk, &r.signed_bytes(&self.republic_id()));
        match self.ext_put::<Diplomacy>(vec![DipRecord::Abilities(r)]) {
            Ok(()) => tracing::info!(%peer, "diplomacy_abilities=stored"),
            Err(why) => {
                tracing::debug!(%peer, %why, "diplomacy_abilities=refused");
                self.dip.post.beside.keep_word(peer, word);
            }
        }
    }

    fn dip_note_logo(&mut self, c: &Contact, bytes: Vec<u8>) {
        self.dip_sort_logo(&c.peer, Image::new(bytes));
    }

    /// The image the newest card names goes to the disk, another one waits for a
    /// card.
    fn dip_sort_logo(&mut self, peer: &str, image: Image) {
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        // a record another seat made is not the image
        let held = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(peer)));
        let held = held.and_then(|e| logo(o, e)).is_some_and(|l| l.file.sha256 == image.sha256);
        let named = self.dip_beside(o, peer).is_ok_and(|(_, card)| card.card.logo.as_deref() == Some(image.sha256.as_str()));
        let b = &mut self.dip.post.beside;
        if held || b.images.get(peer).is_some_and(|i| i.sha256 == image.sha256) {
            return;
        }
        if !named {
            b.early.insert(peer.to_string(), image);
            return;
        }
        let old = b.images.insert(peer.to_string(), image);
        if let Some(Step::Staging(ticket, _) | Step::Keeping(ticket, _)) = old.map(|i| i.step) {
            drop(self.ext_file_staged::<Diplomacy>(ticket, None));
        }
        self.dip_take_logo(peer);
    }

    /// Brings a partner's image as far as it gets now.
    fn dip_take_logo(&mut self, peer: &str) {
        while let Some(mut i) = self.dip.post.beside.images.remove(peer) {
            let card = self.dip.ext.open.as_ref().and_then(|o| self.dip_beside(o, peer).ok()).map(|(_, card)| card);
            let card = card.filter(|c| c.card.logo.as_deref() == Some(i.sha256.as_str()));
            let size = u64::try_from(i.bytes.len()).unwrap_or(u64::MAX);
            i.step = match std::mem::replace(&mut i.step, Step::Waits) {
                Step::Waits => {
                    if card.is_none() {
                        self.dip.post.beside.early.entry(peer.to_string()).or_insert(i);
                        return;
                    }
                    if self.dip_running() < i.after {
                        self.dip.post.beside.images.insert(peer.to_string(), i);
                        return;
                    }
                    let Ok((ticket, blobs)) = self.ext_file_begin::<Diplomacy>(peer, false, size) else {
                        self.dip.post.beside.images.insert(peer.to_string(), i);
                        return;
                    };
                    let bytes = i.bytes.clone();
                    let stage = move || {
                        if !is_logo(&bytes) {
                            return Err(std::io::ErrorKind::InvalidData.into());
                        }
                        let mut w = blobs.stage(size)?;
                        w.push(&bytes)?;
                        w.finish()
                    };
                    Step::Staging(ticket, off_actor(stage))
                }
                Step::Staging(ticket, mut hear) => match hear.try_recv() {
                    Err(oneshot::error::TryRecvError::Empty) => {
                        i.step = Step::Staging(ticket, hear);
                        self.dip.post.beside.images.insert(peer.to_string(), i);
                        return;
                    }
                    Ok(Ok(blob)) => match self.ext_file_place::<Diplomacy>(ticket, &blob) {
                        Ok(Placed::Here(_)) => return self.dip_logo_came(peer, card, i, size),
                        Ok(Placed::At(scope)) => Step::Keeping(ticket, off_actor(move || blob.keep(&scope).map(drop))),
                        Err(why) => return self.dip_logo_rests(peer, i, &why),
                    },
                    failed => return self.dip_logo_failed(peer, i, ticket, failed.ok().and_then(Result::err)),
                },
                Step::Keeping(ticket, mut hear) => match hear.try_recv() {
                    Err(oneshot::error::TryRecvError::Empty) => {
                        i.step = Step::Keeping(ticket, hear);
                        self.dip.post.beside.images.insert(peer.to_string(), i);
                        return;
                    }
                    Ok(Ok(())) => match self.ext_file_kept::<Diplomacy>(ticket) {
                        Ok(_) => return self.dip_logo_came(peer, card, i, size),
                        Err(why) => return self.dip_logo_rests(peer, i, &why),
                    },
                    failed => return self.dip_logo_failed(peer, i, ticket, failed.ok().and_then(Result::err)),
                },
            };
            self.dip.post.beside.images.insert(peer.to_string(), i);
        }
    }

    /// The disk did not take it. `None`: whoever wrote it is gone.
    fn dip_logo_failed(&mut self, peer: &str, i: Image, ticket: u64, why: Option<std::io::Error>) {
        drop(self.ext_file_staged::<Diplomacy>(ticket, None));
        match why {
            // no logo, and none the next time
            Some(e) if e.kind() == std::io::ErrorKind::InvalidData => {}
            Some(e) => self.dip_logo_rests(peer, i, &e),
            None => self.dip_logo_rests(peer, i, &"stopped"),
        }
    }

    fn dip_logo_rests(&mut self, peer: &str, mut i: Image, why: &dyn std::fmt::Display) {
        let Some(secs) = LOGO_RESTS.get(i.failed) else {
            tracing::warn!(%peer, error = %why, "diplomacy_logo=given_up");
            return;
        };
        tracing::debug!(%peer, error = %why, secs, "diplomacy_logo=rests");
        (i.step, i.failed, i.after) = (Step::Waits, i.failed + 1, self.dip_running().saturating_add(*secs));
        self.dip.post.beside.images.insert(peer.to_string(), i);
    }

    fn dip_logo_came(&mut self, peer: &str, card: Option<Signed>, i: Image, size: u64) {
        let Some(card) = card else {
            self.dip.post.beside.early.entry(peer.to_string()).or_insert(i);
            return;
        };
        let file = ExtFile { name: ExtText(LOGO_NAME.into()), mime: ExtText(LOGO_MIME.into()), size, sha256: i.sha256.clone() };
        // said already, and the others may lack the image too
        let e = self.dip.ext.open.as_ref().and_then(|o| o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(peer))));
        let me = self.member();
        let own = |h: &DipRecord| matches!(h, DipRecord::Logo(l) if l.via == me && l.card == card.digest && l.file == file);
        let rec = e.and_then(|e| e.records().find(|h| own(&h.rec))).map(|h| h.hash);
        match rec {
            Some(rec) => drop(self.with_ext::<Diplomacy, _>(|st, o| st.ext_files_publish(o, &rec))),
            None => {
                if let Err(why) = self.dip_put_logo(peer, card.digest, file) {
                    self.dip_logo_rests(peer, i, &why);
                }
            }
        }
    }

    fn dip_put_logo(&mut self, peer: &str, card: String, file: ExtFile) -> Result<(), NotPut> {
        let sk = self.identity_sk.as_ref().ok_or(NotPut::NotOpen)?;
        let mut r = PartnerLogo { peer: peer.to_string(), card, file, via: self.member(), sig: String::new() };
        r.sig = identity_sign(sk, &r.signed_bytes(&self.republic_id()));
        let put = self.ext_put::<Diplomacy>(vec![DipRecord::Logo(r)]);
        match &put {
            Ok(()) => tracing::info!(%peer, "diplomacy_logo=stored"),
            Err(why) => tracing::debug!(%peer, %why, "diplomacy_logo=refused"),
        }
        put
    }

    /// Every seat with the image the card names says so itself, also when the next
    /// card names the same: no other seat's word can take the image away, and it
    /// need not come again.
    fn dip_renew_logos(&mut self, hearers: &[(Contact, Signed)]) {
        if self.ext_files_unready().is_some() {
            return;
        }
        let Some(o) = self.dip.ext.open.as_ref() else { return };
        let (mut out, me) = (Vec::new(), self.member());
        for (c, _) in hearers {
            let Some(e) = o.shelf.root(&hash_of(&molt_core::ext_store::beside_root(&c.peer))) else { continue };
            let (Some(l), Some(card)) = (logo(o, e), card_of(o, &c.pk)) else { continue };
            let said = logos(e).any(|x| x.via == me && x.card == card.digest && x.file == l.file);
            if said || card.card.logo.as_deref() != Some(l.file.sha256.as_str()) {
                continue;
            }
            out.push((c.peer.clone(), card.digest, l.file.clone()));
        }
        for (peer, card, file) in out {
            // the next beat tries again
            let _ = self.dip_put_logo(&peer, card, file);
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
