// SPDX-License-Identifier: GPL-3.0-or-later

//! The members' side: what is there, and an answer, a refusal or a message
//! put to the vote.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use molt_core::board_view::request_topic;
use molt_core::check::CheckState;
use molt_core::consulate::view::{
    CardView, Direction, External, ItemRow, ItemState, ItemView, ListQuery, ListView, Pick, Picks, SeatView, SortBy, Tile, Tiles,
    VersionView, PAGE_DEFAULT, PAGE_MAX,
};
use molt_core::consulate::{decision_of, key_of, ConsulateRefusal, Discard, Mode, Send, VersionVote};
use molt_core::ext_store::{
    content_digest, message_id, version_id, ClosedKind, Content, ExtFile, ExtRecord, ExtText, FileView, Message, Role, CONTENT_MAX,
};
use molt_core::{ChannelRef, ChatMessage, MoltError, ProposalRecord, ProposalState, Reply, Surface};
use molt_net::ext_frames::Hash;
use molt_storage::identity_sign;
use serde_json::Value;

use super::client::{parts, parts_beside, Parts};
use super::*;
use crate::ext_store::consulate::{
    closed_by_off, confirmed, contents, has_cancel, intakes, is_message, marks, messages, request_of, Entry,
};
use crate::check::verdict::FILE_NOT_PASSED;
use crate::ext_store::files::BlobAt;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

type Cards<'a> = BTreeMap<Hash, Vec<(u64, &'a ProposalRecord)>>;

pub(crate) fn salt() -> Result<String, MoltError> {
    let mut b = [0u8; 32];
    getrandom::getrandom(&mut b).map_err(|e| MoltError::Engine(format!("os rng: {e}")))?;
    Ok(hex::encode(b))
}

fn own_parts(text: Option<String>, json: Option<String>, files: &[ExtFile]) -> Result<(Option<ExtText>, Option<ExtText>), MoltError> {
    let read = if files.is_empty() { parts } else { parts_beside };
    read(text.map(ExtText), json.map(ExtText), CONTENT_MAX).map_err(|e| {
        refused(ConsulateRefusal::Malformed(match e {
            Parts::TooLarge => format!("over {CONTENT_MAX} bytes"),
            Parts::Malformed(why) => why,
        }))
    })
}

/// One pass over the store, the cards and the chat.
struct Look<'a> {
    st: &'a State,
    cards: Cards<'a>,
    /// Per topic: messages and the latest.
    threads: BTreeMap<&'a str, (u32, u64)>,
    mode: Mode,
    me: String,
}

impl<'a> Look<'a> {
    fn new(st: &'a State) -> Self {
        let mut cards = Cards::new();
        for (id, p) in st.proposals.iter().filter(|(_, p)| p.surface == Surface::Consulate) {
            if let Some(root) = root_of(&p.payload) {
                cards.entry(hash_of(root)).or_default().push((*id, p));
            }
        }
        for of_one in cards.values_mut() {
            of_one.sort_by_key(|(id, _)| *id);
        }
        let mut threads: BTreeMap<&str, (u32, u64)> = BTreeMap::new();
        for ChatMessage { channel, ts, .. } in &st.chat {
            if let ChannelRef::Topic { name } = channel {
                let t = threads.entry(name).or_default();
                *t = (t.0.saturating_add(1), t.1.max(*ts));
            }
        }
        Self { st, cards, threads, mode: st.consulate_mode(), me: st.member() }
    }

    fn cards_of(&self, id: &Hash) -> &[(u64, &'a ProposalRecord)] {
        self.cards.get(id).map_or(&[], Vec::as_slice)
    }

    fn state(&self, id: &Hash, e: &Entry, thread: u32) -> ItemState {
        let message = is_message(e);
        if e.life.let_out && (message && e.life.decided.is_some()) {
            return if confirmed(e, "").is_some() { ItemState::Fetched } else { ItemState::Sent };
        }
        match e.life.closed.map(|c| c.kind) {
            Some(ClosedKind::Answer | ClosedKind::Discard | ClosedKind::Sent) if !e.life.let_out => ItemState::Decided,
            Some(ClosedKind::Answer) => {
                let fetched = e.life.version.as_ref().is_some_and(|v| confirmed(e, v).is_some());
                if fetched { ItemState::Fetched } else { ItemState::Answered }
            }
            Some(ClosedKind::Discard | ClosedKind::Off) => ItemState::Discarded,
            Some(ClosedKind::Withdrawn) => ItemState::Withdrawn,
            Some(ClosedKind::Revoked) => ItemState::Revoked,
            Some(ClosedKind::Dropped) => ItemState::Dropped,
            Some(ClosedKind::Sent) => ItemState::Sent,
            None if closed_by_off(&self.mode, e) => ItemState::Discarded,
            None if message && e.life.decided.is_some() => ItemState::Decided,
            None if self.st.ext.open.as_ref().is_some_and(|o| self.st.behind(o, id, e)) => ItemState::Decided,
            None if self.cards_of(id).iter().any(|(_, p)| p.state == ProposalState::Proposed) => ItemState::Vote,
            None if message || thread > 0 => ItemState::Discussion,
            None => ItemState::Waiting,
        }
    }

    fn picks(&self, id: &Hash, r: &ItemRow) -> In {
        let open = matches!(r.state, ItemState::Waiting | ItemState::Discussion | ItemState::Vote);
        let request = open && r.direction == Direction::In;
        let answer = |p: &ProposalRecord| p.state == ProposalState::Proposed && p.payload.get("op").and_then(Value::as_str) == Some("answer");
        In {
            my_vote: r.my_vote_missing,
            check: request && matches!(r.check, Some(CheckState::Rejected | CheckState::Failed)),
            // while the client withdraws no answer can be put up
            no_answer: request && !r.withdrawal && !self.cards_of(id).iter().any(|(_, p)| answer(p)),
            closed: matches!(r.tile, Tile::Done | Tile::Discarded | Tile::Ended),
        }
    }

    fn row(&self, id: &Hash, e: &Entry) -> ItemRow {
        let name = hex::encode(id);
        let (count, last) = self.threads.get(request_topic(&name).as_str()).copied().unwrap_or_default();
        let state = self.state(id, e, count);
        let refuses = e.life.closed.map_or_else(
            || decision_of(&self.st.chain.consulate.group, &name).is_some_and(|(_, p)| p.get("version").is_none()),
            |c| c.kind == ClosedKind::Discard,
        );
        let tile = match state {
            ItemState::Waiting => Tile::Waiting,
            ItemState::Discussion | ItemState::Vote => Tile::Discussion,
            ItemState::Decided if refuses => Tile::Discarded,
            ItemState::Decided | ItemState::Answered | ItemState::Sent | ItemState::Fetched => Tile::Done,
            ItemState::Discarded => Tile::Discarded,
            ItemState::Withdrawn | ItemState::Revoked | ItemState::Dropped => Tile::Ended,
        };
        let open = || self.cards_of(id).iter().filter(|(_, p)| p.state == ProposalState::Proposed);
        let approvals = open().map(|(id, _)| self.st.chain_approval_count(*id)).max();
        let msg = messages(e).next();
        let intake = intakes(e).min_by_key(|i| (i.at, &i.via));
        let received_at = msg.map(|m| m.at).or(intake.map(|i| i.at)).unwrap_or(e.life.since);
        let part = |t: Option<&ExtText>, j: Option<&ExtText>| t.or(j).map(|p| p.0.clone());
        let withheld = self.st.withholds(id);
        let shown = |t: Option<&ExtText>| t.filter(|_| !withheld).map(|t| t.0.clone());
        ItemRow {
            direction: if is_message(e) { Direction::Out } else { Direction::In },
            key: e.group.clone(),
            key_desc: key_of(&self.st.chain.consulate.group, &e.group).map(|k| k.desc).unwrap_or_default(),
            state,
            tile,
            withdrawal: has_cancel(e) && e.life.closed.is_none(),
            revised: e.life.closed.is_none() && e.life.revised,
            received_at,
            active_at: last.max(received_at),
            messages: count,
            approvals: approvals.map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
            my_vote_missing: open().any(|(id, p)| self.st.waits_on(*id, p, &self.me)),
            about: msg.and_then(|m| m.about.clone()).or(request_of(e).and_then(|r| r.about.clone())),
            by: msg.map(|m| m.by.clone()),
            check: self.st.check_of(id),
            withheld,
            check_stopped: self.st.check_stopped(id),
            preview: msg.filter(|_| !withheld).and_then(|m| part(m.text.as_ref(), m.json.as_ref())),
            files: look_files(self.st, e, |r| matches!(r, ExtRecord::Message(_)), withheld),
            external: request_of(e).map(|r| External {
                untrusted: true,
                via_key: r.key.chars().take(4).collect(),
                via_seat: intake.map(|i| i.via.clone()).unwrap_or_default(),
                idempotency_key: shown(Some(&r.idem)),
                text: shown(r.text.as_ref()),
                json: shown(r.json.as_ref()),
                files: look_files(self.st, e, |r| matches!(r, ExtRecord::Request(_)), withheld),
            }),
            id: name,
        }
    }
}

/// The files of the first record of `e` that is `of` these.
fn look_files(st: &State, e: &Entry, of: impl Fn(&ExtRecord) -> bool, withheld: bool) -> Vec<FileView> {
    let rec = e.records().map(|h| &h.rec).find(|r| of(r));
    let open = e.life.is_open(st.presence_now());
    st.ext.open.as_ref().zip(rec).map(|(o, rec)| st.files_shown(o, e, rec, withheld, open)).unwrap_or_default()
}

/// The categories of one row. Nothing here is withheld from anybody: it is
/// the row's own state and cards.
#[derive(Clone, Copy)]
struct In {
    my_vote: bool,
    check: bool,
    no_answer: bool,
    closed: bool,
}

impl In {
    fn mine(self) -> bool {
        self.my_vote || self.check || self.no_answer
    }

    fn has(self, pick: Pick) -> bool {
        match pick {
            Pick::Mine => self.mine(),
            Pick::MyVote => self.my_vote,
            Pick::Check => self.check,
            Pick::NoAnswer => self.no_answer,
            Pick::Closed => self.closed,
        }
    }

    fn add_to(self, to: &mut Picks) {
        for (yes, n) in [
            (self.mine(), &mut to.mine),
            (self.my_vote, &mut to.my_vote),
            (self.check, &mut to.check),
            (self.no_answer, &mut to.no_answer),
            (self.closed, &mut to.closed),
        ] {
            *n = n.saturating_add(u32::from(yes));
        }
    }
}

fn found(r: &ItemRow, needle: &str) -> bool {
    let in_it = |t: &str| t.to_lowercase().contains(needle);
    let ext = r.external.as_ref();
    let texts = [r.preview.as_ref(), ext.and_then(|e| e.text.as_ref()), ext.and_then(|e| e.json.as_ref())];
    let ids = [Some(&r.id), Some(&r.key), Some(&r.key_desc), r.about.as_ref()];
    ids.into_iter().chain(texts).flatten().any(|t| in_it(t))
}

fn order(by: SortBy, a: &ItemRow, b: &ItemRow) -> Ordering {
    match by {
        SortBy::Received => a.received_at.cmp(&b.received_at),
        SortBy::Activity => a.active_at.cmp(&b.active_at),
        SortBy::Key => a.key.cmp(&b.key),
        SortBy::State => a.state.cmp(&b.state),
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl State {
    /// The open requests of each key, against its limit.
    pub(crate) fn open_per_key(&self) -> BTreeMap<String, u32> {
        let mode = self.consulate_mode();
        let mut out: BTreeMap<String, u32> = BTreeMap::new();
        for (o, (id, e)) in self.ext.open.iter().flat_map(|o| o.shelf.roots().map(move |r| (o, r))) {
            if self.client_open(o, &mode, id, e) {
                *out.entry(e.group.clone()).or_default() += 1;
            }
        }
        out
    }

    /// Whether a client works with `key`: an open request, or an answer or
    /// message it did not fetch.
    pub(crate) fn consulate_key_in_use(&self, key: &str) -> bool {
        let waits = |o: &Open| {
            let theirs = o.shelf.roots().filter(|(_, e)| e.group == key);
            theirs.map(|(_, e)| e).any(|e| Self::to_confirm(e).is_some_and(|v| confirmed(e, &v).is_none()))
        };
        self.open_per_key().contains_key(key) || self.ext.open.as_ref().is_some_and(|o| waits(o))
    }

    /// [`molt_core::Command::ConsulateList`].
    pub(crate) fn cmd_consulate_list(&self, q: &ListQuery) -> Result<Reply, MoltError> {
        self.require_consulate()?;
        let mut view = ListView {
            mode: self.consulate_mode(),
            synced: self.ext_synced(),
            tiles: Tiles::default(),
            picks: None,
            total: 0,
            page: 0,
            pages: 1,
            rows: Vec::new(),
        };
        let Some(o) = self.ext.open.as_ref() else { return Ok(Reply::ConsulateList(Box::new(view))) };
        let look = Look::new(self);
        let needle = q.search.trim().to_lowercase();
        // what this caller is not shown is not searched, so not counted either
        let mut rows: Vec<(ItemRow, In)> = o
            .shelf
            .roots()
            .map(|(id, e)| (id, look.row(id, e)))
            .filter(|(_, r)| q.key.as_ref().map_or(true, |k| r.key == *k))
            .filter(|(_, r)| q.direction.map_or(true, |d| r.direction == d))
            .filter(|(_, r)| needle.is_empty() || found(r, &needle))
            .map(|(id, r)| {
                let of = look.picks(id, &r);
                (r, of)
            })
            .collect();
        let mut picks = Picks::default();
        rows.iter().for_each(|(_, of)| of.add_to(&mut picks));
        view.picks = Some(picks);
        rows.retain(|(r, _)| !q.my_vote || r.my_vote_missing);
        for (r, _) in &rows {
            match r.tile {
                Tile::Waiting => view.tiles.waiting += 1,
                Tile::Discussion => view.tiles.discussion += 1,
                Tile::Done => view.tiles.done += 1,
                Tile::Discarded => view.tiles.discarded += 1,
                Tile::Ended => view.tiles.ended += 1,
            }
        }
        rows.retain(|(r, of)| q.filter.map_or(true, |t| r.tile == t) && q.pick.map_or(true, |p| of.has(p)));
        let mut rows: Vec<ItemRow> = rows.into_iter().map(|(r, _)| r).collect();
        rows.sort_by(|a, b| {
            let by = order(q.sort, a, b);
            (if q.ascending { by } else { by.reverse() }).then_with(|| a.id.cmp(&b.id))
        });
        let size = if q.page_size == 0 { PAGE_DEFAULT } else { q.page_size.min(PAGE_MAX) };
        view.total = count(rows.len());
        view.pages = view.total.div_ceil(size).max(1);
        view.page = q.page.min(view.pages - 1);
        let (skip, take) = (view.page.saturating_mul(size), size);
        view.rows = rows.into_iter().skip(usize::try_from(skip).unwrap_or(usize::MAX)).take(usize::try_from(take).unwrap_or(0)).collect();
        Ok(Reply::ConsulateList(Box::new(view)))
    }

    /// A stored record with its text.
    pub(crate) fn full_record(&self, o: &Open, hash: &Hash) -> Option<ExtRecord> {
        ExtRecord::from_bytes(&self.ext_bytes(o, hash)?).ok()
    }

    /// [`molt_core::Command::ConsulateRead`].
    pub(crate) fn cmd_consulate_read(&self, id: &str) -> Result<Reply, MoltError> {
        self.require_consulate()?;
        let unknown = || refused(ConsulateRefusal::RequestUnknown);
        let o = self.ext.open.as_ref().ok_or(refused(ConsulateRefusal::StoreBehind))?;
        let hash = hash_of(id);
        let e = o.shelf.root(&hash).filter(|_| hex::encode(hash) == id).ok_or_else(unknown)?;
        let look = Look::new(self);
        let mut row = look.row(&hash, e);
        let raw = |t: Option<ExtText>| t.map(|t| t.0);
        let (mut text, mut json) = (None, None);
        let main = e.records().find(|h| matches!(h.rec, ExtRecord::Request(_) | ExtRecord::Message(_)));
        match main.filter(|_| !row.withheld).and_then(|h| self.full_record(o, &h.hash)) {
            Some(ExtRecord::Request(r)) => {
                if let Some(x) = row.external.as_mut() {
                    (x.text, x.json) = (raw(r.text), raw(r.json));
                }
            }
            Some(ExtRecord::Message(m)) => (text, json) = (raw(m.text), raw(m.json)),
            _ => {}
        }
        let decided = e.life.decided.and(e.life.version.as_ref());
        let withheld = self.withholds_quotes(&hash);
        let mut versions: Vec<VersionView> = contents(e)
            .map(|(hash, c)| {
                let full = if withheld { None } else { self.full_record(o, hash) };
                let awaited = full.is_none() && !withheld;
                let (text, json) = match full {
                    Some(ExtRecord::Content(c)) => (raw(c.text), raw(c.json)),
                    _ => (None, None),
                };
                VersionView {
                    version: c.version.clone(),
                    role: c.role,
                    by: c.by.clone(),
                    at: c.at,
                    text,
                    json,
                    files: look_files(self, e, |r| matches!(r, ExtRecord::Content(x) if x.version == c.version), withheld),
                    awaited,
                    decided: decided == Some(&c.version),
                    fetched: confirmed(e, &c.version).is_some(),
                    withheld,
                }
            })
            .collect();
        versions.sort_by(|a, b| (a.at, &a.version).cmp(&(b.at, &b.version)));
        let cards = look.cards_of(&hash).iter().map(|(id, p)| {
            let field = |f: &str| p.payload.get(f).and_then(Value::as_str).map(str::to_string);
            CardView {
                id: *id,
                op: field("op").unwrap_or_default(),
                version: field("version"),
                state: p.state,
                my_vote_missing: self.waits_on(*id, p, &look.me),
            }
        });
        let roster = self.roster();
        let seats = marks(e).filter(|m| roster.contains(&m.by)).map(|m| SeatView {
            seat: m.by.clone(),
            ack: m.ack,
            closed: m.closed,
            released: !m.released.is_empty(),
        });
        let about_missing = row.about.as_ref().is_some_and(|a| o.shelf.root(&hash_of(a)).is_none());
        let view = ItemView {
            about_missing,
            closed: e.life.closed,
            deleted_at: self.kept_until(e),
            text,
            json,
            versions,
            cards: cards.collect(),
            seats: seats.collect(),
            release: self.release_view(&hash),
            client_sees: if is_message(e) { None } else { self.client_sees(o, &hash, e) },
            row,
        };
        Ok(Reply::ConsulateItem(Box::new(view)))
    }

    /// The key of the held request `id`.
    fn key_of_request(&self, id: &str) -> Result<String, MoltError> {
        let shelf = self.ext_caught_up().ok_or(refused(ConsulateRefusal::StoreBehind))?;
        let e = shelf.root(&hash_of(id)).filter(|e| !is_message(e)).ok_or(refused(ConsulateRefusal::RequestUnknown))?;
        Ok(e.group.clone())
    }

    /// Whether the client with `key` is to get anything.
    pub(crate) fn takes_answers(&self, key: &str) -> Result<(), MoltError> {
        self.require_feature(Surface::Consulate)?;
        if self.ext_caught_up().is_none() {
            return Err(refused(ConsulateRefusal::StoreBehind));
        }
        self.consulate_key(key)?;
        if self.consulate_accepts(key, molt_storage::now_secs()).is_none() {
            return Err(refused(ConsulateRefusal::KeyStopped));
        }
        Ok(())
    }

    /// File `sha256` of the request or message `id`, or of its `version`, if
    /// this caller may have it.
    pub(crate) fn consulate_file(&self, o: &Open, id: &str, version: Option<&str>, sha256: &str) -> Result<(ExtFile, BlobAt), MoltError> {
        let hash = hash_of(id);
        o.shelf.root(&hash).filter(|_| hex::encode(hash) == id).ok_or(refused(ConsulateRefusal::RequestUnknown))?;
        if self.withholds(&hash) || version.is_some() && self.withholds_quotes(&hash) {
            return Err(MoltError::Check(FILE_NOT_PASSED));
        }
        let of = |r: &ExtRecord| match (r, version) {
            (ExtRecord::Request(_) | ExtRecord::Message(_), None) => true,
            (ExtRecord::Content(c), Some(v)) => c.version == v,
            _ => false,
        };
        self.file_of(o, &hash, of, sha256)
    }

    fn sealing_key(&self) -> Result<&molt_storage::SigningKey, MoltError> {
        self.identity_sk.as_ref().ok_or(refused(ConsulateRefusal::NotWritten))
    }

    /// [`molt_core::Command::ConsulateAnswer`].
    pub(crate) fn cmd_consulate_answer(
        &mut self,
        request: String,
        role: Role,
        text: Option<String>,
        json: Option<String>,
        files: Vec<ExtFile>,
    ) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Consulate)?;
        let key = self.key_of_request(&request)?;
        if let Some(why) = self.ext_request_blocker(&request, &key) {
            return Err(refused(why));
        }
        let (text, json) = own_parts(text, json, &files)?;
        self.open_cap_gate()?;
        let (rid, salt) = (self.republic_id(), salt()?);
        let version = version_id(&rid, &request, role, &salt, &content_digest(text.as_ref(), json.as_ref(), &files));
        let mut c = Content {
            version: version.clone(),
            request: request.clone(),
            role,
            salt,
            text,
            json,
            files,
            by: self.member(),
            at: self.presence_now(),
            sig: String::new(),
        };
        c.sig = identity_sign(self.sealing_key()?, &c.signed_bytes(&rid));
        let vote = VersionVote { request, key, version };
        let op = match role {
            Role::Answer => ConsulateOp::Answer(vote),
            Role::Approach => ConsulateOp::Approach(vote),
        };
        self.consulate_voids(&op)?.map_or(Ok(()), |why| Err(refused(why)))?;
        self.ext_put_local(vec![ExtRecord::Content(c)]).map_err(refused)?;
        self.propose_consulate(&op)
    }

    /// [`molt_core::Command::ConsulateDiscard`], of a customer's message too.
    pub(crate) fn cmd_consulate_discard(&mut self, request: String) -> Result<Reply, MoltError> {
        self.require_feature(Surface::Consulate)?;
        let key = self.bots_key_of_event(&request).map_or_else(|| self.key_of_request(&request), Ok)?;
        self.propose_consulate(&ConsulateOp::Discard(Discard { request, key }))
    }

    /// [`molt_core::Command::ConsulateSend`].
    pub(crate) fn cmd_consulate_send(
        &mut self,
        key: String,
        about: Option<String>,
        text: Option<String>,
        json: Option<String>,
        files: Vec<ExtFile>,
    ) -> Result<Reply, MoltError> {
        self.takes_answers(&key)?;
        let (text, json) = own_parts(text, json, &files)?;
        self.open_cap_gate()?;
        let (rid, salt) = (self.republic_id(), salt()?);
        let digest = content_digest(text.as_ref(), json.as_ref(), &files);
        let id = message_id(&rid, &key, about.as_deref(), &salt, &digest);
        let mut m = Message {
            id: id.clone(),
            key: key.clone(),
            epoch: self.consulate_mode().rev,
            about,
            salt,
            text,
            json,
            files,
            by: self.member(),
            at: self.presence_now(),
            sig: String::new(),
        };
        m.sig = identity_sign(self.sealing_key()?, &m.signed_bytes(&rid));
        let op = ConsulateOp::Message(Send { id, key });
        self.consulate_voids(&op)?.map_or(Ok(()), |why| Err(refused(why)))?;
        self.ext_put_local(vec![ExtRecord::Message(m)]).map_err(refused)?;
        self.propose_consulate(&op)
    }
}
