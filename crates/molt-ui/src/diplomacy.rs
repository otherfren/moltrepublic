// SPDX-License-Identifier: GPL-3.0-or-later
//! Diplomacy on screen (`docs_archive/diplomacy/diplomacy.md`): from the engine's lists to
//! rows, contacts, the DAO key and vote cards. Pure; the window wiring is
//! `actions/diplomacy.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use molt_core::check::{CheckState, Checked};
use molt_core::diplomacy::{
    self as dip, check, contact_of, key_init_of, key_of, message_of, profile_of, separation_of, signing_keys, threshold, CardRelays, Contact, ContactState,
    ContactView, ContactsView, DiplomacyOp, DraftView, Folder, History, KeyReason, KeyRunFailure, KeyRunFault, KeyRunView, KeyShares, KeyTrouble, MessageState,
    MessageView, MessagesView, ModeValue, OutsideText, StateCheck, PAGE_ROWS, WaitReason, WaitView,
};
use molt_core::ext_store::{Book, MemberSecret};
use molt_core::wake::{PartnerNews, WakeAction};
use molt_core::{Command, MoltError, ProposalView, Reply, Surface, SurfaceSnapshot};
use molt_engine::WalletHandle;
use serde_json::Value;

use crate::consulate::{check_text, hides, one_line, plain, short};
use crate::dialog::{Dialogs, Sent};
use crate::ext_files::{self, Owner};
use crate::i18n::Lexicon;
use crate::labels::stamp_label;
use crate::surfaces::{OrgStats, ProposalRowData, SurfaceData};
use crate::{DiplomacyCheck, DiplomacyContactRow, DiplomacyPrint, DiplomacyRelay, DiplomacyRow, DiplomacySeat, DiplomacyStage, DiplomacyStep, DiplomacyTalk, ExtFileRow};

/// How long a message may be under way before its row says since when.
const PATIENCE_SECS: u64 = 86_400;

/// A Diplomacy vote's own part of a card.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CardPart {
    /// This seat's own computation.
    pub(crate) fingerprint: String,
    /// The partner's own words: what it calls itself, or what a reply answers.
    pub(crate) claims: String,
    pub(crate) original: String,
    /// The text up for the vote.
    pub(crate) text: String,
    pub(crate) json: String,
    /// The text or JSON holds characters the card does not show.
    pub(crate) hidden: bool,
    /// So do the partner's words.
    pub(crate) outside_hidden: bool,
    /// Of the name up for the vote.
    pub(crate) check: crate::DiplomacyCheck,
    pub(crate) files: Vec<ExtFileRow>,
}

/// What a message's card shows beside its payload.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Said {
    pub(crate) text: String,
    pub(crate) json: String,
    pub(crate) original: String,
    pub(crate) hidden: bool,
    pub(crate) original_hidden: bool,
    /// Another decided reply to the same message stands.
    pub(crate) other_reply: bool,
    /// Not all of its files are here.
    pub(crate) awaited: bool,
    pub(crate) files: Vec<ExtFileRow>,
}

impl Said {
    /// From the message up for the vote and the one it answers.
    pub(crate) fn of(l: &Lexicon, m: &MessageView, answered: Option<&MessageView>) -> Said {
        let (text, json) = parts(m);
        Said {
            text,
            json,
            original: answered.map(start_of).unwrap_or_default(),
            hidden: hides_any(m),
            original_hidden: answered.is_some_and(hides_any),
            other_reply: m.other_reply,
            awaited: ext_files::awaited(&m.files),
            files: files_of(l, m),
        }
    }
}

/// Reads the address book, and tells when: every one shown is read here,
/// one at a time, so a higher count is a newer one.
pub(crate) async fn read_book<F>(exec: impl Fn(Command) -> F, unread: bool) -> (u64, Option<ContactsView>, Option<BTreeSet<String>>)
where
    F: Future<Output = Result<Reply, MoltError>>,
{
    static READS: tokio::sync::Mutex<u64> = tokio::sync::Mutex::const_new(0);
    let mut reads = READS.lock().await;
    *reads += 1;
    let book = match exec(Command::DiplomacyContacts).await {
        Ok(Reply::DiplomacyContacts(b)) => Some(*b),
        _ => None,
    };
    if !unread {
        return (*reads, book, None);
    }
    let marks = match exec(Command::ReadActions).await {
        Ok(Reply::Actions { actions }) => {
            let id = |a| match a {
                WakeAction::Partner { news: PartnerNews::Message, id, .. } => Some(id),
                _ => None,
            };
            Some(actions.into_iter().filter_map(id).collect())
        }
        _ => None,
    };
    (*reads, book, marks)
}

/// One mirror pass's facts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Facts {
    pub(crate) mode: Option<ModeValue>,
    pub(crate) book: Option<ContactsView>,
    /// When the engine was asked for it.
    pub(crate) read_at: u64,
    /// The decided operations with their proposals.
    pub(crate) group: Vec<(u64, Value)>,
    /// By open vote: the text it is about, where this seat has it.
    pub(crate) said: BTreeMap<u64, Said>,
    /// The operations up for a vote.
    pub(crate) open: Vec<Value>,
    /// How the names among them stand with the check.
    pub(crate) names: Vec<Checked>,
    /// Decided, not final yet: the titles.
    pub(crate) settling: Vec<String>,
}

impl Facts {
    /// The decided operations of a surface read.
    pub(crate) fn group_of(applied: &[Value], ids: &[Option<u64>]) -> Vec<(u64, Value)> {
        applied.iter().enumerate().map(|(i, v)| (ids.get(i).copied().flatten().unwrap_or_default(), v.clone())).collect()
    }

    pub(crate) fn name_of(&self, peer: &str) -> String {
        name_of(&self.group, peer)
    }

    /// The name we voted on, told apart from another partner of that name.
    fn label(&self, c: &ContactView) -> String {
        let name = one_line(&c.name);
        let twin = self.book.iter().flat_map(|b| &b.contacts).any(|o| o.peer != c.peer && one_line(&o.name) == name);
        if twin { format!("{name} {}", short(&c.peer)) } else { name }
    }

    /// [`key_loss`] of the open DAO ("" = it has no key).
    pub(crate) fn loss(&self, lang: i32, rule: (usize, usize)) -> String {
        if signing_keys(&self.group).is_empty() { String::new() } else { key_loss(lang, Some(rule)) }
    }
}

/// What a lost seat costs the DAO key, under this m and n.
pub(crate) fn key_loss(lang: i32, rule: Option<(usize, usize)>) -> String {
    let l = Lexicon::of(lang);
    let all = rule.is_some_and(|(m, n)| usize::from(threshold(u8::try_from(m).unwrap_or(u8::MAX))) >= n);
    if all { format!("{}\n{}", l.dp_loss, l.dp_loss_all) } else { l.dp_loss.to_string() }
}

/// The voters of a restore see what it costs.
pub(crate) fn warn_restore(row: &mut ProposalRowData, p: &ProposalView, loss: &str) {
    let restore = p.surface == Surface::Organization && p.payload.get("op").and_then(Value::as_str) == Some("restore_member");
    if loss.is_empty() || !restore {
        return;
    }
    row.notes = if row.notes.is_empty() { loss.to_string() } else { format!("{loss}\n{}", row.notes) };
    row.notes_bad = true;
}

fn name_of(group: &[(u64, Value)], peer: &str) -> String {
    let Some(name) = contact_of(group, peer).map(|c| one_line(&c.name)) else { return short(peer) };
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let twin = |v: &Value| {
        text(v, "op").as_deref() == Some("contact") && text(v, "peer").as_deref() != Some(peer) && text(v, "name").is_some_and(|n| one_line(&n) == name)
    };
    if group.iter().any(|(_, v)| twin(v)) { format!("{name} {}", short(peer)) } else { name }
}

fn fill(template: &str, value: &str) -> String {
    template.replacen("{}", value, 1)
}

/// `5 MB`, `1.5 MB`, `200 KB`, or the exact bytes.
pub(crate) fn size(bytes: u32) -> String {
    match bytes {
        b if b >= 1_000_000 && b % 1_000_000 == 0 => format!("{} MB", b / 1_000_000),
        b if b >= 1_000_000 && b % 100_000 == 0 => format!("{}.{} MB", b / 1_000_000, b % 1_000_000 / 100_000),
        b if b % 1_000 == 0 => format!("{} KB", b / 1_000),
        b => format!("{b} B"),
    }
}

/// The listed message a vote is about: one still voted on is in no list.
pub(crate) fn root_of(v: &Value) -> Option<String> {
    match check(v).ok()? {
        DiplomacyOp::Cancel(c) => Some(c.id),
        _ => None,
    }
}

/// A Diplomacy vote's title; `None` = not one. Without `group` a partner has
/// only its number.
pub(crate) fn op_title(lang: i32, v: &Value, group: &[(u64, Value)]) -> Option<String> {
    let l = Lexicon::of(lang);
    let with = |template: &str, peer: &str| fill(template, &name_of(group, peer));
    Some(match check(v).ok()? {
        DiplomacyOp::KeyInit(k) => match k.reason {
            KeyReason::First => l.dp_t_key_new,
            KeyReason::Planned => l.dp_t_key_renew,
            KeyReason::Compromise => l.dp_t_key_stolen,
        }
        .to_string(),
        DiplomacyOp::KeySet(k) => fill(l.dp_t_key_set, &k.gen.to_string()),
        DiplomacyOp::Profile(_) => l.dp_profile.to_string(),
        DiplomacyOp::Mode(m) => match m.value {
            ModeValue::On => l.dp_t_on,
            ModeValue::Paused => l.dp_t_paused,
            ModeValue::Off => l.dp_t_off,
        }
        .to_string(),
        DiplomacyOp::Contact(c) => fill(l.dp_t_contact, &one_line(&c.name)),
        DiplomacyOp::Limit(x) => with(l.dp_t_limit, &x.peer),
        DiplomacyOp::Message(m) => with(if m.reply_to.is_some() { l.dp_t_reply } else { l.dp_t_message }, &m.peer),
        DiplomacyOp::Cancel(c) => {
            fill(l.dp_t_cancel, &message_of(group, &c.id).map_or_else(|| short(&c.id), |m| name_of(group, &m.peer)))
        }
        DiplomacyOp::Separate(s) => with(l.dp_t_separate, &s.peer),
        DiplomacyOp::Purge(p) => with(l.dp_t_purge, &p.peer),
    })
}

/// What a card changes, beyond its title, and whether it warns.
pub(crate) fn op_notes(lang: i32, v: &Value, group: &[(u64, Value)]) -> (String, bool) {
    let l = Lexicon::of(lang);
    let plain_note = |t: &str| (t.to_string(), false);
    let warning = |t: &str| (t.to_string(), true);
    match check(v) {
        Ok(DiplomacyOp::KeyInit(k)) if k.reason == KeyReason::Compromise => {
            (format!("{}\n{}", l.dp_key_stolen_body, l.dp_key_open), true)
        }
        Ok(DiplomacyOp::KeyInit(_)) => plain_note(l.dp_key_open),
        Ok(DiplomacyOp::Profile(p)) => (plain(&format!("{}\n{}", p.name, p.desc)).trim_end().to_string(), false),
        Ok(DiplomacyOp::Mode(m)) => match m.value {
            ModeValue::On => plain_note(""),
            ModeValue::Paused => (format!("{}\n{}", l.dp_paused, l.dp_partners_told), false),
            ModeValue::Off => (format!("{}\n{}", l.dp_off_body, l.dp_partners_told), true),
        },
        Ok(DiplomacyOp::Contact(c)) => contact_notes(&l, &c, contact_of(group, &c.peer).as_ref()),
        Ok(DiplomacyOp::Limit(x)) => (format!("{} · {}", size(x.bytes), fill(l.dp_limit_now, &size(x.was))), false),
        Ok(DiplomacyOp::Separate(s)) => {
            let copy = if s.history == History::Keep { l.dp_keep } else { l.dp_delete };
            (format!("{copy}\n{}", l.dp_n_unsent), true)
        }
        Ok(DiplomacyOp::Purge(_)) => warning(l.dp_delete_body),
        _ => plain_note(""),
    }
}

/// What a vote on a contact makes of the one before; all of it for a new key.
fn contact_notes(l: &Lexicon, c: &Contact, was: Option<&Contact>) -> (String, bool) {
    let all = format!("{}: {}", l.dp_relays, c.relays.join(", "));
    let Some(was) = was else { return (plain(&all), false) };
    let new_key = was.pk != c.pk;
    let mut out: Vec<String> = new_key.then(|| l.dp_n_new_key.to_string()).into_iter().collect();
    if was.name != c.name {
        out.push(format!("{}: {} → {}", l.dp_profile_name, plain(&was.name), plain(&c.name)));
    }
    let only = |a: &Contact, b: &Contact| a.relays.iter().filter(|r| !b.relays.contains(r)).cloned().collect::<Vec<_>>();
    out.extend(only(c, was).iter().map(|r| fill(l.dp_n_relay_new, &plain(r))));
    out.extend(only(was, c).iter().map(|r| fill(l.dp_n_relay_gone, &plain(r))));
    if new_key || out.is_empty() {
        out.push(plain(&all));
    }
    (out.join("\n"), new_key)
}

/// Completes the card of an open Diplomacy vote. Without the text there is
/// nothing to agree to, so this seat cannot approve.
pub(crate) fn dress(lang: i32, row: &mut ProposalRowData, p: &ProposalView, f: &Facts) {
    let l = Lexicon::of(lang);
    let Ok(op) = check(&p.payload) else { return };
    if let Some(t) = op_title(lang, &p.payload, &f.group) {
        row.text = t;
    }
    (row.notes, row.notes_bad) = op_notes(lang, &p.payload, &f.group);
    let mut missing = "";
    match op {
        DiplomacyOp::Contact(c) => {
            row.dip.check = check_of_words(&l, &p.precheck);
            row.dip.fingerprint = dip::fingerprint(&c.pk);
            match claims(&l, f, &row.dip.fingerprint) {
                Some((said, odd)) => (row.dip.claims, row.dip.outside_hidden) = (said, odd),
                None => {
                    row.notes = format!("{}\n{}", l.dp_key_unknown, row.notes);
                    row.notes_bad = true;
                }
            }
            let n = other_new(f, &c.peer, &row.dip.fingerprint);
            if n > 0 {
                row.notes = format!("{}\n{}", fill(l.dp_fp_others, &n.to_string()), row.notes).trim_end().to_string();
                row.notes_bad = true;
            }
        }
        DiplomacyOp::Message(m) => match f.said.get(&p.id.0) {
            Some(s) => {
                (row.dip.text, row.dip.json) = (s.text.clone(), s.json.clone());
                (row.dip.hidden, row.dip.outside_hidden) = (s.hidden, s.original_hidden);
                row.dip.files = s.files.clone();
                if s.awaited {
                    missing = l.xf_awaited;
                }
                if s.other_reply {
                    (row.notes, row.notes_bad) = (l.dp_other_reply.to_string(), true);
                }
                row.dip.original = match m.reply_to {
                    Some(_) if s.original.is_empty() => l.dp_original_missing.to_string(),
                    _ => s.original.clone(),
                };
            }
            None => missing = l.dp_text_missing,
        },
        // the engine refuses them in the name
        DiplomacyOp::Profile(p) => row.dip.hidden = hides(&p.desc),
        _ => {}
    }
    if row.blocked.is_empty() {
        row.blocked = missing.to_string();
    }
}

/// Diplomacy's decisions that wait for their block to be final.
pub(crate) fn waiting(all: &[molt_core::EffectWaiting]) -> Vec<u64> {
    use molt_core::GatedEffect as E;
    let ours = all.iter().filter(|w| matches!(w.effect, E::DaoKey | E::DiplomacySend | E::DiplomacyErase));
    ours.filter_map(|w| w.id.parse().ok()).collect()
}

/// Reads what the cards and the address book need beside the surface.
pub(crate) async fn gather(w: &WalletHandle, lang: i32, org: &OrgStats, snap: &SurfaceSnapshot) -> Facts {
    let (read_at, book, _) = read_book(|cmd| w.execute(cmd), false).await;
    let group = Facts::group_of(&snap.applied, &snap.applied_ids);
    let mut said = BTreeMap::new();
    for p in &snap.pending {
        let Ok(DiplomacyOp::Message(m)) = check(&p.payload) else { continue };
        // no text of ours is marked read by this; the partner's stays a preview
        let Ok(Reply::DiplomacyMessage(v)) = w.execute(Command::DiplomacyRead { id: m.id }).await else { continue };
        let answered = match &v.reply_to {
            Some(id) => original(w, &m.peer, id).await,
            None => None,
        };
        said.insert(p.id.0, Said::of(&Lexicon::of(lang), &v, answered.as_ref()));
    }
    let settling = settling(lang, &org.diplomacy_waiting, &group);
    Facts { mode: org.diplomacy_mode, book, read_at, group, said, open: snap.pending.iter().map(|p| p.payload.clone()).collect(), names: snap.pending.iter().map(|p| p.precheck.clone()).collect(), settling }
}

/// The titles of the decisions that are not final.
pub(crate) fn settling(lang: i32, waiting: &[u64], group: &[(u64, Value)]) -> Vec<String> {
    let title = |id| group.iter().find(|(i, _)| i == id).and_then(|(_, v)| op_title(lang, v, group));
    waiting.iter().filter_map(title).collect()
}

async fn original(w: &WalletHandle, peer: &str, id: &str) -> Option<MessageView> {
    let list = Command::DiplomacyList {
        folder: Folder::History,
        peer: Some(peer.to_string()),
        search: String::new(),
        oldest_first: false,
        around: Some(id.to_string()),
        page: 0,
    };
    match w.execute(list).await {
        Ok(Reply::DiplomacyList(v)) => v.rows.into_iter().find(|m| m.id == id),
        _ => None,
    }
}

/// The surface's cards, wherever they stand: complete while open, with the
/// partner's name once decided.
pub(crate) fn dress_tab(lang: i32, tab: &mut SurfaceData, snap: &SurfaceSnapshot, f: &Facts) {
    let by_id = |id: i32, all: &[ProposalView]| all.iter().position(|p| i64::try_from(p.id.0) == Ok(i64::from(id)));
    for row in tab.pending.iter_mut().filter(|r| r.dip_op) {
        if let Some(at) = by_id(row.id, &snap.pending) {
            dress(lang, row, &snap.pending[at], f);
        }
    }
    for (rows, all) in [(&mut tab.declined, &snap.declined), (&mut tab.accepted, &snap.accepted)] {
        for row in rows.iter_mut().filter(|r| r.dip_op) {
            if let Some(t) = by_id(row.id, all).and_then(|at| op_title(lang, &all[at].payload, &f.group)) {
                row.text = t;
            }
        }
    }
}

/// How many new keys the partner told of beside the one voted on.
fn other_new(f: &Facts, peer: &str, voted: &str) -> usize {
    let known = f.book.iter().flat_map(|b| &b.contacts).find(|c| c.peer == peer);
    known.map(|c| &c.new_fingerprints).filter(|n| n.iter().any(|x| x == voted)).map_or(0, |n| n.len() - 1)
}

/// Which of our numbers this partner asks for, and why that one. The older one
/// serves its first vote on us; a connected partner compares the new one.
fn read_out(l: &Lexicon, own: Option<&String>, c: &ContactView) -> Option<(DiplomacyPrint, &'static str)> {
    use ContactState as C;
    let live = match c.state {
        C::Active | C::VerifyAgain => true,
        C::Settling | C::WaitingPartner => false,
        C::Relink | C::EndedByPartner | C::Separated => return None,
    };
    match &c.our_fingerprint {
        Some(old) if !(live && c.knows_old_key) => Some((print(l.dp_fp_old, old), l.dp_fp_older)),
        _ if c.knows_old_key => own.map(|own| (print(l.dp_fp_own, own), l.dp_fp_newer)),
        _ => None,
    }
}

/// What the partner with this fingerprint calls itself, and whether that
/// leaves characters out.
/// `None`: this seat has met nobody with that key.
fn claims(l: &Lexicon, f: &Facts, fingerprint: &str) -> Option<(String, bool)> {
    let book = f.book.as_ref()?;
    let draft = book.drafts.iter().find(|d| d.fingerprint == fingerprint).map(|d| Some(&d.external));
    let known = || {
        let fits = |c: &&ContactView| c.fingerprint == fingerprint || c.new_fingerprints.iter().any(|f| f == fingerprint);
        book.contacts.iter().find(fits).map(|c| c.external.as_ref())
    };
    let o = draft.or_else(known)?;
    Some(o.map(|o| (outside(l.dp_calls, &o.name, &o.desc), hides(&o.name) || hides(&o.desc))).unwrap_or_default())
}

fn outside(template: &str, name: &str, desc: &str) -> String {
    let desc = plain(desc);
    let name = fill(template, &one_line(name));
    if desc.trim().is_empty() { name } else { format!("{name}\n{}", desc.trim()) }
}

/// Who can be reached, for what waits for signers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Seats {
    pub(crate) m: usize,
    /// Every seat, and whether it can be reached now.
    pub(crate) all: Vec<(String, bool)>,
}

impl Seats {
    fn online(&self) -> usize {
        self.all.iter().filter(|(_, on)| *on).count()
    }

    /// Seats online, and how many it takes to sign.
    fn signers(&self) -> (usize, usize) {
        (self.online(), usize::from(threshold(u8::try_from(self.m).unwrap_or(u8::MAX))))
    }

    fn missing(&self) -> String {
        self.all.iter().filter(|(_, on)| !on).map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// A message state's word and tone (0 quiet, 1 waits, 2 running, 3 good, 4 bad).
fn state_word(l: &Lexicon, m: &MessageView, line: Line, seats: &Seats, now: u64) -> (String, i32) {
    match line {
        Line::Dead => return (l.dp_st_relink.to_string(), 4),
        Line::Checking => return (l.dp_c_checking.to_string(), 1),
        Line::Unsure => return (l.dp_c_unsure.to_string(), 1),
        Line::Open => {}
    }
    let (word, tone) = match m.state {
        MessageState::Received => (l.dp_st_received, 0),
        MessageState::Proposed => (l.cs_st_vote, 2),
        MessageState::Settling => (l.dp_st_settling, 2),
        MessageState::Signing => {
            let (on, need) = seats.signers();
            let word = l.dp_st_signing.replace("{a}", &on.to_string()).replace("{b}", &need.to_string());
            return (word, if on < need { 1 } else { 2 });
        }
        MessageState::Sending => match m.unconfirmed_since {
            Some(t) if now.saturating_sub(t) >= PATIENCE_SECS => return (fill(l.dp_st_unconfirmed, &stamp_label(t)), 1),
            _ => (l.dp_st_sending, 2),
        },
        MessageState::Delivered => (l.dp_st_delivered, 3),
        MessageState::Cancelled => (l.dp_st_cancelled, 0),
        MessageState::Held => (l.dp_st_held, 1),
    };
    (word.to_string(), tone)
}

/// Whether one of ours that has not left can leave at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Open,
    /// The partner may have lost our key.
    Checking,
    /// This seat cannot find out by itself.
    Unsure,
    /// It has.
    Dead,
}

/// The one reading of a contact that nothing reaches: certain only once this
/// seat knows what the others do.
fn line_of(c: &ContactView) -> Line {
    match (c.state, c.checked) {
        (ContactState::Relink, StateCheck::Done) => Line::Dead,
        (ContactState::Relink, StateCheck::Running) => Line::Checking,
        (ContactState::Relink | ContactState::WaitingPartner, StateCheck::Unknown) => Line::Unsure,
        _ => Line::Open,
    }
}

/// Both may only be missing the partner's last word while that is asked for.
pub(crate) fn can_end(c: &ContactView) -> bool {
    let asking = matches!(c.state, ContactState::Relink | ContactState::WaitingPartner) && c.checked == StateCheck::Running;
    c.state != ContactState::Separated && !asking
}

pub(crate) fn is_dead(c: &ContactView) -> bool {
    line_of(c) == Line::Dead
}

/// What a dialog on a partner or a draft was opened on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Basis {
    form: i32,
    pub(crate) about: String,
    /// `None`: a draft.
    pub(crate) state: Option<ContactState>,
    pub(crate) checked: StateCheck,
    pub(crate) fingerprint: String,
    pub(crate) new: Vec<String>,
    pub(crate) relays: Vec<String>,
    /// Only where the dialog puts a contact up.
    put_up: Option<PutUp>,
}

/// What a dialog that puts a contact up shows of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct PutUp {
    /// 0 for a draft.
    rev: u32,
    name: String,
    cards: Vec<CardRelays>,
    vote: Option<u64>,
}

pub(crate) const NEW_CONTACT: i32 = 2;
pub(crate) const NEW_KEY: i32 = 3;
pub(crate) const RENAME: i32 = 15;
pub(crate) const RELAYS: i32 = 16;

/// The dialogs whose vote is one on a contact.
pub(crate) fn puts_up(form: i32) -> bool {
    matches!(form, NEW_CONTACT | NEW_KEY | RENAME | RELAYS)
}

impl Basis {
    pub(crate) fn of(book: &ContactsView, about: &str, form: i32) -> Option<Basis> {
        let shown = |p: PutUp| Some(p).filter(|_| puts_up(form));
        if let Some(d) = book.drafts.iter().find(|d| d.draft == about) {
            let (about, fingerprint, relays) = (d.draft.clone(), d.fingerprint.clone(), d.common.clone());
            let card = CardRelays { fingerprint: fingerprint.clone(), common: relays.clone(), others: d.others.clone() };
            let put_up = shown(PutUp { rev: 0, name: String::new(), cards: vec![card], vote: d.vote });
            return Some(Basis { form, about, state: None, checked: StateCheck::Done, fingerprint, new: Vec::new(), relays, put_up });
        }
        let c = book.contacts.iter().find(|c| c.peer == about)?;
        let (about, fingerprint, relays) = (c.peer.clone(), c.fingerprint.clone(), c.relays.clone());
        // neither dialog says anything of the check
        let checked = if matches!(form, RENAME | RELAYS) { StateCheck::Done } else { c.checked };
        let put_up = shown(PutUp { rev: c.rev, name: c.name.clone(), cards: c.cards.clone(), vote: c.vote });
        Some(Basis { form, about, state: Some(c.state), checked, fingerprint, new: c.new_fingerprints.clone(), relays, put_up })
    }

    pub(crate) fn stands(&self, book: &ContactsView) -> bool {
        self.now(book).as_ref() == Some(self)
    }

    /// The same as `book` has it.
    pub(crate) fn now(&self, book: &ContactsView) -> Option<Basis> {
        Basis::of(book, &self.about, self.form)
    }

    /// Nothing but the open vote differs: the dialog names that by itself.
    pub(crate) fn same_but_vote(&self, other: &Basis) -> bool {
        let bare = |b: &Basis| {
            let mut b = b.clone();
            if let Some(p) = &mut b.put_up {
                p.vote = None;
            }
            b
        };
        bare(self) == bare(other)
    }

    /// Which contact its vote is to change.
    pub(crate) fn rev(&self) -> Option<u32> {
        self.put_up.as_ref().map(|p| p.rev)
    }

    /// The contact is still the one voted on last: title and fields hold.
    pub(crate) fn same_contact(&self, other: &Basis) -> bool {
        let of = |b: &Basis| (b.put_up.as_ref().map(|p| (p.rev, p.name.clone())), b.state, b.fingerprint.clone());
        // a draft's are those it could get
        of(self) == of(other) && (self.state.is_none() || self.relays == other.relays)
    }

    pub(crate) fn voted(&self) -> bool {
        self.put_up.as_ref().is_some_and(|p| p.vote.is_some())
    }

    /// The card a vote with this number takes; of several keys the one whose
    /// number was typed.
    fn card(&self, typed: &str) -> Option<&CardRelays> {
        let cards = &self.put_up.as_ref()?.cards;
        let only = || cards.first().filter(|_| cards.len() == 1 && self.new.len() <= 1);
        let named = || cards.iter().find(|c| dip::same_fingerprint(typed, &c.fingerprint));
        if self.form == NEW_KEY { named().or_else(only) } else { only() }
    }
}

/// The steps of one of our messages: none for a partner's or a cancelled one.
fn stages_of(l: &Lexicon, m: &MessageView, line: Line) -> Vec<DiplomacyStage> {
    use MessageState as S;
    let all = [l.dp_sg_vote, l.dp_sg_final, l.dp_sg_signed, l.dp_sg_sent, l.dp_st_delivered];
    let at = match m.state {
        S::Received | S::Cancelled => return Vec::new(),
        S::Proposed => 0,
        S::Settling => 1,
        S::Signing => 2,
        S::Sending => 3,
        S::Delivered => all.len(),
        // whether it was signed before the pause is not said
        S::Held => {
            let row = [(l.dp_sg_vote, 0), (l.dp_sg_final, 0), (l.dp_st_held, 3), (l.dp_st_delivered, 2)];
            return row.map(|(label, state)| DiplomacyStage { label: label.into(), state }).to_vec();
        }
    };
    let now = if line == Line::Dead { 3 } else { 1 };
    let state = |n: usize| match n.cmp(&at) {
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Equal => now,
        std::cmp::Ordering::Greater => 2,
    };
    all.iter().enumerate().map(|(n, label)| DiplomacyStage { label: (*label).into(), state: state(n) }).collect()
}

/// What happens next with it, by itself or not ("" = nothing).
fn next_of(l: &Lexicon, m: &MessageView, line: Line, seats: &Seats) -> &'static str {
    use MessageState as S;
    match m.state {
        _ if line == Line::Unsure => l.dp_c_unsure_why,
        _ if line != Line::Open => "",
        S::Received | S::Proposed | S::Delivered => "",
        S::Settling => l.dp_nx_final,
        S::Signing if seats.signers().0 < seats.signers().1 => l.dp_nx_seats,
        S::Signing => l.dp_nx_sign,
        S::Sending => l.dp_nx_sending,
        S::Held => l.dp_nx_held,
        S::Cancelled => l.dp_nx_cancelled,
    }
}

/// A message's parts as they are signed: ours, or the partner's.
fn raw_parts(m: &MessageView) -> [Option<&str>; 2] {
    let ext = m.external.as_ref();
    let text = m.text.as_ref().or(ext.and_then(|e: &OutsideText| e.text.as_ref()));
    let json = m.json.as_ref().or(ext.and_then(|e| e.json.as_ref()));
    [text, json].map(|t| t.map(|t| t.0.as_str()))
}

/// The parts as the window draws them.
fn parts(m: &MessageView) -> (String, String) {
    let [text, json] = raw_parts(m).map(|t| t.map(plain).unwrap_or_default());
    (text, json)
}

pub(crate) fn files_of(l: &Lexicon, m: &MessageView) -> Vec<ExtFileRow> {
    ext_files::rows(l, Owner { store: Book::Diplomacy, id: &m.id, version: None, ours: m.external.is_none() }, &m.files)
}

fn hides_any(m: &MessageView) -> bool {
    raw_parts(m).into_iter().flatten().any(hides)
}

/// How a partner's text stands with the check; `id`: what a member's word on it
/// is about. `outgoing`: a text of ours, which goes with the one it answers.
fn check_of(l: &Lexicon, c: &Checked, id: &str, outgoing: bool) -> DiplomacyCheck {
    let asks = !outgoing && matches!(c.check, Some(CheckState::Rejected | CheckState::Failed));
    DiplomacyCheck {
        id: [c.check_id.as_deref().unwrap_or(id)].into_iter().chain(c.check_beside.as_deref()).collect::<Vec<_>>().join(" ").into(),
        line: check_text(l, c.check, c.check_stopped, !outgoing).into(),
        unseen: c.check.is_some_and(|c| !c.passes()),
        may_release: asks,
        may_check_again: asks && c.check_again,
    }
}

/// The text a member's word is about, and the one beside it.
pub(crate) fn meant(id: &str) -> (String, Option<String>) {
    let mut ids = id.split(' ').map(str::to_string);
    (ids.next().unwrap_or_default(), ids.next())
}

/// The same of a partner's name and description; nothing is said of them with
/// the check off.
fn check_of_words(l: &Lexicon, c: &Checked) -> DiplomacyCheck {
    let mut row = check_of(l, c, "", false);
    if c.check.is_none() {
        row.line = Default::default();
    }
    row
}

/// The start of a message, one line.
pub(crate) fn start_of(m: &MessageView) -> String {
    let (text, json) = parts(m);
    one_line(if text.is_empty() { &json } else { &text })
}

/// A contact's or draft's line.
pub(crate) fn contact_word(l: &Lexicon, s: ContactState) -> (&'static str, i32) {
    match s {
        ContactState::Settling => (l.dp_st_settling, 2),
        ContactState::WaitingPartner => (l.dp_c_waiting, 2),
        ContactState::Active => (l.dp_c_active, 3),
        ContactState::VerifyAgain => (l.dp_c_verify, 1),
        ContactState::Relink => (l.dp_c_relink_why, 4),
        ContactState::EndedByPartner => (l.dp_c_ended, 1),
        ContactState::Separated => (l.dp_c_separated, 0),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Empty {
    pub(crate) text: String,
    pub(crate) label: String,
    pub(crate) act: String,
    pub(crate) steps: bool,
}

/// A milestone's line and its action, as a label and what `step` takes.
type StepNow = (String, Option<(&'static str, String)>);

/// The chosen partner or draft on screen.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Chosen {
    pub(crate) row: DiplomacyContactRow,
    pub(crate) claims: String,
    pub(crate) claims_hidden: bool,
    pub(crate) prints: Vec<DiplomacyPrint>,
    /// It told of more than one new key.
    pub(crate) many: bool,
    /// The number of ours to read out to it, and the line about that.
    pub(crate) read_out: Option<(DiplomacyPrint, &'static str)>,
    pub(crate) notes: Vec<String>,
    pub(crate) relays: String,
    pub(crate) limit: String,
    pub(crate) limit_notes: Vec<String>,
    pub(crate) no_relay: bool,
    pub(crate) can_write: bool,
    pub(crate) can_verify: bool,
    pub(crate) can_limit: bool,
    pub(crate) can_end: bool,
    /// Several new numbers, and no other is under way.
    pub(crate) unlisted: bool,
    /// Nothing reaches it any more.
    pub(crate) dead: bool,
    pub(crate) can_anew: bool,
    pub(crate) can_purge: bool,
    /// Why its name, and its relays, cannot be put to the vote ("" = they can).
    pub(crate) name_why: &'static str,
    pub(crate) relays_why: &'static str,
    /// A vote on it is open.
    pub(crate) voted: bool,
}

/// The DAO key on screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KeyShown {
    pub(crate) line: String,
    pub(crate) bad: bool,
    pub(crate) running: bool,
    pub(crate) trouble: String,
    /// Why the last attempt failed.
    pub(crate) fault: String,
    /// What is wrong with the current key's shares.
    pub(crate) shares: String,
    /// The reason a new vote on the key would have: none yet, or what the
    /// stuck run was voted for.
    pub(crate) create: Option<KeyReason>,
    pub(crate) can_renew: bool,
}

/// What a page of messages answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) peer: Option<String>,
    pub(crate) search: String,
    pub(crate) oldest_first: bool,
    /// Opens the page with this message; gone once it is here.
    pub(crate) around: Option<String>,
    pub(crate) page: usize,
}

/// One list and where it was left.
#[derive(Default)]
pub(crate) struct Spot {
    pub(crate) query: Query,
    pub(crate) selected: String,
    pub(crate) list: Option<MessagesView>,
    pub(crate) item: Option<MessageView>,
    /// Why the selected message is not shown ("" = it is, or loads).
    pub(crate) trouble: String,
    pub(crate) list_y: f32,
    pub(crate) detail_y: f32,
    /// The last read of the list, and of the message, failed.
    pub(crate) failed: bool,
    pub(crate) item_failed: bool,
    /// A conversation: goes to its end with the next answer.
    pub(crate) to_end: bool,
    /// It was at its end when it was last asked for.
    pub(crate) follow: bool,
    /// Where that put the list.
    pub(crate) end_y: Option<f32>,
    /// Messages there when its end was last on screen.
    pub(crate) known: usize,
    /// More have come since.
    pub(crate) news: bool,
    /// The last question and the page its answer turned it into: a second one
    /// asked before that still counts.
    pub(crate) same: Option<(Query, Query)>,
    /// What stands here has to be read once more.
    pub(crate) again: bool,
}

impl Spot {
    /// Whether `q` still asks for what is to be shown here.
    fn asks(&self, q: &Query) -> bool {
        *q == self.query || self.same.as_ref().is_some_and(|(was, now)| was == q && *now == self.query)
    }

    /// From here on `query` stands for the page it got.
    fn became(&mut self, q: &Query, page: usize) {
        self.query.page = page;
        self.query.around = None;
        self.same = Some((q.clone(), self.query.clone()));
    }

    /// Somebody reads further up by now: the page stays, and nothing follows.
    pub(crate) fn hold(&mut self) {
        if self.follow && !self.to_end {
            self.follow = false;
            // unless the page was turned
            if let Some(page) = self.list.as_ref().map(|v| v.page).filter(|_| self.query.page == usize::MAX) {
                let was = self.query.clone();
                self.became(&was, page);
            }
        }
    }
}

/// An invitation link and the number of the key it was made with.
pub(crate) struct Issued {
    pub(crate) link: MemberSecret,
    pub(crate) print: String,
    /// That was our key while this was here.
    pub(crate) current: bool,
}

/// Text and JSON with the identity of the dialog that wrote them.
pub(crate) type MessageDraft = Sent<(String, String)>;

/// The conversations of one republic, each with its place; a draft belongs to
/// one partner and the message it answers ("" = none).
#[derive(Default)]
pub(crate) struct Talks {
    pub(crate) peer: String,
    pub(crate) spots: BTreeMap<String, Spot>,
    pub(crate) drafts: BTreeMap<(String, String), MessageDraft>,
    /// Links nobody has put away yet; the first one is on screen.
    pub(crate) links: Vec<Issued>,
}

/// The answer to one refresh.
#[derive(Default)]
pub(crate) struct Views {
    pub(crate) list: Option<MessagesView>,
    pub(crate) item: Option<Result<MessageView, MoltError>>,
    pub(crate) unread: Option<BTreeSet<String>>,
    pub(crate) book: Option<ContactsView>,
    /// When the engine was asked for these two.
    pub(crate) read_at: u64,
    pub(crate) failed: bool,
    pub(crate) book_failed: bool,
}

pub(crate) const INBOX: usize = 0;
pub(crate) const OUTBOX: usize = 1;
pub(crate) const HISTORY: usize = 2;
pub(crate) const TALK: usize = 3;

/// The pane's UI-local state between pushes.
#[derive(Default)]
pub(crate) struct DiplomacyUi {
    pub(crate) workspace: String,
    pub(crate) lang: i32,
    pub(crate) facts: Facts,
    pub(crate) seats: Seats,
    /// The open cards of the surface.
    pub(crate) pending: Vec<ProposalRowData>,
    pub(crate) view: String,
    /// A history lies over the view it was opened from.
    pub(crate) in_history: bool,
    pub(crate) spots: [Spot; 3],
    pub(crate) unread: BTreeSet<String>,
    /// When that was read.
    pub(crate) unread_at: u64,
    pub(crate) talks: Talks,
    /// Those of the other republics opened in this run.
    pub(crate) shelved: BTreeMap<String, Talks>,
    pub(crate) book_failed: bool,
    /// The republic the session is in; `None` = it has not said yet.
    pub(crate) session: Option<String>,
    /// The chosen contact's `peer`, or a draft's id.
    pub(crate) chosen: String,
    pub(crate) asked: u64,
    pub(crate) landed: u64,
    /// What the open dialog is about: a partner, a draft or a message.
    pub(crate) about: String,
    pub(crate) basis: Option<Basis>,
    /// The relays the member switched on or off in it.
    pub(crate) relay_picks: BTreeMap<String, bool>,
    /// The partners the writing dialog offers.
    pub(crate) write_to: Vec<String>,
    /// Whose draft the writing dialog holds.
    pub(crate) draft_of: Option<(String, String)>,
    /// It was sent as it stood there: no draft any more.
    pub(crate) consumed: Option<((String, String), (String, String))>,
    pub(crate) dialogs: Dialogs,
    /// By partner: when it was read, and the image if it is one.
    pub(crate) logos: BTreeMap<String, (std::time::Instant, Option<slint::Image>)>,
}

/// How long a partner's logo is not read again.
const LOGO_REST: std::time::Duration = std::time::Duration::from_secs(60);

impl DiplomacyUi {
    /// The partners whose logo is to be read now. One that is gone leaves.
    pub(crate) fn logos_due(&mut self) -> Vec<String> {
        let Some(book) = self.facts.book.as_ref() else { return Vec::new() };
        let there: BTreeSet<&String> = book.contacts.iter().filter(|c| c.logo).map(|c| &c.peer).collect();
        self.logos.retain(|p, _| there.contains(p));
        let now = std::time::Instant::now();
        let due: Vec<String> = there.into_iter().filter(|p| self.logos.get(*p).map_or(true, |(at, _)| at.elapsed() >= LOGO_REST)).cloned().collect();
        for p in &due {
            self.logos.entry(p.clone()).or_insert((now, None)).0 = now;
        }
        due
    }

    /// The logo part of a partner's row.
    fn logo_of(&self, peer: &str) -> DiplomacyContactRow {
        let logo = self.logos.get(peer).and_then(|(_, i)| i.clone());
        DiplomacyContactRow { has_logo: logo.is_some(), logo: logo.unwrap_or_default(), ..DiplomacyContactRow::default() }
    }

    /// Turns the dialog to `peer`: what stands there then, and whether a JSON
    /// document written for nobody yet stayed behind.
    pub(crate) fn readdress(&mut self, peer: &str, typed: (String, String)) -> Option<((String, String), bool)> {
        let was = self.draft_of.clone().filter(|(p, _)| p != peer)?;
        let of = (peer.to_string(), was.1.clone());
        let mut there = self.talks.drafts.get(&of).map(|d| d.draft.clone()).unwrap_or_default();
        let mut apart = false;
        if was.0.is_empty() {
            self.talks.drafts.remove(&was);
            let (text, json) = typed;
            if there.0 != text {
                if !there.0.is_empty() && !text.is_empty() {
                    there.0.push_str("\n\n");
                }
                there.0.push_str(&text);
            }
            if there.1.is_empty() {
                there.1 = json;
            } else if !json.is_empty() && json != there.1 {
                apart = true;
                self.talks.drafts.insert(was, self.dialogs.snapshot((String::new(), json)));
            }
        }
        self.draft_of = Some(of);
        Some((there, apart))
    }

    /// A link of `workspace` is here; `false` = another republic is on screen.
    pub(crate) fn issue(&mut self, workspace: &str, link: MemberSecret, print: String) -> bool {
        let here = self.workspace == workspace;
        let talks = if here { &mut self.talks } else { self.shelved.entry(workspace.to_string()).or_default() };
        talks.links.push(Issued { link, print, current: false });
        self.own_key();
        here
    }

    /// Notes which links were made with the key of now.
    pub(crate) fn own_key(&mut self) {
        let own = self.facts.book.as_ref().and_then(|b| b.own_fingerprint.as_ref());
        for i in &mut self.talks.links {
            i.current |= own == Some(&i.print);
        }
    }

    /// Another key has followed the one `i` was made with.
    pub(crate) fn renewed(&self, i: &Issued) -> bool {
        self.facts.book.as_ref().is_some_and(|b| {
            let other = b.own_fingerprint.as_ref().is_some_and(|own| *own != i.print);
            other && (i.current || b.old_fingerprint.as_ref() == Some(&i.print))
        })
    }

    pub(crate) fn lex(&self) -> Lexicon {
        Lexicon::of(self.lang)
    }

    /// Another republic starts over.
    pub(crate) fn enter(&mut self, workspace: &str) -> bool {
        if self.workspace == workspace {
            return false;
        }
        let mut shelved = std::mem::take(&mut self.shelved);
        shelved.insert(std::mem::take(&mut self.workspace), std::mem::take(&mut self.talks));
        *self = DiplomacyUi {
            workspace: workspace.to_string(),
            talks: shelved.remove(workspace).unwrap_or_default(),
            shelved,
            lang: self.lang,
            asked: self.asked,
            landed: self.asked,
            view: std::mem::take(&mut self.view),
            dialogs: std::mem::take(&mut self.dialogs),
            session: self.session.take(),
            ..DiplomacyUi::default()
        };
        self.dialogs.leave();
        true
    }

    /// What was sent is no draft any more, unless it was changed since.
    pub(crate) fn drop_draft(&mut self, workspace: &str, of: &(String, String), sent: &MessageDraft) -> bool {
        let talks = if self.workspace == workspace { Some(&mut self.talks) } else { self.shelved.get_mut(workspace) };
        if let Some(t) = talks.filter(|t| t.drafts.get(of) == Some(sent)) {
            t.drafts.remove(of);
            // A dialog opened since may still hold the accepted text.
            if self.workspace == workspace && self.draft_of.as_ref() == Some(of) {
                self.consumed = Some((of.clone(), sent.draft.clone()));
            }
            return true;
        }
        false
    }

    /// The list on screen; `None` = the address book.
    pub(crate) fn at(&self) -> Option<usize> {
        match self.view.as_str() {
            _ if self.in_history => Some(HISTORY),
            "inbox" => Some(INBOX),
            "outbox" => Some(OUTBOX),
            "talks" if !self.talks.peer.is_empty() => Some(TALK),
            _ => None,
        }
    }

    pub(crate) fn folder(at: usize) -> Folder {
        match at {
            INBOX => Folder::Inbox,
            OUTBOX => Folder::Outbox,
            _ => Folder::History,
        }
    }

    pub(crate) fn spot(&self) -> Option<&Spot> {
        match self.at()? {
            TALK => self.talks.spots.get(&self.talks.peer),
            at => self.spots.get(at),
        }
    }

    pub(crate) fn spot_mut(&mut self) -> Option<&mut Spot> {
        match self.at()? {
            TALK => self.talks.spots.get_mut(&self.talks.peer),
            at => self.spots.get_mut(at),
        }
    }

    pub(crate) fn synced(&self) -> bool {
        !self.spot().and_then(|s| s.list.as_ref()).is_some_and(|v| !v.synced)
    }

    /// Takes an address book, unless a newer one is here. A failed read keeps
    /// the last one and says so.
    pub(crate) fn take_book(&mut self, read_at: u64, book: Option<ContactsView>) {
        if read_at < self.facts.read_at {
            return;
        }
        self.facts.read_at = read_at;
        self.book_failed = book.is_none();
        if book.is_some() {
            self.facts.book = book;
        }
    }

    /// Takes the answer to refresh `gen`, unless a later one is here; of the list
    /// and of the message what is still asked for. `true` in the second place:
    /// the page came by a message, which has to be brought into view.
    pub(crate) fn land(&mut self, gen: u64, at: Option<usize>, query: &Query, selected: &str, v: Views) -> (bool, bool) {
        if gen <= self.landed || at != self.at() {
            return (false, false);
        }
        self.landed = gen;
        if let Some(unread) = v.unread.filter(|_| v.read_at >= self.unread_at) {
            (self.unread, self.unread_at) = (unread, v.read_at);
        }
        if v.book.is_some() || v.book_failed {
            self.take_book(v.read_at, v.book);
        }
        let l = self.lex();
        let lang = self.lang;
        let Some(s) = self.spot_mut() else { return (true, false) };
        let mut jump = false;
        if s.asks(query) {
            s.failed = v.failed;
            if let Some(list) = v.list {
                jump = s.query.around.is_some();
                if s.follow || list.total < s.known {
                    s.known = list.total;
                }
                (s.to_end, s.news) = (false, list.total > s.known);
                // the end moved on to another page: the one being read is asked for
                let away = query.page == usize::MAX && !s.follow && list.page > s.query.page;
                s.again = away;
                match s.list.as_mut().filter(|_| away) {
                    Some(old) => (old.total, old.pages) = (list.total, list.pages),
                    None => {
                        s.became(query, list.page);
                        s.list = Some(list);
                    }
                }
            }
        }
        if selected == s.selected {
            match v.item {
                Some(Ok(item)) => (s.item, s.trouble, s.item_failed) = (Some(item), String::new(), false),
                // another failure keeps what is on screen
                Some(Err(MoltError::Diplomacy(r))) => {
                    use molt_core::diplomacy::{DiplomacyRefusal as D, VoidReason as V};
                    (s.item, s.item_failed) = (None, false);
                    s.trouble = match r {
                        D::NoContent => l.dp_text_missing.to_string(),
                        D::Void(V::UnknownMessage) => l.dp_gone.to_string(),
                        r => crate::i18n::localize_error(lang, &MoltError::Diplomacy(r)),
                    };
                }
                Some(Err(_)) => s.item_failed = true,
                None => {}
            }
        }
        (true, jump)
    }

    pub(crate) fn row(&self, m: &MessageView, now: u64) -> DiplomacyRow {
        let l = self.lex();
        let (state, tone) = state_word(&l, m, self.line(m), &self.seats, now);
        DiplomacyRow {
            id: m.id.as_str().into(),
            outgoing: m.external.is_none(),
            unread: self.unread.contains(&m.id),
            partner: self.facts.name_of(&m.peer).into(),
            text: start_of(m).into(),
            state: state.into(),
            tone,
            at: stamp_label(m.at).into(),
            check: check_of(&l, &m.precheck, &m.id, m.external.is_none()),
        }
    }

    /// Whether text `id` on screen still asks for a member's word.
    pub(crate) fn undecided(&self, id: &str) -> bool {
        let l = self.lex();
        let item = self.spot().and_then(|s| s.item.as_ref()).map(|m| check_of(&l, &m.precheck, &m.id, m.external.is_none()));
        let voted = self.facts.names.iter().map(|c| check_of_words(&l, c));
        let shown = item.into_iter().chain(self.chosen().map(|c| c.row.check)).chain(voted);
        shown.into_iter().any(|c| c.may_release && c.id == id)
    }

    pub(crate) fn range(&self) -> String {
        let Some(v) = self.spot().and_then(|s| s.list.as_ref()).filter(|v| !v.rows.is_empty()) else { return String::new() };
        let first = v.page * PAGE_ROWS + 1;
        let last = first + v.rows.len() - 1;
        self.lex().cs_range.replace("{a}", &first.to_string()).replace("{b}", &last.to_string()).replace("{n}", &v.total.to_string())
    }

    /// The selected message, as the pane shows it: its own parts.
    pub(crate) fn body(&self) -> (String, String) {
        self.spot().and_then(|s| s.item.as_ref()).map(parts).unwrap_or_default()
    }

    pub(crate) fn files(&self) -> Vec<ExtFileRow> {
        self.spot().and_then(|s| s.item.as_ref()).map(|m| files_of(&self.lex(), m)).unwrap_or_default()
    }

    /// Partners see our logo, once every seat's build can.
    pub(crate) fn shows_logo(&self) -> bool {
        profile_of(&self.facts.group).is_some_and(|p| p.logo)
    }

    /// Why they do not see it yet.
    pub(crate) fn logo_note(&self) -> String {
        let (l, Some(b)) = (self.lex(), self.facts.book.as_ref()) else { return String::new() };
        match &b.logo_waits {
            _ if !self.shows_logo() => String::new(),
            _ if b.logo_unfit => l.xf_logo_unfit.to_string(),
            Some(seats) => fill(l.xf_logo_waits, seats),
            None => String::new(),
        }
    }

    /// The selected message holds characters [`Self::body`] leaves out.
    pub(crate) fn body_hides(&self) -> bool {
        self.spot().and_then(|s| s.item.as_ref()).is_some_and(hides_any)
    }

    /// The dialog writes a reply to a message that has one already.
    pub(crate) fn answers_again(&self) -> bool {
        self.spot().and_then(|s| s.item.as_ref()).is_some_and(|m| m.answered && m.id == self.about)
    }

    fn is_on(&self) -> bool {
        self.facts.mode == Some(ModeValue::On)
    }

    /// From the address book, so that a message and its partner say the same.
    fn line(&self, m: &MessageView) -> Line {
        use MessageState as S;
        if !matches!(m.state, S::Settling | S::Held | S::Signing) {
            return Line::Open;
        }
        let unknown = || if m.waits.iter().any(|w| w.why == WaitReason::Relink) { Line::Checking } else { Line::Open };
        self.contact(&m.peer).map_or_else(unknown, line_of)
    }

    /// The partner the selected message cannot reach any more ("" = it can).
    pub(crate) fn dead_end(&self) -> String {
        let item = self.spot().and_then(|s| s.item.as_ref());
        item.filter(|m| self.line(m) == Line::Dead).map(|m| m.peer.clone()).unwrap_or_default()
    }

    pub(crate) fn contact(&self, peer: &str) -> Option<&ContactView> {
        self.facts.book.as_ref()?.contacts.iter().find(|c| c.peer == peer)
    }

    pub(crate) fn draft(&self, id: &str) -> Option<&DraftView> {
        self.facts.book.as_ref()?.drafts.iter().find(|d| d.draft == id)
    }

    /// Whether a message to this partner can be proposed now.
    pub(crate) fn can_write(&self, peer: &str) -> bool {
        self.is_on() && self.contact(peer).is_some_and(|c| c.state == ContactState::Active)
    }

    pub(crate) fn can_cancel(&self) -> bool {
        use MessageState as S;
        let Some(m) = self.spot().and_then(|s| s.item.as_ref()) else { return false };
        let asked = self.facts.open.iter().any(|v| matches!(check(v), Ok(DiplomacyOp::Cancel(c)) if c.id == m.id));
        !asked && matches!(m.state, S::Settling | S::Signing | S::Sending | S::Held)
    }

    /// The open cards about the selected message.
    pub(crate) fn cards(&self) -> Vec<ProposalRowData> {
        let Some(s) = self.spot().filter(|s| !s.selected.is_empty()) else { return Vec::new() };
        self.pending.iter().filter(|p| p.request == s.selected).cloned().collect()
    }

    /// The partner filter's entries and the current one.
    pub(crate) fn partners(&self) -> (Vec<String>, Vec<String>, usize) {
        let (mut names, mut ids) = (vec![self.lex().dp_all_partners.to_string()], vec![String::new()]);
        for c in self.facts.book.iter().flat_map(|b| &b.contacts) {
            names.push(self.facts.label(c));
            ids.push(c.peer.clone());
        }
        let Some(want) = self.spot().and_then(|s| s.query.peer.as_ref()) else { return (names, ids, 0) };
        let at = ids.iter().position(|p| p == want).unwrap_or_else(|| {
            names.push(self.facts.name_of(want));
            ids.push(want.clone());
            ids.len() - 1
        });
        (names, ids, at)
    }

    /// Partners to decide on first, then the contacts.
    pub(crate) fn contacts(&self) -> Vec<DiplomacyContactRow> {
        let l = self.lex();
        let Some(book) = self.facts.book.as_ref() else { return Vec::new() };
        let drafts = book.drafts.iter().map(|d| draft_row(&l, d));
        drafts.chain(book.contacts.iter().map(|c| self.contact_row(&l, c))).collect()
    }

    fn contact_row(&self, l: &Lexicon, c: &ContactView) -> DiplomacyContactRow {
        let (state, tone) = standing(l, c);
        DiplomacyContactRow { id: c.peer.as_str().into(), draft: false, name: self.facts.label(c).into(), state: state.into(), tone, check: check_of_words(l, &c.precheck), ..self.logo_of(&c.peer) }
    }

    /// The conversations, the last one spoken in first.
    pub(crate) fn talk_rows(&self, now: u64) -> Vec<DiplomacyTalk> {
        let l = self.lex();
        let last = |c: &ContactView| c.talk.as_ref().and_then(|t| t.last.as_ref()).map(|m| (m.at, m.id.clone()));
        let shown = |c: &&ContactView| c.state != ContactState::Separated || last(c).is_some() || c.peer == self.talks.peer;
        let mut all: Vec<&ContactView> = self.facts.book.iter().flat_map(|b| &b.contacts).filter(shown).collect();
        all.sort_by_cached_key(|c| (std::cmp::Reverse(last(c)), one_line(&c.name), c.peer.clone()));
        let row = |c: &ContactView| {
            let talk = c.talk.as_ref();
            let m = talk.and_then(|t| t.last.as_ref());
            let (word, tone) = match m {
                Some(m) if c.state == ContactState::Active => state_word(&l, m, self.line(m), &self.seats, now),
                _ => {
                    let (word, tone) = standing(&l, c);
                    (word.to_string(), tone)
                }
            };
            DiplomacyTalk {
                id: c.peer.as_str().into(),
                name: self.facts.label(c).into(),
                at: m.map(|m| stamp_label(m.at)).unwrap_or_default().into(),
                text: m.map(start_of).unwrap_or_default().into(),
                outside: m.is_some_and(|m| m.external.is_some()),
                unseen: m.is_some_and(|m| m.precheck.check.is_some_and(|c| !c.passes())),
                state: word.into(),
                tone,
                unread: talk.map(|t| t.unread).filter(|n| *n > 0).map(|n| n.to_string()).unwrap_or_default().into(),
                draft: self.talks.drafts.keys().any(|(p, _)| *p == c.peer),
            }
        };
        all.into_iter().map(row).collect()
    }

    /// Why no message to `peer`, or to anybody, can be proposed ("" = it can).
    pub(crate) fn write_why(&self, peer: Option<&str>) -> &'static str {
        let l = self.lex();
        let book = self.facts.book.as_ref();
        match (peer.map(|p| self.contact(p)), book) {
            (_, None) => if self.book_failed { l.cm_failed } else { l.cm_loading },
            _ if self.facts.mode == Some(ModeValue::Paused) => l.dp_paused,
            _ if !self.synced() => l.cm_behind,
            (Some(Some(c)), _) if c.state == ContactState::Active => "",
            (Some(Some(c)), _) => standing(&l, c).0,
            (Some(None), _) => l.dp_no_active,
            (None, Some(b)) => if b.contacts.iter().any(|c| c.state == ContactState::Active) { "" } else { l.dp_no_active },
        }
    }

    /// Why nothing is listed and what leads on, as text, label and what `step`
    /// takes; an unknown list is never called empty.
    pub(crate) fn empty(&self) -> Empty {
        let (l, Some(s)) = (self.lex(), self.spot()) else { return Empty::default() };
        let say = |text: &str, label: &str, act: &str| Empty { text: text.into(), label: label.into(), act: act.into(), steps: false };
        let Some(list) = s.list.as_ref().filter(|v| !(s.failed && v.rows.is_empty())) else {
            return if s.failed { say(l.cm_failed, l.cm_retry, "retry") } else { say(l.cm_loading, "", "") };
        };
        let folder = matches!(self.at(), Some(INBOX | OUTBOX));
        let write = format!("{}…", l.dp_new_message);
        if !list.rows.is_empty() {
            Empty::default()
        } else if !list.synced {
            say(l.cm_behind, "", "")
        } else if !s.query.search.trim().is_empty() || (folder && s.query.peer.is_some()) {
            say(l.cm_no_hits, l.cm_reset, "reset")
        } else if !folder {
            let peer = s.query.peer.as_deref().unwrap_or_default();
            if self.can_write(peer) { say(l.dp_no_talk, &write, &format!("write:{peer}")) } else { say(l.dp_no_talk, "", "") }
        } else if self.facts.book.is_none() {
            // what leads on is in there
            if self.book_failed { say(l.cm_failed, l.cm_retry, "retry") } else { say(l.cm_loading, "", "") }
        } else if !self.steps().is_empty() {
            Empty { steps: true, ..Empty::default() }
        } else if self.write_why(None) == l.dp_no_active {
            say(l.dp_no_active, l.dp_to_book, "book")
        } else if self.at() == Some(OUTBOX) {
            if self.is_on() { say(l.dp_none_sent, &write, "write:") } else { say(l.dp_none_sent, "", "") }
        } else {
            say(l.dp_none_got, "", "")
        }
    }

    /// Whom the writing dialog may go to: the partner it is bound to, or every
    /// one that takes a message. Two or more start with nobody chosen.
    pub(crate) fn recipients(&self, to: Option<&str>) -> (Vec<String>, Vec<String>) {
        let all = self.facts.book.iter().flat_map(|b| &b.contacts).filter(|c| self.can_write(&c.peer));
        let mut out: Vec<_> = all.filter(|c| to.map_or(true, |p| p == c.peer)).map(|c| (c.peer.clone(), self.facts.label(c))).collect();
        if out.len() > 1 {
            out.insert(0, (String::new(), self.lex().dp_pick_partner.to_string()));
        }
        out.into_iter().unzip()
    }

    pub(crate) fn chosen(&self) -> Option<Chosen> {
        let l = self.lex();
        if let Some(d) = self.draft(&self.chosen) {
            return Some(Chosen {
                row: draft_row(&l, d),
                claims: outside(l.dp_calls, &d.external.name, &d.external.desc),
                claims_hidden: hides(&d.external.name) || hides(&d.external.desc),
                prints: vec![print(l.dp_fp, &d.fingerprint)],
                read_out: d.our_fingerprint.as_ref().map(|old| (print(l.dp_fp_old, old), l.dp_fp_older)),
                relays: plain(&d.common.join("\n")),
                no_relay: d.common.is_empty(),
                can_verify: self.is_on() && !d.common.is_empty(),
                voted: d.vote.is_some(),
                ..Chosen::default()
            });
        }
        let c = self.contact(&self.chosen)?;
        let many = c.new_fingerprints.len();
        let voted = if many == 0 { l.dp_fp } else { l.dp_fp_before };
        let mut prints: Vec<_> = Some(&c.fingerprint).filter(|f| !f.is_empty()).map(|f| print(voted, f)).into_iter().collect();
        prints.extend(c.new_fingerprints.iter().enumerate().map(|(n, f)| match many {
            1 => print(l.dp_fp_new, f),
            _ => print(&l.dp_fp_new_of.replace("{a}", &(n + 1).to_string()).replace("{b}", &many.to_string()), f),
        }));
        let live = matches!(c.state, ContactState::Active | ContactState::VerifyAgain);
        let said = match c.mode_said {
            Some(ModeValue::Paused) => Some(l.dp_c_says_paused.to_string()),
            Some(ModeValue::Off) => Some(l.dp_c_says_off.to_string()),
            Some(ModeValue::On) | None => None,
        };
        let mut notes = match line_of(c) {
            Line::Dead => vec![l.dp_c_relink.to_string()],
            Line::Unsure => vec![l.dp_c_unsure_why.to_string()],
            Line::Open | Line::Checking => Vec::new(),
        };
        notes.extend(said);
        let mut limit_notes: Vec<String> = c.limit_ours.iter().map(|b| fill(l.dp_limit_ours, &size(*b))).collect();
        limit_notes.extend(c.limit_theirs.iter().map(|b| {
            l.dp_limit_theirs.replace("{b}", &size(*b)).replace("{a}", &one_line(&c.name))
        }));
        let kept = separation_of(&self.facts.group, &c.peer) == Some(History::Keep);
        let purged = self.facts.group.iter().any(|(_, p)| matches!(check(p), Ok(DiplomacyOp::Purge(x)) if x.peer == c.peer));
        Some(Chosen {
            row: self.contact_row(&l, c),
            claims: c.external.as_ref().map_or_else(String::new, |o| {
                outside(if o.name == c.name { l.dp_calls } else { l.dp_calls_now }, &o.name, &o.desc)
            }),
            claims_hidden: c.external.as_ref().is_some_and(|o| hides(&o.name) || hides(&o.desc)),
            prints,
            many: many > 1,
            read_out: read_out(&l, self.facts.book.as_ref().and_then(|b| b.own_fingerprint.as_ref()), c),
            notes,
            relays: plain(&c.relays.join("\n")),
            limit: c.limit.map(size).unwrap_or_default(),
            limit_notes,
            no_relay: false,
            can_write: self.can_write(&c.peer),
            can_verify: self.is_on() && c.state == ContactState::VerifyAgain,
            can_limit: self.is_on() && live,
            can_end: can_end(c),
            unlisted: many > 1 && c.checked == StateCheck::Done,
            dead: is_dead(c),
            can_anew: c.state == ContactState::Separated && self.is_on() && self.setup().is_empty(),
            can_purge: c.state == ContactState::Separated && kept && !purged,
            name_why: self.edit_why(c, RENAME),
            relays_why: self.edit_why(c, RELAYS),
            voted: c.vote.is_some(),
        })
    }

    /// Why no contact at all can be put to the vote now ("" = it can).
    fn vote_why(&self) -> &'static str {
        let l = self.lex();
        match &self.facts.book {
            None => if self.book_failed { l.cm_failed } else { l.cm_loading },
            Some(_) if !self.is_on() => l.dp_paused,
            Some(b) if b.key.is_none() => l.dp_need_key,
            Some(b) if !b.synced => l.cm_behind,
            Some(_) => "",
        }
    }

    /// Why the engine would refuse another name, or other relays, for `c`
    /// ("" = it would not).
    fn edit_why(&self, c: &ContactView, form: i32) -> &'static str {
        let l = self.lex();
        let card = c.cards.iter().find(|k| k.fingerprint == c.fingerprint);
        match card {
            _ if !self.vote_why().is_empty() => self.vote_why(),
            _ if c.state == ContactState::Separated => l.dp_c_separated,
            // any vote on it would take that key along
            _ if !c.new_fingerprints.is_empty() => l.dp_c_verify,
            None => l.dp_no_card,
            Some(k) if form == RELAYS => if k.common.is_empty() { l.dp_no_relay } else { "" },
            Some(k) => if c.relays.iter().all(|r| k.common.contains(r)) { "" } else { l.dp_relay_stuck },
        }
    }

    /// Whether the dialog that changes `about` can be opened.
    pub(crate) fn can_edit(&self, about: &str, form: i32) -> bool {
        self.contact(about).is_some_and(|c| self.edit_why(c, form).is_empty())
    }

    /// The relays of the open dialog, each with what speaks for or against it.
    pub(crate) fn relay_rows(&self, typed: &str) -> Vec<DiplomacyRelay> {
        let l = self.lex();
        let Some((b, card)) = self.basis.as_ref().filter(|b| b.form != RENAME).and_then(|b| Some((b, b.card(typed)?))) else { return Vec::new() };
        let edits = b.form == RELAYS;
        let used = |r: &String| b.state.is_some() && b.relays.contains(r);
        let row = |r: &String, can: bool, why: &str| DiplomacyRelay {
            url: plain(r).into(),
            note: if used(r) { format!("{} · {why}", l.dp_relay_now) } else { why.to_string() }.into(),
            // a new contact or key starts with all of them
            on: can && self.relay_picks.get(r).copied().unwrap_or(!edits || used(r)),
            can,
        };
        let gone = b.relays.iter().filter(|r| edits && !card.common.contains(r) && !card.others.urls.contains(r));
        let common = card.common.iter().map(|r| row(r, true, l.dp_relay_ours));
        common.chain(card.others.urls.iter().map(|r| row(r, false, l.dp_relay_few))).chain(gone.map(|r| row(r, false, l.dp_relay_gone))).collect()
    }

    /// The ones its vote names.
    pub(crate) fn relays_on(&self, typed: &str) -> Vec<String> {
        self.relay_rows(typed).iter().filter(|r| r.on).map(|r| r.url.to_string()).collect()
    }

    pub(crate) fn pick_relay(&mut self, url: &str, typed: &str) {
        if let Some(r) = self.relay_rows(typed).iter().find(|r| r.can && r.url == url) {
            self.relay_picks.insert(url.to_string(), !r.on);
        }
    }

    /// Why the open dialog's vote on a contact cannot be proposed as it stands
    /// ("" = it can, or a field is empty).
    pub(crate) fn form_block(&self, typed_name: &str, typed: &str) -> &'static str {
        let (l, name) = (self.lex(), typed_name.trim());
        let Some(b) = self.basis.as_ref().filter(|b| b.put_up.is_some()) else { return "" };
        let edit = self.contact(&b.about).filter(|_| matches!(b.form, RENAME | RELAYS));
        let why = edit.map_or_else(|| self.vote_why(), |c| self.edit_why(c, b.form));
        if !why.is_empty() {
            return why;
        }
        if matches!(b.form, NEW_CONTACT | RENAME) && !typed_name.is_empty() && !dip::is_name(name) {
            return l.dp_name_rule;
        }
        if b.form == RENAME {
            return if b.put_up.as_ref().is_some_and(|p| p.name == name) { l.dp_same } else { "" };
        }
        let on = self.relays_on(typed);
        match b.card(typed) {
            None if self.fit(typed).1 => l.dp_no_card,
            None => "",
            Some(_) if on.is_empty() => l.dp_relay_none,
            Some(_) if b.form == RELAYS && on.len() == b.relays.len() && on.iter().all(|r| b.relays.contains(r)) => l.dp_same,
            Some(_) => "",
        }
    }

    /// What is still missing before a partner can be met ("" = nothing).
    pub(crate) fn setup(&self) -> String {
        let l = self.lex();
        let Some(book) = self.facts.book.as_ref() else { return String::new() };
        if book.key.is_none() {
            l.dp_need_key
        } else if profile_of(&self.facts.group).is_none() {
            l.dp_need_profile
        } else if !book.card {
            l.dp_need_card
        } else {
            ""
        }
        .to_string()
    }

    /// The numbers one of which a vote on this partner or draft has to name.
    pub(crate) fn candidates(&self, about: &str) -> Vec<String> {
        match (self.draft(about), self.contact(about)) {
            (Some(d), _) => vec![d.fingerprint.clone()],
            (_, Some(c)) if c.new_fingerprints.is_empty() => vec![c.fingerprint.clone()],
            (_, Some(c)) => c.new_fingerprints.clone(),
            _ => Vec::new(),
        }
    }

    /// What a typed number is, and whether it can be voted on. Nothing is said
    /// of an unfinished one.
    pub(crate) fn fit(&self, typed: &str) -> (String, bool) {
        let l = self.lex();
        let is = |f: &String| dip::same_fingerprint(typed, f);
        let book = self.facts.book.as_ref();
        let ours = book.is_some_and(|b| b.own_fingerprint.iter().chain(&b.old_fingerprint).any(is));
        let ours = ours || self.contact(&self.about).and_then(|c| c.our_fingerprint.as_ref()).is_some_and(is);
        if self.candidates(&self.about).iter().any(is) {
            return (l.dp_fp_fits.to_string(), true);
        }
        let line = if ours {
            l.dp_fp_is_ours
        } else if self.contact(&self.about).is_some_and(|c| is(&c.fingerprint)) {
            l.dp_fp_is_before
        } else if typed.chars().filter(char::is_ascii_digit).count() >= 60 {
            l.dp_fp_wrong
        } else {
            ""
        };
        (line.to_string(), false)
    }

    /// The open vote on such an operation.
    fn votes_on(&self, is: impl Fn(&DiplomacyOp) -> bool) -> bool {
        self.facts.open.iter().any(|v| check(v).is_ok_and(|op| is(&op)))
    }

    /// The milestones to the first partner. Once one was met only what is
    /// missing again.
    pub(crate) fn steps(&self) -> Vec<DiplomacyStep> {
        let Some(book) = self.facts.book.as_ref().filter(|_| self.facts.mode.is_some_and(|m| m != ModeValue::Off)) else { return Vec::new() };
        let l = self.lex();
        let vote = || (l.dp_step_voting.to_string(), Some((l.dp_to_vote, "vote".to_string())));
        let progress = |line: String| (line, Some((l.dp_progress, "dao".to_string())));
        let key = || {
            let k = self.key();
            if self.votes_on(|op| matches!(op, DiplomacyOp::KeyInit(_) | DiplomacyOp::KeySet(_))) {
                vote()
            } else if !k.trouble.is_empty() {
                progress(k.trouble)
            } else if k.create.is_some() && !k.running {
                (String::new(), Some((l.dp_key_create, "form:8".to_string())))
            } else {
                progress(k.line)
            }
        };
        let profile = || match self.votes_on(|op| matches!(op, DiplomacyOp::Profile(_))) {
            true => vote(),
            false => (String::new(), Some((l.dp_profile_set, "form:7".to_string()))),
        };
        let has_profile = profile_of(&self.facts.group).is_some();
        let card = || {
            let (a, b) = self.seats.signers();
            let line = l.dp_step_card_note.replace("{a}", &a.to_string()).replace("{b}", &b.to_string());
            (if book.key.is_some() && has_profile { line } else { String::new() }, None)
        };
        let mut out: Vec<DiplomacyStep> = Vec::new();
        let add = |out: &mut Vec<DiplomacyStep>, title: &str, done: bool, what: &dyn Fn() -> StepNow| {
            let next = !done && out.iter().all(|s| s.state == 0);
            let (note, act) = if done { Default::default() } else { what() };
            let (label, act) = act.unwrap_or_default();
            out.push(DiplomacyStep {
                title: title.into(),
                note: note.into(),
                state: if done { 0 } else if next { 1 } else { 2 },
                label: if act.starts_with("form:") { format!("{label}…") } else { label.to_string() }.into(),
                act: act.into(),
                ..DiplomacyStep::default()
            });
        };
        add(&mut out, l.dp_step_key, book.key.is_some(), &key);
        add(&mut out, l.dp_profile, has_profile, &profile);
        add(&mut out, l.dp_step_card, book.card, &card);
        if book.contacts.iter().any(|c| !matches!(c.state, ContactState::Settling | ContactState::WaitingPartner)) {
            out.retain(|s| s.state == 1);
            return out;
        }
        let ready = out.iter().all(|s| s.state == 0);
        let partner = || self.partner_step(&l, book, ready);
        add(&mut out, l.dp_step_partner, false, &partner);
        if let Some(s) = out.last_mut().filter(|s| s.act == "link") {
            (s.alt_label, s.alt_act) = (l.dp_link_import.into(), "import".into());
        }
        out
    }

    fn partner_step(&self, l: &Lexicon, book: &ContactsView, ready: bool) -> StepNow {
        if self.votes_on(|op| matches!(op, DiplomacyOp::Contact(_))) {
            return (l.dp_step_voting.to_string(), Some((l.dp_to_vote, "vote".to_string())));
        }
        let to = |id: &str| Some((l.dp_show_partner, format!("pick:{id}")));
        if let Some(c) = book.contacts.first() {
            return (format!("{} - {}", one_line(&c.name), standing(l, c).0), to(&c.peer));
        }
        if let Some(d) = book.drafts.first() {
            let line = if d.common.is_empty() { format!("{} - {}", one_line(&d.external.name), l.dp_no_relay) } else { fill(l.dp_step_draft, &one_line(&d.external.name)) };
            return (line, to(&d.draft));
        }
        match (ready, self.is_on()) {
            (false, _) => Default::default(),
            (true, false) => (l.dp_paused.to_string(), None),
            _ => (if book.links == 0 { l.dp_step_link.to_string() } else { self.links() }, Some((l.dp_link_new, "link".to_string()))),
        }
    }

    fn wait_lines(&self, of_key: bool) -> Vec<String> {
        let l = self.lex();
        let all = self.facts.book.iter().flat_map(|b| &b.waits);
        let mut ours: Vec<_> = all.filter(|w| matches!(w.why, WaitReason::KeyFinal | WaitReason::KeyStart) == of_key).collect();
        ours.sort_by_key(|w| urgency(w.why));
        ours.into_iter().filter_map(|w| wait_line(&l, w)).collect()
    }

    /// What this seat waits for, before it signs or at all.
    pub(crate) fn waits(&self) -> Vec<String> {
        self.wait_lines(false)
    }

    /// Why nothing moves here, the most urgent first: what a member can end,
    /// then what only takes time.
    pub(crate) fn hints(&self) -> Vec<String> {
        let l = self.lex();
        let paused = (self.facts.mode == Some(ModeValue::Paused)).then(|| l.dp_paused.to_string());
        let behind = (!self.synced()).then(|| l.cs_unsynced.to_string());
        paused.into_iter().chain(self.waits()).chain(behind).collect()
    }

    /// The steps of the selected message, what comes next, and what it waits
    /// for beyond [`Self::hints`].
    pub(crate) fn progress(&self) -> (Vec<DiplomacyStage>, &'static str, Vec<String>) {
        let Some(m) = self.spot().and_then(|s| s.item.as_ref()) else { return Default::default() };
        let (l, said) = (self.lex(), self.hints());
        let waits = m.waits.iter().filter_map(|w| wait_line(&l, w)).filter(|w| !said.contains(w)).collect();
        (stages_of(&l, m, self.line(m)), next_of(&l, m, self.line(m), &self.seats), waits)
    }

    /// What the next key waits for.
    pub(crate) fn key_waits(&self) -> Vec<String> {
        self.wait_lines(true)
    }

    pub(crate) fn links(&self) -> String {
        let n = self.facts.book.as_ref().map_or(0, |b| b.links);
        if n == 0 { String::new() } else { fill(self.lex().dp_links_open, &n.to_string()) }
    }

    /// The generation and reason of the vote whose key is not there yet.
    fn open_run(&self) -> Option<(u32, KeyReason)> {
        let gen = key_of(&self.facts.group).map_or(0, |k| k.gen);
        key_init_of(&self.facts.group).filter(|(_, k)| k.gen > gen).map(|(_, k)| (k.gen, k.reason))
    }

    /// How far it is; `None` also where this seat has not begun.
    fn key_run(&self) -> Option<&KeyRunView> {
        let (gen, _) = self.open_run()?;
        self.facts.book.as_ref()?.key_run.as_ref().filter(|r| r.gen == gen)
    }

    pub(crate) fn seat_rows(&self) -> Vec<DiplomacySeat> {
        let l = self.lex();
        // between two attempts nobody has taken a step
        let run = self.key_run().filter(|r| !r.joined.is_empty() || !r.attested.is_empty());
        let row = |(name, online): &(String, bool)| {
            let (step, tone) = match run {
                None => ("", if *online { 3 } else { 1 }),
                Some(r) if r.attested.contains(name) => (l.dp_step_attested, 3),
                Some(r) if r.joined.contains(name) => (l.dp_step_joined, 2),
                Some(_) => (l.dp_step_missing, 1),
            };
            DiplomacySeat { name: name.as_str().into(), online: *online, step: step.into(), tone }
        };
        self.seats.all.iter().map(row).collect()
    }

    pub(crate) fn key(&self) -> KeyShown {
        let l = self.lex();
        let Some(book) = self.facts.book.as_ref() else { return KeyShown::default() };
        let group = &self.facts.group;
        let set = key_of(group);
        let gen = set.as_ref().map_or(0, |k| k.gen);
        let run = self.open_run();
        let running = run.is_some();
        let far = self.key_run();
        let stuck = far.is_some_and(|r| r.stuck);
        let ours = |f: &KeyRunFailure| matches!(f.why, KeyRunFault::NoRoom | KeyRunFault::Displaced);
        let same_as_trouble = book.key_trouble.is_some() && far.and_then(|r| r.failed.as_ref()).is_some_and(ours);
        let line_of_run = || {
            // before the first step nobody is late: only who is offline
            let Some(r) = far.filter(|r| !r.joined.is_empty()) else {
                let offline = if far.is_none() { self.seats.missing() } else { String::new() };
                return if offline.is_empty() { l.dp_key_run.to_string() } else { fill(l.dp_key_missing, &offline) };
            };
            let without = |have: &[String]| {
                let names = self.seats.all.iter().map(|(n, _)| n).filter(|n| !have.contains(n));
                names.map(String::as_str).collect::<Vec<_>>().join(", ")
            };
            let (late, unsigned) = (without(&r.joined), without(&r.attested));
            match (late.is_empty(), unsigned.is_empty()) {
                (false, _) => fill(l.dp_key_missing, &late),
                (_, false) => fill(l.dp_key_unsigned, &unsigned),
                _ => l.dp_key_run.to_string(),
            }
        };
        let trouble = match book.key_trouble {
            Some(KeyTrouble::Displaced) => l.dp_key_displaced,
            Some(KeyTrouble::NoRoom) => l.dp_key_no_room,
            None => "",
        };
        let given_up = dip::is_compromised(group);
        let mut line = match (&book.key, &set) {
            _ if stuck => l.dp_key_stuck.to_string(),
            _ if running => line_of_run(),
            (Some(k), _) => l.dp_key_no.replace("{a}", &gen.to_string()).replace("{b}", k.get(..8).unwrap_or(k)),
            (None, Some(_)) => l.dp_key_final.to_string(),
            (None, None) => l.dp_key_none.to_string(),
        };
        if given_up {
            line = format!("{}\n{line}", l.dp_key_given_up);
        }
        let voted = self.facts.open.iter().any(|v| matches!(check(v), Ok(DiplomacyOp::KeyInit(_))));
        let free = !voted && self.facts.mode.is_some_and(|m| m != ModeValue::Off);
        KeyShown {
            line,
            bad: given_up,
            running,
            trouble: trouble.to_string(),
            fault: far.map(|r| fault_line(&l, r)).filter(|_| !same_as_trouble).unwrap_or_default(),
            shares: book.key_shares.map(|s| shares_line(&l, s, self.seats.all.len())).unwrap_or_default(),
            create: match run {
                // where this seat is in the way, or no key fits, a vote ends the same
                Some((_, why)) => (stuck && trouble.is_empty() && !far.is_some_and(too_large)).then_some(why),
                None => set.is_none().then_some(KeyReason::First),
            }
            .filter(|_| free),
            can_renew: set.is_some() && !running && free,
        }
    }

    pub(crate) fn profile(&self) -> (String, String) {
        profile_of(&self.facts.group).map(|p| (one_line(&p.name), plain(&p.desc))).unwrap_or_default()
    }

    /// What [`Self::profile`] shows leaves characters out.
    pub(crate) fn profile_hides(&self) -> bool {
        profile_of(&self.facts.group).is_some_and(|p| hides(&p.desc))
    }
}

fn urgency(why: WaitReason) -> u8 {
    match why {
        WaitReason::Relay => 0,
        WaitReason::Fork => 1,
        WaitReason::Behind => 2,
        WaitReason::Store => 3,
        _ => 4,
    }
}

fn wait_line(l: &Lexicon, w: &WaitView) -> Option<String> {
    let mut line = match w.why {
        WaitReason::Heads => l.dp_w_heads,
        WaitReason::Store => l.dp_w_store,
        WaitReason::Behind => l.dp_w_behind,
        WaitReason::Fork => l.dp_w_fork,
        WaitReason::Relay => l.dp_w_relay,
        WaitReason::KeyFinal => l.dp_w_key_final,
        WaitReason::KeyStart => l.dp_w_key_start,
        // the key's own line names them
        WaitReason::KeySeats | WaitReason::Relink => return None,
    }
    .to_string();
    if !w.seats.is_empty() {
        line = format!("{line} - {}", fill(l.dp_w_seats, &w.seats.join(", ")));
    }
    if let Some(secs) = w.secs {
        line = format!("{line} - {}", fill(l.dp_w_most, &secs.div_ceil(60).max(1).to_string()));
    }
    Some(line)
}

fn too_large(r: &KeyRunView) -> bool {
    r.failed.as_ref().is_some_and(|f| f.why == KeyRunFault::TooLarge)
}

/// The last failure and the seats at fault ("" = none known here).
fn fault_line(l: &Lexicon, r: &KeyRunView) -> String {
    let Some(f) = &r.failed else { return String::new() };
    let why = match f.why {
        KeyRunFault::TwoFirstSteps => l.dp_kf_two_first_steps,
        KeyRunFault::BadFirstStep => l.dp_kf_bad_first_step,
        KeyRunFault::BadShare => l.dp_kf_bad_share,
        KeyRunFault::Disagree => l.dp_kf_disagree,
        KeyRunFault::Void => l.dp_kf_void,
        KeyRunFault::Forgotten => l.dp_kf_forgotten,
        KeyRunFault::NoRandom => l.dp_kf_no_random,
        KeyRunFault::TooLarge => l.dp_kf_too_large,
        KeyRunFault::TooManyRuns => l.dp_kf_too_many_runs,
        KeyRunFault::NoRoom => l.dp_kf_no_room,
        KeyRunFault::Displaced => l.dp_kf_displaced,
    };
    let why = if f.seats.is_empty() { why.to_string() } else { format!("{why} - {}", f.seats.join(", ")) };
    // the failure stays on record while the next attempt runs
    let waits = !r.stuck && r.joined.is_empty();
    fill(if waits { l.dp_key_failed_next } else { l.dp_key_failed }, &why)
}

/// Warns from one share above what signing takes, unless every seat has one.
fn shares_line(l: &Lexicon, s: KeyShares, seats: usize) -> String {
    let mut lines = Vec::new();
    if !s.own {
        lines.push(l.dp_share_none.to_string());
    }
    if s.known < s.needed || (s.known < seats && s.known <= s.needed + 1) {
        let n = |n: usize| n.to_string();
        lines.push(l.dp_share_low.replace("{a}", &n(s.known)).replace("{n}", &n(seats)).replace("{b}", &n(s.needed)));
    }
    lines.join("\n")
}

fn print(label: &str, digits: &str) -> DiplomacyPrint {
    DiplomacyPrint { label: label.into(), digits: digits.into() }
}

fn draft_row(l: &Lexicon, d: &DraftView) -> DiplomacyContactRow {
    DiplomacyContactRow {
        id: d.draft.as_str().into(),
        draft: true,
        name: one_line(&d.external.name).into(),
        state: l.dp_c_new.into(),
        tone: 1,
        check: check_of_words(l, &d.precheck),
        ..DiplomacyContactRow::default()
    }
}

/// The one word for a contact, wherever it stands.
fn standing(l: &Lexicon, c: &ContactView) -> (&'static str, i32) {
    match line_of(c) {
        Line::Checking => (l.dp_c_checking, 2),
        Line::Unsure => (l.dp_c_unsure, 1),
        Line::Open | Line::Dead => contact_word(l, c.state),
    }
}
