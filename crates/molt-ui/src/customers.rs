// SPDX-License-Identifier: GPL-3.0-or-later
//! The bots' customers on screen (`docs_archive/consulate/bots_and_customers.md`): from the
//! engine's views to the list and the conversation. Pure; the window wiring is
//! `actions/customers.rs`.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use molt_core::check::{CheckState, Checked};
use molt_core::consulate::bots::{CustomerState, ImportSet};
use molt_core::consulate::bridge::DELETED;
use molt_core::consulate::desk::{Answers, BotsView, CustomerItem, CustomerView, EventContent, EventView, ReplyView};
use molt_core::consulate::door::Stop;
use molt_core::ext_store::bots::{DeliveryState, PartResult};
use molt_core::consulate::{ConsulateOp, ConsulateRefusal, VoidReason};
use molt_core::ext_store::Book;
use molt_core::{Command, MoltError, ProposalView, Reply};
use molt_engine::WalletHandle;

use crate::consulate::{check_text, hides, one_line, plain, short};
use crate::dialog::Dialogs;
use crate::ext_files::{self, Owner};
use crate::i18n::Lexicon;
use crate::labels::stamp_label;
use crate::surfaces::ProposalRowData;
use crate::ExtFileRow;

/// Rows of one page of the list.
pub(crate) const ROWS: usize = 50;

/// What a refresh asks for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Question {
    pub(crate) bot: Option<String>,
    pub(crate) search: String,
}

/// The answer to one refresh; `None`: the read failed.
#[derive(Default)]
pub(crate) struct Views {
    pub(crate) bots: Option<BotsView>,
    pub(crate) list: Option<Vec<CustomerItem>>,
    /// Whether this seat holds what the others hold.
    pub(crate) synced: bool,
    /// Of the chosen customer; `Err`: there is none of that id any more.
    pub(crate) one: Option<Result<CustomerView, ()>>,
}

/// The pane's state between pushes.
#[derive(Default)]
pub(crate) struct CustomersUi {
    pub(crate) workspace: String,
    pub(crate) lang: i32,
    pub(crate) question: Question,
    pub(crate) bots: Option<BotsView>,
    pub(crate) list: Option<Vec<CustomerItem>>,
    pub(crate) list_failed: bool,
    pub(crate) synced: bool,
    pub(crate) page: usize,
    pub(crate) selected: String,
    pub(crate) one: Option<CustomerView>,
    pub(crate) one_failed: bool,
    pub(crate) gone: bool,
    pub(crate) asked: u64,
    pub(crate) landed: u64,
    /// The messages the next reply answers, and the content each showed.
    pub(crate) ticked: BTreeMap<String, String>,
    pub(crate) dialogs: Dialogs,
    /// What the open dialog is about, as it was when it opened.
    pub(crate) about: Subject,
    /// The chat was opened from here: its way back leads here.
    pub(crate) talking: bool,
    /// This seat's member.
    pub(crate) me: String,
    /// The Consulate's open votes.
    pub(crate) pending: Vec<ProposalRowData>,
}

/// What a dialog acts on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Subject {
    pub(crate) customer: String,
    pub(crate) answers: Vec<Answers>,
    /// A message to discard, or what a member's word is about.
    pub(crate) id: String,
}

/// What a member may say about a text that did not pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Word {
    /// The id, and the one beside it; empty: nothing is asked.
    pub(crate) id: String,
    pub(crate) again: bool,
}

/// What stands where the list has no rows, in the window's numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Empty {
    No,
    Loading,
    Failed,
    Behind,
    NoHits,
    NoneYet,
}

/// A customer in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) name: String,
    /// The username or address, and the bot.
    pub(crate) under: String,
    /// Both are from outside.
    pub(crate) outside: bool,
    /// Blocked, held, left; empty for one who is served.
    pub(crate) state: String,
    pub(crate) tone: i32,
    pub(crate) open: String,
    pub(crate) at: String,
    pub(crate) unseen: bool,
}

/// The rest of what is said of a customer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct About {
    /// Their organisation.
    pub(crate) home: String,
    pub(crate) check: String,
    pub(crate) word: Word,
    /// Who and when, the text, and what may be said about it.
    pub(crate) notes: Vec<(String, String, Word)>,
}

/// One content: of a message, or of a reply.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Body {
    pub(crate) text: String,
    /// What the bridge left out.
    pub(crate) omitted: String,
    /// Which of two contents under one id.
    pub(crate) head: String,
    pub(crate) files: Vec<ExtFileRow>,
    pub(crate) hidden: bool,
    pub(crate) check: String,
    pub(crate) unseen: bool,
    pub(crate) word: Word,
    /// Names it where a reply answers it.
    pub(crate) digest: String,
}

/// A message, an edit or a reply in the conversation.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) ours: bool,
    /// It waits for a reply or a discard.
    pub(crate) open: bool,
    /// Who wrote it and when.
    pub(crate) head: String,
    pub(crate) state: String,
    pub(crate) tone: i32,
    /// What holds it up, or what it belongs to.
    pub(crate) notes: Vec<String>,
    pub(crate) bodies: Vec<Body>,
}

pub(crate) fn fill(template: &str, value: &str) -> String {
    template.replacen("{}", value, 1)
}

fn count(template: &str, n: usize) -> String {
    fill(template, &n.to_string())
}

/// Whether the read says there is no such customer here.
pub(crate) fn is_gone(e: &MoltError) -> bool {
    matches!(e, MoltError::Consulate(ConsulateRefusal::Void(VoidReason::UnknownCustomer)))
}

/// A username as it is written: a mail address has its own `@`.
fn handle(name: &str) -> String {
    if name.contains('@') { name.to_string() } else { format!("@{name}") }
}

/// What a customer is called: their name, their username, the name or
/// address the members gave, or their id.
pub(crate) fn name_of(c: &CustomerItem) -> String {
    let said = c.external.as_ref();
    let one = |t: Option<&String>| t.map(|t| one_line(t)).filter(|t| !t.is_empty());
    one(said.and_then(|e| e.name.as_ref()))
        .or_else(|| one(said.and_then(|e| e.username.as_ref())).map(|u| handle(&u)))
        .or_else(|| one(c.listed_name.as_ref()))
        .or_else(|| one(c.address.as_ref()))
        .unwrap_or_else(|| short(&c.customer))
}

/// A customer's state and tone (0 quiet, 1 waits, 4 bad).
fn state_word(l: &Lexicon, c: &CustomerItem, now: u64) -> (String, i32) {
    match c.state {
        CustomerState::Blocked => (l.bc_blocked.into(), 4),
        CustomerState::Ended => (l.bc_ended.into(), 0),
        CustomerState::Active if c.held_until.is_some_and(|t| t > now) => {
            (fill(l.bc_held_until, &stamp_label(c.held_until.unwrap_or_default())), 1)
        }
        CustomerState::Active if c.reachable == Some(false) => (l.bc_left.into(), 4),
        CustomerState::Active if c.pending => (l.bc_pending.into(), 1),
        CustomerState::Active => (String::new(), 0),
    }
}

/// How a text stands with the check, and whether agents are kept from it.
fn checked(l: &Lexicon, c: &Checked) -> (String, bool) {
    (check_text(l, c.check, c.check_stopped, true), c.check.is_some_and(|c| !c.passes()))
}

fn word(c: &Checked, id: &str) -> Word {
    if !matches!(c.check, Some(CheckState::Rejected | CheckState::Failed)) {
        return Word::default();
    }
    let ids = [c.check_id.as_deref().unwrap_or(id)].into_iter().chain(c.check_beside.as_deref());
    Word { id: ids.collect::<Vec<_>>().join(" "), again: c.check_again }
}

/// A note or a reply may quote what went: only a release opens it.
fn quoting(check_id: Option<&String>) -> Word {
    Word { id: check_id.cloned().unwrap_or_default(), again: false }
}

fn body(text: Option<&String>, files: Vec<ExtFileRow>) -> Body {
    let text = text.map(String::as_str).unwrap_or_default();
    Body { text: plain(text), hidden: hides(text), files, ..Body::default() }
}

fn omitted(l: &Lexicon, c: &EventContent) -> String {
    let Some(kind) = c.omitted.as_deref() else { return String::new() };
    if kind == DELETED {
        return l.bc_deleted.into();
    }
    let line = fill(l.bc_left_out, kind_word(l, kind));
    let why = match c.omitted_why.as_deref() {
        Some("too_large") => l.bc_why_large,
        Some("gone") => l.bc_why_gone,
        Some("refused") => l.bc_why_refused,
        _ => return line,
    };
    format!("{line}: {why}")
}

/// What the bridge could not take along; its list is closed.
fn kind_word<'a>(l: &'a Lexicon, kind: &'a str) -> &'a str {
    match kind {
        "animation" | "video" | "video_note" | "live_photo" => l.bc_om_video,
        "audio" | "voice" => l.bc_om_audio,
        "document" => l.bc_om_document,
        "photo" => l.bc_om_photo,
        "sticker" => l.bc_om_sticker,
        "location" | "venue" => l.bc_om_location,
        "contact" => l.bc_om_contact,
        "poll" => l.bc_om_poll,
        "card" => l.bc_om_card,
        _ => l.bc_om_other,
    }
}

fn event(l: &Lexicon, v: &CustomerView, e: &EventView, answered: bool) -> Entry {
    let who = name_of(&v.row);
    let mut notes = Vec::new();
    if e.edits.is_some() {
        notes.push(l.bc_edited.to_string());
    }
    if e.conflict {
        notes.push(l.bc_conflict.to_string());
    }
    let bodies = e.contents.iter().enumerate().map(|(n, c)| {
        let said = c.external.as_ref();
        let (check, unseen) = checked(l, &c.checked);
        let head = if e.contents.len() > 1 { count(l.bc_version_n, n + 1) } else { String::new() };
        let word = word(&c.checked, &c.digest);
        let theirs = Owner { store: Book::Bots, id: &e.event, version: None, ours: false };
        let files = said.map(|x| ext_files::rows(l, theirs, &x.files)).unwrap_or_default();
        Body { head, omitted: omitted(l, c), check, unseen, word, digest: c.digest.clone(), ..body(said.and_then(|x| x.text.as_ref()), files) }
    });
    let (state, tone) = if e.open {
        (l.bc_ev_open, 1)
    } else if answered {
        (l.bc_ev_answered, 3)
    } else {
        (l.bc_ev_closed, 0)
    };
    Entry {
        id: e.event.clone(),
        ours: false,
        open: e.open,
        head: format!("{who} · {}", stamp_label(e.at)),
        state: state.into(),
        tone,
        bodies: bodies.collect(),
        notes,
    }
}

/// How far a reply is, and its tone.
fn reply_word(l: &Lexicon, r: &ReplyView, mail: bool) -> (String, i32) {
    let there = r.results.values().filter(|p| matches!(p, PartResult::Accepted { .. })).count();
    let of = |n: usize| l.bc_rp_parts.replacen("{a}", &n.to_string(), 1).replacen("{b}", &r.parts.unwrap_or_default().to_string(), 1);
    let refused = r.results.values().any(|p| matches!(p, PartResult::Refused { .. }));
    match r.state {
        _ if !r.decided && r.card.is_some() => (l.bc_rp_vote.into(), 2),
        _ if !r.decided => (l.bc_rp_dropped.into(), 0),
        DeliveryState::Waiting => (l.bc_rp_decided.into(), 2),
        DeliveryState::Begun => (of(there), 2),
        DeliveryState::Uncertain => (l.bc_rp_doubt.into(), 4),
        DeliveryState::Done if refused => (of(there), 4),
        DeliveryState::Done if mail => (l.bc_rp_mailed.into(), 3),
        DeliveryState::Done => (l.bc_rp_done.into(), 3),
        DeliveryState::Cancelled => (l.bc_rp_cancelled.into(), 0),
        DeliveryState::Expired => (l.bc_rp_expired.into(), 4),
        DeliveryState::CustomerLeft => (l.bc_rp_left.into(), 4),
    }
}

fn seats_word(l: &Lexicon, have: usize, need: usize) -> String {
    l.bc_stop_seats.replacen("{a}", &have.to_string(), 1).replacen("{b}", &need.to_string(), 1)
}

fn stop_word(l: &Lexicon, s: &Stop) -> Option<String> {
    Some(match s {
        Stop::Waits => l.bc_stop_waits.into(),
        Stop::Displaced => l.bc_stop_displaced.into(),
        Stop::Held { until } => fill(l.bc_held_until, &stamp_label(*until)),
        Stop::Paused => l.bc_stop_paused.into(),
        Stop::GenerationOver => l.bc_stop_over.into(),
        Stop::Earlier => l.bc_stop_earlier.into(),
        Stop::Uncertain => l.bc_stop_doubt.into(),
        Stop::Seats { have, need } => seats_word(l, *have, *need),
        Stop::Contradicts => l.bc_stop_contradicts.into(),
        Stop::Ended => return None,
    })
}

fn reply(l: &Lexicon, r: &ReplyView, mail: bool) -> Entry {
    let mut notes = Vec::new();
    if !r.closes.is_empty() {
        notes.push(count(l.bc_closes, r.closes.len()));
    }
    if r.decided {
        notes.extend(r.stop.as_ref().and_then(|s| stop_word(l, s)));
        notes.extend(r.seats.map(|s| seats_word(l, s.have, s.need)));
    }
    for (part, result) in &r.results {
        let (word, reason) = match result {
            PartResult::Accepted { .. } => continue,
            PartResult::Refused { reason } => (l.bc_part_refused, reason),
            PartResult::Uncertain { reason } => (l.bc_part_doubt, reason),
        };
        let line = count(word, usize::try_from(*part).unwrap_or_default() + 1);
        let why = one_line(&reason.0);
        notes.push(if why.is_empty() { line } else { format!("{line}: {why}") });
    }
    let (state, tone) = reply_word(l, r, mail);
    let ours = Owner { store: Book::Bots, id: &r.reply, version: None, ours: true };
    let text = body(r.text.as_ref(), ext_files::rows(l, ours, &r.files));
    let quoted = r.check_id.is_some();
    let check = if quoted { l.bc_quotes.to_string() } else { String::new() };
    Entry {
        id: r.reply.clone(),
        ours: true,
        open: false,
        head: format!("{} · {}", r.by, stamp_label(r.at)),
        state,
        tone,
        notes,
        bodies: vec![Body { word: quoting(r.check_id.as_ref()), check, unseen: quoted, ..text }],
    }
}

/// What else goes to `v` beside reply `but`; empty: nothing. A seat may have
/// voted the same in other words already.
pub(crate) fn others(l: &Lexicon, v: &CustomerView, but: &str) -> String {
    let rest = || v.replies.iter().filter(|r| r.reply != but);
    let is_sent = |r: &&ReplyView| r.decided && r.state == DeliveryState::Done;
    let open = rest().filter(|r| !r.decided && r.card.is_some()).count();
    let way = rest().filter(|r| r.decided && matches!(r.state, DeliveryState::Waiting | DeliveryState::Begun | DeliveryState::Uncertain)).count();
    let mut parts: Vec<String> = [(l.bc_ot_open, open), (l.bc_ot_way, way)].into_iter().filter(|p| p.1 > 0).map(|(t, n)| count(t, n)).collect();
    if let Some(last) = rest().filter(is_sent).map(|r| r.at).max() {
        parts.push(l.bc_ot_sent.replacen("{a}", &rest().filter(is_sent).count().to_string(), 1).replacen("{b}", &stamp_label(last), 1));
    }
    if parts.is_empty() { String::new() } else { fill(l.bc_others, &parts.join(", ")) }
}

/// The messages in the messenger's order, each reply after what was there
/// when it was written. `mail`: a mail server took it, and nobody hears more.
pub(crate) fn conversation(l: &Lexicon, v: &CustomerView, mail: bool) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut replies = v.replies.iter().peekable();
    let answered = |id: &str| v.replies.iter().any(|r| r.decided && r.closes.iter().any(|c| c.event == id));
    for e in &v.events {
        while let Some(r) = replies.next_if(|r| r.at < e.at) {
            out.push(reply(l, r, mail));
        }
        out.push(event(l, v, e, answered(&e.event)));
    }
    out.extend(replies.map(|r| reply(l, r, mail)));
    out
}

/// To which bot the list of a card goes, and who is on it; whether that warns.
pub(crate) fn import_notes(l: &Lexicon, v: Option<&BotsView>, i: &ImportSet) -> (String, bool) {
    let bot = v.iter().flat_map(|v| &v.bots).find(|b| b.bot == i.bot).map_or_else(|| short(&i.bot), crate::bots::whole_name);
    let list = v.iter().flat_map(|v| &v.imports).find(|x| x.import == i.import);
    let (who, warns) = list.map_or_else(|| (l.bo_im_away.to_string(), true), |x| crate::bots::listed(l, x));
    (format!("{}\n{who}", fill(l.bo_im_to, &bot)), warns)
}

/// Writes onto the open cards what their bytes do not say: the people of a
/// list, and what else goes to a reply's customer.
pub(crate) async fn dress(w: &WalletHandle, l: &Lexicon, cards: &mut [ProposalRowData], open: &[ProposalView]) {
    let mut lists = None;
    for p in open {
        let Some(card) = cards.iter_mut().find(|c| u64::try_from(c.id) == Ok(p.id.0)) else { continue };
        let more = match molt_core::consulate::check(&p.payload) {
            Ok(ConsulateOp::ImportSet(i)) => {
                if lists.is_none() {
                    lists = match w.execute(Command::ConsulateBots).await {
                        Ok(Reply::ConsulateBots(v)) => Some(*v),
                        _ => None,
                    };
                }
                import_notes(l, lists.as_ref(), &i)
            }
            Ok(ConsulateOp::Reply(r)) if r.closes.is_empty() => match w.execute(Command::ConsulateCustomer { customer: r.customer }).await {
                Ok(Reply::ConsulateCustomer(v)) => (others(l, &v, &r.version), false),
                _ => continue,
            },
            _ => continue,
        };
        card.notes = [std::mem::take(&mut card.notes), more.0].into_iter().filter(|n| !n.is_empty()).collect::<Vec<_>>().join("\n");
        card.notes_bad |= more.1;
    }
}

impl CustomersUi {
    pub(crate) fn lex(&self) -> Lexicon {
        Lexicon::of(self.lang)
    }

    /// Another republic: nothing of the one before stays.
    pub(crate) fn enter(&mut self, workspace: &str) -> bool {
        if self.workspace == workspace {
            return false;
        }
        *self = Self { workspace: workspace.to_string(), lang: self.lang, asked: self.asked, landed: self.asked, me: self.me.clone(), ..Self::default() };
        true
    }

    /// Takes the answer to question `n`; an older one than the last is late.
    pub(crate) fn land(&mut self, n: u64, q: &Question, selected: &str, v: Views) -> bool {
        if n <= self.landed {
            return false;
        }
        self.landed = n;
        if v.bots.is_some() {
            self.bots = v.bots;
        }
        if *q == self.question {
            self.list_failed = v.list.is_none();
            if v.list.is_some() {
                (self.list, self.synced) = (v.list, v.synced);
            }
        }
        if selected == self.selected && !selected.is_empty() {
            self.one_failed = v.one.is_none();
            match v.one {
                // asked for by the id of a message
                Some(Ok(one)) => {
                    self.selected = one.row.customer.clone();
                    (self.one, self.gone) = (Some(one), false);
                }
                Some(Err(())) => (self.one, self.gone) = (None, true),
                None => {}
            }
            self.keep_ticks();
        }
        true
    }

    /// Another question: its first page, and no rows of the one before.
    pub(crate) fn want(&mut self, q: Question) {
        if q != self.question {
            (self.question, self.page, self.list) = (q, 0, None);
            self.list_failed = false;
        }
    }

    /// Whether that is another one than before.
    pub(crate) fn select(&mut self, id: &str) -> bool {
        if self.selected == id {
            return false;
        }
        self.selected = id.to_string();
        (self.one, self.one_failed, self.gone) = (None, false, false);
        self.ticked.clear();
        true
    }

    /// Only what is open and still has that content can be answered.
    fn keep_ticks(&mut self) {
        let events: Vec<&EventView> = self.one.iter().flat_map(|v| &v.events).filter(|e| e.open).collect();
        self.ticked.retain(|id, digest| events.iter().any(|e| e.event == *id && e.contents.iter().any(|c| c.digest == *digest)));
    }

    /// Of two contents under one id a reply answers one.
    pub(crate) fn tick(&mut self, event: &str, digest: &str) {
        if self.ticked.get(event).is_some_and(|d| d == digest) {
            self.ticked.remove(event);
        } else {
            self.ticked.insert(event.to_string(), digest.to_string());
        }
        self.keep_ticks();
    }

    /// What a dialog opened now is about.
    pub(crate) fn subject(&self, id: &str) -> Option<Subject> {
        let customer = self.one.as_ref()?.row.customer.clone();
        let answers = self.ticked.iter().map(|(event, digest)| Answers { event: event.clone(), digest: Some(digest.clone()) }).collect();
        Some(Subject { customer, answers, id: id.to_string() })
    }

    /// The open votes on this customer, their messages and the replies.
    pub(crate) fn cards(&self) -> Vec<ProposalRowData> {
        let Some(v) = &self.one else { return Vec::new() };
        let theirs = |id: &str| id == v.row.customer || v.events.iter().any(|e| e.event == id);
        let cards = self.pending.iter().filter(|p| theirs(&p.request)).cloned();
        let blocked = if self.synced { "" } else { self.lex().cs_not_synced };
        cards.map(|p| if blocked.is_empty() { p } else { ProposalRowData { blocked: blocked.into(), ..p } }).collect()
    }

    /// Whether a member's word on `id` is still asked for.
    pub(crate) fn asks(&self, id: &str) -> bool {
        let Some(v) = &self.one else { return false };
        let l = self.lex();
        let about = self.about(&l, v);
        let of = |b: &Body| b.word.id == id;
        !id.is_empty() && (about.word.id == id || about.notes.iter().any(|n| n.2.id == id) || self.talk(&l, v).iter().any(|e| e.bodies.iter().any(of)))
    }

    /// The conversation with `v`.
    pub(crate) fn talk(&self, l: &Lexicon, v: &CustomerView) -> Vec<Entry> {
        let mail = self.bots.iter().flat_map(|b| &b.bots).any(|b| b.bot == v.row.bot && b.provider == crate::bots::MAIL);
        conversation(l, v, mail)
    }

    /// This member's own note.
    pub(crate) fn own_note(&self) -> String {
        let notes = self.one.iter().flat_map(|v| &v.notes);
        notes.filter(|n| n.by == self.me).find_map(|n| n.text.clone()).unwrap_or_default()
    }

    pub(crate) fn empty(&self) -> Empty {
        match &self.list {
            None if self.list_failed => Empty::Failed,
            None => Empty::Loading,
            Some(l) if !l.is_empty() => Empty::No,
            Some(_) if self.question != Question::default() => Empty::NoHits,
            Some(_) if !self.synced => Empty::Behind,
            Some(_) => Empty::NoneYet,
        }
    }

    pub(crate) fn bot_name(&self, id: &str) -> String {
        let bot = self.bots.iter().flat_map(|b| &b.bots).find(|b| b.bot == id);
        bot.map_or_else(|| short(id), |b| one_line(&b.name))
    }

    /// Those with open messages first, then whoever wrote last.
    fn sorted(&self) -> Vec<&CustomerItem> {
        let mut all: Vec<&CustomerItem> = self.list.iter().flatten().collect();
        all.sort_by_key(|c| (c.open == 0, Reverse(c.last_at), &c.customer));
        all
    }

    /// The bots to filter by, by their ids; the first entry is all of them.
    pub(crate) fn bot_filter(&self) -> (Vec<String>, Vec<Option<String>>) {
        let known = self.bots.iter().flat_map(|b| &b.bots);
        let all = (self.lex().bc_all_bots.to_string(), None);
        std::iter::once(all).chain(known.map(|b| (one_line(&b.name), Some(b.bot.clone())))).unzip()
    }

    pub(crate) fn pages(&self) -> usize {
        self.list.as_ref().map_or(0, Vec::len).div_ceil(ROWS).max(1)
    }

    /// The list may have got shorter since.
    pub(crate) fn shown_page(&self) -> usize {
        self.page.min(self.pages() - 1)
    }

    /// What stands above the conversation beside the row.
    pub(crate) fn about(&self, l: &Lexicon, v: &CustomerView) -> About {
        let withheld = |text: &Option<String>| text.as_deref().map_or_else(|| l.cs_unseen.to_string(), plain);
        About {
            home: v.row.external.as_ref().and_then(|e| e.home.as_ref()).map(|h| one_line(h)).unwrap_or_default(),
            check: v.row.external.as_ref().map(|_| checked(l, &v.row.checked).0).unwrap_or_default(),
            word: v.row.external.as_ref().map(|_| word(&v.row.checked, "")).unwrap_or_default(),
            notes: v.notes.iter().map(|n| (format!("{} · {}", n.by, stamp_label(n.at)), withheld(&n.text), quoting(n.check_id.as_ref()))).collect(),
        }
    }

    pub(crate) fn rows(&self, now: u64) -> Vec<Row> {
        let l = self.lex();
        self.sorted().into_iter().skip(self.shown_page() * ROWS).take(ROWS).map(|c| self.row(&l, c, now)).collect()
    }

    pub(crate) fn row(&self, l: &Lexicon, c: &CustomerItem, now: u64) -> Row {
        let name = name_of(c);
        let user = c.external.as_ref().and_then(|e| e.username.as_ref()).map(|u| handle(&one_line(u))).or_else(|| c.address.as_deref().map(one_line));
        let under = [user.filter(|u| *u != name), Some(self.bot_name(&c.bot))].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let (state, tone) = state_word(l, c, now);
        Row {
            id: c.customer.clone(),
            name,
            under,
            outside: c.external.is_some(),
            state,
            tone,
            open: if c.open == 0 { String::new() } else { count(l.bc_open_n, usize::try_from(c.open).unwrap_or(usize::MAX)) },
            at: c.last_at.map(stamp_label).unwrap_or_default(),
            unseen: checked(l, &c.checked).1,
        }
    }
}
