// SPDX-License-Identifier: GPL-3.0-or-later

//! Messages as members see them: writing, taking back, the two folders, and
//! the end of a connection.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use molt_core::check::CheckState;
use molt_core::diplomacy::{
    CancelMessage, Contact, DiplomacyOp, DiplomacyRefusal, Folder, History, Message, MessageState, MessageView, MessagesView, ModeValue,
    OutsideText, Purge, Said, Separate, StateCheck, VoidReason, WaitReason, PAGE_ROWS,
};
use molt_core::ext_store::{files_digest, files_ok, DipContent, DipRecord, ExtFile, ExtText, FileView, CONTENT_MAX};
use molt_core::{MoltError, ProposalState, Reply, Surface};
use molt_net::ext_frames::Hash;
use molt_net::file_plane::ext_files_key;
use molt_storage::identity_sign;
use serde_json::Value;

use super::check::blank;
use super::book::{arrived, content, content_hash, inbound, inbound_hash, is_held, Diplomacy, Entry};
use super::contact::{is_delivered, refused, Gate};
use super::group::{Decided, Party};
use super::waits::wait;
use crate::consulate::client::{parts, Parts};
use crate::ext_store::consulate::preview;
use crate::check::verdict::FILE_NOT_PASSED;
use crate::ext_store::files::{whole_bytes, BlobAt};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// Undelivered messages to one partner: the chain keeps
/// [`molt_core::diplomacy::MESSAGES_KEPT`] of all, and drops the oldest.
const UNDELIVERED_MAX: usize = 32;

#[cfg(test)]
thread_local! {
    /// Rows made on this thread.
    pub(super) static ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Message ids and the versions named for each.
pub(super) type Votes = BTreeMap<String, BTreeSet<String>>;

fn void(why: VoidReason) -> MoltError {
    refused(DiplomacyRefusal::Void(why))
}

/// What [`molt_core::Command::DiplomacyList`] asks for.
pub(crate) struct Listing {
    pub(crate) folder: Folder,
    pub(crate) peer: Option<String>,
    pub(crate) search: String,
    pub(crate) oldest_first: bool,
    pub(crate) around: Option<String>,
    pub(crate) page: usize,
}

fn found(r: &MessageView, needle: &str) -> bool {
    let theirs = r.external.as_ref().map(|x| (&x.text, &x.json));
    let (text, json) = theirs.unwrap_or((&r.text, &r.json));
    [text, json].into_iter().flatten().any(|t| t.0.to_lowercase().contains(needle))
}

/// What the statement of `c` says of its parts, `cd` being their digest: with
/// files it names their key too.
pub(super) fn signed_content(c: &DipContent, cd: &str) -> String {
    if c.files.is_empty() {
        return cd.to_string();
    }
    files_digest(cd, &ext_files_key(&hash_of(&c.salt)))
}

impl State {
    /// A seat approves only a text it can read, with every file it names.
    pub(crate) fn dip_text_missing(&self, payload: &Value) -> Option<DiplomacyRefusal> {
        let Ok(DiplomacyOp::Message(m)) = serde_json::from_value(payload.clone()) else { return None };
        let e = self.dip.ext.open.as_ref().and_then(|o| o.shelf.root(&hash_of(&m.id)));
        let fits = e.and_then(|e| Some((content(e)?, e.life.cd.as_deref()?))).is_some_and(|(c, cd)| {
            c.peer == m.peer && c.reply_to == m.reply_to && c.derived_version_of(&self.republic_id(), cd) == m.version
        });
        if !fits {
            return Some(DiplomacyRefusal::NoContent);
        }
        let here = self.dip.ext.open.as_ref().zip(e).is_some_and(|(o, e)| is_held(o, e));
        (!here).then_some(DiplomacyRefusal::FilesAwaited)
    }

    /// The partner `peer`, if a message can go to it now.
    fn dip_addressee(&self, peer: &str) -> Result<(&Open<Diplomacy>, Contact), MoltError> {
        self.dip_ready_key()?;
        let o = self.dip_store()?;
        let g = self.dip_group();
        let c = match g.peer(peer) {
            Some(Party::Live(_, c)) => c,
            Some(Party::Ended(_)) => return Err(void(VoidReason::Separated)),
            None => return Err(void(VoidReason::UnknownContact)),
        };
        if self.dip_ended_by_partner(o, c) {
            return Err(refused(DiplomacyRefusal::EndedByPartner));
        }
        if self.dip_relinks(o, c) {
            return Err(refused(self.dip_relink_refusal()));
        }
        if !self.dip_link(o, c).active {
            return Err(refused(DiplomacyRefusal::NotActive));
        }
        Ok((o, c.clone()))
    }

    /// Whether files can go to `peer`.
    pub(crate) fn takes_message_files(&self, peer: &str) -> Result<(), MoltError> {
        let (o, c) = self.dip_addressee(peer)?;
        if self.dip_takes_files(o, &c, self.presence_now()) { Ok(()) } else { Err(refused(DiplomacyRefusal::PartnerTakesNoFiles)) }
    }

    /// File `sha256` of message `id`, if this caller may have it.
    pub(crate) fn message_file(&self, id: &str, sha256: &str) -> Result<(ExtFile, BlobAt), MoltError> {
        self.dip_require()?;
        let o = self.dip.ext.open.as_ref().ok_or(refused(DiplomacyRefusal::StoreBehind))?;
        let (root, open) = (hash_of(id), self.dip_open_votes());
        let row = || self.dip_inbox_row(o, &root).or_else(|| self.dip_outbox_row(o, &root, &open));
        let row = Some(hex::encode(root)).filter(|h| h == id).and_then(|_| row()).ok_or_else(|| void(VoidReason::UnknownMessage))?;
        if row.precheck.withheld {
            return Err(MoltError::Check(FILE_NOT_PASSED));
        }
        if !self.dip_shows(o, &root, &open) {
            return Err(refused(DiplomacyRefusal::NoContent));
        }
        self.file_of(o, &root, |r| matches!(r, DipRecord::Content(_) | DipRecord::Inbound(_)), sha256)
    }

    /// [`molt_core::Command::DiplomacyMessage`] without files.
    #[cfg(test)]
    pub(crate) fn cmd_diplomacy_message(
        &mut self,
        peer: String,
        text: Option<ExtText>,
        json: Option<ExtText>,
        reply_to: Option<&str>,
    ) -> Result<Reply, MoltError> {
        self.dip_message_with(peer, text, json, Vec::new(), reply_to)
    }

    /// [`molt_core::Command::DiplomacyMessage`].
    pub(crate) fn dip_message_with(
        &mut self,
        peer: String,
        text: Option<ExtText>,
        json: Option<ExtText>,
        files: Vec<ExtFile>,
        reply_to: Option<&str>,
    ) -> Result<Reply, MoltError> {
        let (o, c) = self.dip_addressee(&peer)?;
        let g = self.dip_group();
        let open = g.messages.iter().filter(|d| d.message.peer == peer && !d.cancelled && !is_delivered(o, &d.message.id));
        if open.count() >= UNDELIVERED_MAX {
            return Err(refused(DiplomacyRefusal::Undelivered));
        }
        let reply_to = reply_to.map(|id| self.dip_message_id(o, &peer, id).ok_or(void(VoidReason::UnknownMessage))).transpose()?;
        let malformed = |why: String| refused(DiplomacyRefusal::Malformed(why));
        // files need no text beside them
        let blank = text.is_none() && json.is_none() && !files.is_empty();
        let (text, json) = if blank { (None, None) } else {
            parts(text, json, CONTENT_MAX).map_err(|e| {
                malformed(match e {
                    Parts::TooLarge => format!("over {CONTENT_MAX} bytes"),
                    Parts::Malformed(why) => why,
                })
            })?
        };
        files_ok(&files, [&text, &json].into_iter().flatten().map(|t| t.0.len()).sum()).map_err(malformed)?;
        if !files.is_empty() && !self.dip_takes_files(o, &c, self.presence_now()) {
            return Err(refused(DiplomacyRefusal::PartnerTakesNoFiles));
        }
        let limit = self.dip_agreed(o, &c);
        if whole_bytes(text.as_ref(), json.as_ref(), &files) > u64::from(limit) {
            return Err(refused(DiplomacyRefusal::OverLimit(limit)));
        }
        self.open_cap_gate()?;
        let dry = || MoltError::Engine("no random numbers".into());
        let (id, salt) = (super::drive::random().ok_or_else(dry)?, super::drive::random().ok_or_else(dry)?);
        let mut c = DipContent {
            id: hex::encode(*id),
            peer: peer.clone(),
            reply_to: reply_to.clone(),
            salt: hex::encode(*salt),
            text,
            json,
            files,
            by: self.member(),
            at: self.presence_now(),
            sig: String::new(),
        };
        let rid = self.republic_id();
        c.sig = identity_sign(self.identity_sk.as_ref().ok_or(refused(DiplomacyRefusal::StoreBehind))?, &c.signed_bytes(&rid));
        let message = Message { id: c.id.clone(), peer, reply_to, version: c.derived_version(&rid), epoch: self.diplomacy_mode().off_rev };
        self.ext_put::<Diplomacy>(vec![DipRecord::Content(c)]).map_err(|e| self.not_put(e, DiplomacyRefusal::Full))?;
        self.dip_propose(DiplomacyOp::Message(message))
    }

    /// [`molt_core::Command::DiplomacyCancel`].
    pub(crate) fn cmd_diplomacy_cancel(&mut self, id: String) -> Result<Reply, MoltError> {
        self.dip_require()?;
        if self.dip.ext.open.as_ref().is_some_and(|o| is_delivered(o, &id)) {
            return Err(refused(DiplomacyRefusal::NoChange));
        }
        self.dip_propose(DiplomacyOp::Cancel(CancelMessage { id }))
    }

    /// [`molt_core::Command::DiplomacySeparate`].
    pub(crate) fn cmd_diplomacy_separate(&mut self, peer: String, history: History) -> Result<Reply, MoltError> {
        self.dip_require()?;
        self.dip_propose(DiplomacyOp::Separate(Separate { peer, history }))
    }

    /// [`molt_core::Command::DiplomacyPurge`].
    pub(crate) fn cmd_diplomacy_purge(&mut self, peer: String) -> Result<Reply, MoltError> {
        self.dip_require()?;
        self.dip_propose(DiplomacyOp::Purge(Purge { peer }))
    }

    /// The message id behind a row of `peer`.
    fn dip_message_id(&self, o: &Open<Diplomacy>, peer: &str, row: &str) -> Option<String> {
        let root = hash_of(row);
        if let Some(t) = o.shelf.index().inbound(&root) {
            let g = self.dip_group();
            let c = g.peer(peer)?.contact();
            return match t.said.said() {
                Said::Message { id, .. } if self.dip_conn_fits(o, c, &t.said).is_ok() => Some(id.clone()),
                _ => None,
            };
        }
        o.shelf.root(&root).and_then(content).filter(|c| c.peer == peer && c.id == row).map(|c| c.id.clone())
    }

    /// Whether a reply of ours to message `to` of `peer` stands, `but` left out:
    /// not taken back, or delivered before that.
    pub(super) fn dip_answered(&self, o: &Open<Diplomacy>, peer: &str, to: &str, but: Option<&str>) -> bool {
        let stands = |d: &Decided| but != Some(d.message.id.as_str()) && (!d.cancelled || is_delivered(o, &d.message.id));
        self.dip_group().replies_to(peer, to).any(stands)
    }

    /// The row of message `id` on the connection `conn`.
    fn dip_row_of(o: &Open<Diplomacy>, conn: &str, id: &str) -> Option<String> {
        let theirs = o.shelf.index().message(conn, id).map(hex::encode);
        theirs.or_else(|| o.shelf.root(&hash_of(id)).and_then(content).map(|c| c.id.clone()))
    }

    fn dip_inbox_row(&self, o: &Open<Diplomacy>, root: &Hash) -> Option<MessageView> {
        let t = o.shelf.index().inbound(root)?;
        let g = self.dip_group();
        let party = g.parties().find(|p| self.dip_conn_fits(o, p.contact(), &t.said).is_ok())?;
        self.dip_inbox_row_of(o, root, &party)
    }

    /// The last row of the history with `peer`, looked up from its end.
    pub(super) fn dip_last(&self, o: &Open<Diplomacy>, peer: &str, open: &Votes) -> Option<MessageView> {
        let (g, ix) = (self.dip_group(), o.shelf.index());
        let party = g.peer(peer)?;
        let mut theirs: Option<(u64, Reverse<Hash>)> = None;
        let conn = self.dip_conn(o, party.contact());
        for (dated, root) in conn.iter().flat_map(|c| ix.latest(c)) {
            let at = o.shelf.root(&root).map(arrived)?;
            theirs = theirs.max(Some((at, Reverse(root))));
            if dated {
                break;
            }
        }
        let theirs = theirs.and_then(|(_, Reverse(root))| self.dip_inbox_row_of(o, &root, &party));
        // looked up before a row is made: many may be up for a vote
        let shown = |id: &str| is_delivered(o, id) || g.message(id).is_some() || !open.contains_key(id) && ix.own_message(id).is_some();
        let ours = ix.latest_contents(peer).find(|r| shown(&hex::encode(r))).and_then(|r| self.dip_outbox_row(o, &r, open));
        theirs.into_iter().chain(ours).max_by(|a, b| a.at.cmp(&b.at).then_with(|| b.id.cmp(&a.id)))
    }

    fn dip_inbox_row_of(&self, o: &Open<Diplomacy>, root: &Hash, party: &Party<'_>) -> Option<MessageView> {
        #[cfg(test)]
        ROWS.set(ROWS.get() + 1);
        let (t, e) = (o.shelf.index().inbound(root)?, o.shelf.root(root)?);
        let Said::Message { id, reply_to, .. } = t.said.said() else { return None };
        let i = inbound(e)?;
        let (text, json) = preview(i.text.clone(), i.json.clone());
        let precheck = self.dip_message_checked(root, party);
        let mut external = Some(OutsideText { untrusted: true, text, json });
        if precheck.withheld {
            blank(&mut external);
        }
        let files = self.dip_files(o, e, precheck.withheld, self.dip_is_checked(party));
        Some(MessageView {
            id: hex::encode(root),
            peer: party.contact().peer.clone(),
            state: MessageState::Received,
            at: arrived(e),
            by: None,
            reply_to: reply_to.as_ref().and_then(|r| Self::dip_row_of(o, t.said.conn()?, r)),
            answered: self.dip_answered(o, &party.contact().peer, id, None),
            other_reply: false,
            unconfirmed_since: None,
            waits: Vec::new(),
            text: None,
            json: None,
            files,
            external,
            precheck,
        })
    }

    fn dip_files(&self, o: &Open<Diplomacy>, e: &Entry, withheld: bool, open: bool) -> Vec<FileView> {
        e.records().flat_map(|h| self.files_shown(o, e, &h.rec, withheld, open)).collect()
    }

    /// The text of `root` is the one voted on, and no other vote names it.
    fn dip_shows(&self, o: &Open<Diplomacy>, root: &Hash, open: &Votes) -> bool {
        let Some((c, cd)) = o.shelf.root(root).and_then(|e| Some((content(e)?, e.life.cd.as_deref()?))) else { return true };
        let one = self.dip_group().message(&c.id).is_some() || open.get(&c.id).map_or(true, |v| v.len() == 1);
        one && self.dip_content_fits(o, open, c, cd) != Some(false)
    }

    /// `open`: the messages up for a vote.
    fn dip_outbox_row(&self, o: &Open<Diplomacy>, root: &Hash, open: &Votes) -> Option<MessageView> {
        #[cfg(test)]
        ROWS.set(ROWS.get() + 1);
        let c = content(o.shelf.root(root)?)?;
        let g = self.dip_group();
        let party = g.peer(&c.peer)?;
        let signed = o.shelf.index().own_message(&c.id);
        let state = match g.message(&c.id) {
            _ if is_delivered(o, &c.id) => MessageState::Delivered,
            None if open.contains_key(&c.id) => MessageState::Proposed,
            // the chain no longer keeps it
            None if signed.is_some() => MessageState::Cancelled,
            None => return None,
            Some(d) if d.cancelled || !party.is_live() || self.dip_ended_by_partner(o, party.contact()) => MessageState::Cancelled,
            Some(d) if self.dip_gate(d.id) != Gate::Due => MessageState::Settling,
            Some(_) if self.dip_mode() != ModeValue::On => MessageState::Held,
            Some(_) if signed.is_some() => MessageState::Sending,
            Some(_) => MessageState::Signing,
        };
        let waits = match state {
            MessageState::Settling | MessageState::Held | MessageState::Signing if self.dip_relinks(o, party.contact()) => {
                let sure = self.dip_checked() == StateCheck::Done;
                vec![wait(if sure { WaitReason::Relink } else { WaitReason::Store }, Vec::new(), None)]
            }
            MessageState::Signing => self.dip_sign_wait().into_iter().collect(),
            _ => Vec::new(),
        };
        let since = signed.filter(|_| state == MessageState::Sending).and_then(|r| o.shelf.root(r)).map(|e| e.life.since);
        let precheck = self.dip_own_checked(o, &c.peer, c.reply_to.as_deref());
        let (text, json) = if !precheck.withheld && self.dip_shows(o, root, open) { preview(c.text.clone(), c.json.clone()) } else { (None, None) };
        Some(MessageView {
            id: c.id.clone(),
            peer: c.peer.clone(),
            state,
            at: c.at,
            by: Some(c.by.clone()),
            reply_to: c.reply_to.as_ref().and_then(|r| Self::dip_row_of(o, &self.dip_conn(o, party.contact())?, r)),
            answered: self.dip_answered(o, &c.peer, &c.id, None),
            other_reply: c.reply_to.as_ref().is_some_and(|to| self.dip_answered(o, &c.peer, to, Some(&c.id))),
            unconfirmed_since: since,
            waits,
            text,
            json,
            files: self.dip_files(o, o.shelf.root(root)?, precheck.withheld || !self.dip_shows(o, root, open), true),
            external: None,
            precheck,
        })
    }

    /// Whether these parts are what was decided, or else signed, or else what is
    /// up for a vote. `None`: nothing says what the message is to be.
    pub(super) fn dip_content_fits(&self, o: &Open<Diplomacy>, votes: &Votes, c: &DipContent, cd: &str) -> Option<bool> {
        let version = || c.derived_version_of(&self.republic_id(), cd);
        if let Some(d) = self.dip_group().message(&c.id) {
            return Some(d.message.peer == c.peer && d.message.version == version());
        }
        if let Some(t) = o.shelf.index().own_message(&c.id).and_then(|root| o.shelf.index().own(root)) {
            return Some(matches!(t.said.said(), Said::Message { content, .. } if *content == signed_content(c, cd)));
        }
        votes.get(&c.id).map(|v| v.contains(&version()))
    }

    /// The versions up for a vote, by message.
    pub(super) fn dip_open_votes(&self) -> Votes {
        let open = self.proposals.values().filter(|p| p.surface == Surface::Diplomacy && p.state == ProposalState::Proposed);
        let open = open.filter(|p| p.payload.get("op").and_then(Value::as_str) == Some("message"));
        let mut out = Votes::new();
        for p in open {
            let of = |field| p.payload.get(field).and_then(Value::as_str).map(str::to_string);
            if let (Some(id), Some(version)) = (of("id"), of("version")) {
                out.entry(id).or_default().insert(version);
            }
        }
        out
    }

    /// [`molt_core::Command::DiplomacyList`].
    pub(crate) fn cmd_diplomacy_list(&self, q: &Listing) -> Result<Reply, MoltError> {
        self.dip_require()?;
        if q.folder == Folder::History && q.peer.is_none() {
            return Err(refused(DiplomacyRefusal::Malformed("a history needs `peer`".into())));
        }
        let mut view = MessagesView { mode: self.diplomacy_mode().value, synced: false, total: 0, page: 0, pages: 1, rows: Vec::new() };
        let Some(o) = self.dip.ext.open.as_ref() else { return Ok(Reply::DiplomacyList(Box::new(view))) };
        view.synced = o.shelf.meta.synced;
        let (ix, open) = (o.shelf.index(), self.dip_open_votes());
        let mut rows: Vec<MessageView> = Vec::new();
        if q.folder != Folder::Outbox {
            rows.extend(ix.all_messages().filter_map(|r| self.dip_inbox_row(o, r)));
        }
        if q.folder != Folder::Inbox {
            let said = ix.all_contents().filter_map(|r| self.dip_outbox_row(o, r, &open));
            // what is still voted on stands with the proposals
            rows.extend(said.filter(|r| r.state != MessageState::Proposed));
        }
        let needle = q.search.trim().to_lowercase();
        rows.retain(|r| q.peer.as_ref().map_or(true, |p| r.peer == *p) && (needle.is_empty() || found(r, &needle)));
        rows.sort_by(|a, b| {
            let by = a.at.cmp(&b.at);
            (if q.oldest_first { by } else { by.reverse() }).then_with(|| a.id.cmp(&b.id))
        });
        let around = q.around.as_ref().and_then(|id| rows.iter().position(|r| r.id == *id)).map(|at| at / PAGE_ROWS);
        view.total = rows.len();
        view.pages = rows.len().div_ceil(PAGE_ROWS).max(1);
        view.page = around.unwrap_or(q.page).min(view.pages - 1);
        view.rows = rows.into_iter().skip(view.page * PAGE_ROWS).take(PAGE_ROWS).collect();
        Ok(Reply::DiplomacyList(Box::new(view)))
    }

    /// [`molt_core::Command::DiplomacyRead`].
    pub(crate) fn cmd_diplomacy_read(&mut self, id: &str) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let unknown = || void(VoidReason::UnknownMessage);
        let o = self.dip.ext.open.as_ref().ok_or(refused(DiplomacyRefusal::StoreBehind))?;
        let root = hash_of(id);
        let e = o.shelf.root(&root).filter(|_| hex::encode(root) == id).ok_or_else(unknown)?;
        let row = self.dip_inbox_row(o, &root).or_else(|| self.dip_outbox_row(o, &root, &self.dip_open_votes()));
        let mut row = row.ok_or_else(unknown)?;
        if row.precheck.withheld {
            return Ok(Reply::DiplomacyMessage(Box::new(row)));
        }
        if !self.dip_shows(o, &root, &self.dip_open_votes()) {
            return Err(refused(DiplomacyRefusal::NoContent));
        }
        let bytes = content_hash(e).or_else(|| inbound_hash(e)).and_then(|h| self.ext_bytes(o, &h));
        match bytes.and_then(|b| DipRecord::from_bytes(&b).ok()) {
            Some(DipRecord::Content(c)) => (row.text, row.json) = (c.text, c.json),
            Some(DipRecord::Inbound(i)) => row.external = Some(OutsideText { untrusted: true, text: i.text, json: i.json }),
            _ => return Err(refused(DiplomacyRefusal::NoContent)),
        }
        if row.external.is_some() {
            let new = e.life.unread;
            self.dip_note_read(&root, new, row.precheck.check.map_or(true, CheckState::passes));
        }
        if let Some(o) = self.dip.ext.open.as_mut().filter(|o| o.shelf.root(&root).is_some_and(|e| e.life.unread)) {
            o.shelf.edit(&root, |l| l.unread = false);
        }
        Ok(Reply::DiplomacyMessage(Box::new(row)))
    }
}
