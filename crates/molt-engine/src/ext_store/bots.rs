// SPDX-License-Identifier: GPL-3.0-or-later

//! The bots' book (`docs_archive/consulate/bots_and_customers.md`): what may come in of
//! customers, their messages, the replies and their delivery, and when it
//! closes and goes.

//! Everything here follows from the records and the chain alone, never from
//! the order they came in: [`ground`] says which records the chain vouches for
//! now, [`judge`] what they mean, [`sign`] what this seat puts its name to. A
//! record it no longer vouches for is put aside, unseen and unlisted, and
//! counts again once the block is back.

mod admit;
mod deliver;
mod desk;
mod door;
mod files;
mod ground;
mod judge;
mod lists;
pub(crate) use lists::ListRead;
#[cfg(test)]
pub(crate) use lists::LISTS_PARSED;
mod named;
mod place;
mod release;
mod sign;
pub(crate) mod texts;
mod view;
mod waits;

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::bots::{self, BotState, CustomerState};
use molt_core::consulate::bridge::Report;
use molt_core::consulate::Mode;
use molt_core::ext_store::bots::{delivery, majority, place_of, report_name, step_of, BotRecord, ByMachine, Delivery, EventRecord, ReplyText};
use molt_core::ext_store::{sha256_hex, Book, Closed, ClosedKind, Intake, Mark};
use molt_net::ext_frames::Hash;
use serde::{Deserialize, Serialize};

#[cfg(test)]
pub(in crate::ext_store) use self::deliver::seats_stop;
pub(crate) use self::desk::events_of;
pub(crate) use self::door::{Door, OpenEvent};
pub(crate) use self::ground::Ground;
pub(crate) use self::named::Choices;
pub(crate) use self::sign::On;
use self::ground::Facts;
use super::files::Attached;
use super::consulate::{intake_cost, mark_cost, preview};
use super::shelf::{hash_of, json_len, RootEntry, RootLife, Room, Slot, StoreRecord, Tomb, PARTNER};
use super::{ExtRuntime, Open, Rules, Verdict};
use crate::State;

/// Contents kept under one event id: an honest machine makes one.
const CONTENTS_MAX: usize = 4;
/// Reports kept that say another thing of the same step.
const REPORTS_MAX: usize = 4;
/// Redemptions kept under one operation id, by whichever machine.
const REDEMPTIONS_MAX: usize = 4;
/// Undecided replies one seat may have to one customer; twice as many are
/// taken from a peer.
const DRAFTS_PER_SEAT: usize = 8;
/// A time further ahead than this is no clock's fault.
const AHEAD_SECS: u64 = 86_400;

/// What a bridge is told.
type Told<T> = Result<T, molt_core::consulate::door::BridgeRefusal>;

const CLOSED: &str = "closed";

const EVENT_KIND: u8 = 0;
const REPLY_KIND: u8 = 1;
const SECRET_KIND: u8 = 2;
const CONTACT_KIND: u8 = 3;
const NOTE_KIND: u8 = 4;
const HOLD_KIND: u8 = 5;
const REDEMPTION_KIND: u8 = 6;
const INTAKE_KIND: u8 = 7;
const MARK_KIND: u8 = 8;
const REPORT_KIND: u8 = 9;
const LIST_KIND: u8 = 10;
const MEMORY_KIND: u8 = 11;

/// Who pays for what a bridge brings in: no seat has such a name, and the
/// rule between the seats holds between the bots.
fn account_of(bot: &str) -> String {
    format!("{PARTNER}{bot}")
}

impl StoreRecord for BotRecord {
    type Index = ();
    const INERT_LISTED: bool = false;

    fn read(bytes: &[u8]) -> Result<Self, String> {
        Self::from_bytes(bytes)
    }

    fn write(&self) -> Vec<u8> {
        self.to_bytes()
    }

    fn root(&self) -> Hash {
        hash_of(&Self::root(self))
    }

    fn slot(&self) -> Slot {
        match self {
            Self::Event(e) => Slot(EVENT_KIND, e.digest.clone()),
            Self::Reply(r) => Slot(REPLY_KIND, r.by.clone()),
            // the applied bot says which one is right
            Self::Secret(s) => Slot(SECRET_KIND, s.commitment().unwrap_or_default()),
            Self::Contact(_) => Slot(CONTACT_KIND, String::new()),
            Self::Note(n) => Slot(NOTE_KIND, n.by.clone()),
            Self::Hold(h) => Slot(HOLD_KIND, format!("{} {}", h.rev, h.by)),
            // two under one operation id stand beside each other
            Self::Redemption(r) => Slot(REDEMPTION_KIND, format!("{} {}", sha256_hex(&r.said.signed_bytes("")), r.pk)),
            Self::Intake(i) => Slot(INTAKE_KIND, i.via.clone()),
            Self::Mark(m) => Slot(MARK_KIND, m.by.clone()),
            Self::List(l) => Slot(LIST_KIND, format!("{:02} {}", l.part, l.by)),
            Self::Memory(_) => Slot(MEMORY_KIND, String::new()),
            Self::Report(r) => {
                let (step, part) = step_of(&r.said.step);
                Slot(REPORT_KIND, format!("{step} {part:05} {}", report_name(r)))
            }
        }
    }

    fn beats(&self, other: &Self) -> bool {
        Self::beats(self, other)
    }

    fn stub(&self) -> Option<Self> {
        let mut stub = self.clone();
        match &mut stub {
            Self::Event(e) => e.event.said.text = preview(e.event.said.text.take(), None).0,
            Self::Reply(r) => r.text = preview(r.text.take(), None).0,
            Self::List(l) => l.json = preview(Some(l.json.clone()), None).0.unwrap_or_else(|| l.json.clone()),
            Self::Note(n) => n.text = preview(Some(n.text.clone()), None).0.unwrap_or_else(|| n.text.clone()),
            _ => return None,
        }
        Some(stub)
    }

    fn payer(&self) -> Option<&str> {
        match self {
            Self::Event(_) | Self::Contact(_) | Self::Redemption(_) | Self::Report(_) => None,
            Self::Reply(r) => Some(&r.by),
            Self::Secret(s) => Some(&s.by),
            Self::Note(n) => Some(&n.by),
            Self::Hold(h) => Some(&h.by),
            Self::Intake(i) => Some(&i.via),
            Self::Mark(m) => Some(&m.by),
            Self::List(l) => Some(&l.by),
            Self::Memory(m) => Some(&m.by),
        }
    }

    fn account(&self, owner: &str) -> String {
        match self {
            // under a reply the owner is the seat that wrote it
            Self::Report(r) => account_of(&r.said.bot),
            _ => self.payer().unwrap_or(owner).to_string(),
        }
    }

    fn prepaid(&self) -> u64 {
        match self {
            Self::Intake(i) => intake_cost(json_len(&i.via)),
            Self::Mark(m) => mark_cost(json_len(&m.by)),
            _ => 0,
        }
    }

    fn room(&self, _payer: &str) -> Room {
        // without it no seat could tell what it may name
        if matches!(self, Self::Memory(_)) { Room::Free } else { Room::All }
    }

    fn attached<'a>(&'a self, _group: &'a str) -> Option<Attached<'a>> {
        self::files::attached(self)
    }

    fn made_at(&self) -> Option<u64> {
        match self {
            Self::Intake(i) => Some(i.at),
            Self::Reply(r) => Some(r.at),
            _ => None,
        }
    }

    fn is_a_clients(&self) -> bool {
        matches!(self, Self::Event(_) | Self::Intake(_))
    }

    fn opener(&self) -> Option<&str> {
        match self {
            Self::Intake(i) => Some(&i.via),
            Self::Reply(r) => Some(&r.by),
            _ => None,
        }
    }
}

/// A block that ended something: the evidence, not the verdict. It counts
/// while the chain has that block, also once the group has forgotten it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Proof {
    pid: u64,
    /// It ended the customer's generation; else it closed the event or
    /// decided the reply.
    generation: bool,
    /// The reply that closed an event.
    version: Option<String>,
    /// Until when that reply may be begun.
    until: u64,
}

/// What this seat knows of a root beside its records. Only the times and the
/// proofs are its own, all else is read anew from the records and the chain.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Life {
    /// When it came, this seat's clock.
    pub(crate) since: u64,
    /// Whether it was closed when it came; `None`: not judged yet.
    late: Option<bool>,
    pub(crate) closed: Option<Closed>,
    /// The others may count on it.
    told: bool,
    /// The proposal that closed an event or decided a reply.
    decided: Option<u64>,
    /// One of each kind at most.
    proofs: Vec<Proof>,
    /// Since when the chain vouches for nothing in it.
    pub(crate) aside: Option<u64>,
}

#[cfg(test)]
impl Life {
    pub(super) fn longest() -> Self {
        let proof = |generation| Proof { pid: u64::MAX, generation, version: Some("f".repeat(64)), until: u64::MAX };
        Self {
            since: 9_999_999_999,
            late: Some(false),
            closed: Some(Closed { kind: ClosedKind::Withdrawn, at: 9_999_999_999 }),
            told: false,
            decided: Some(u64::MAX),
            proofs: vec![proof(true), proof(false)],
            aside: Some(9_999_999_999),
        }
    }

    pub(super) fn is_sure(&self) -> bool {
        self.closed.is_some() && self.told
    }
}

impl RootLife for Life {
    const LONGEST: u64 = 573;

    /// An event or a draft that waits for the members.
    fn counts(&self) -> bool {
        self.closed.is_none() && self.decided.is_none() && self.aside.is_none()
    }
}

/// What a tombstone was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum End {
    Event(ClosedKind),
    /// Lifted by a report that it had begun, unless `begun` was known.
    Reply {
        kind: ClosedKind,
        begun: bool,
    },
    Redemption,
    /// Lifted when a card or an import names it again.
    List,
    /// Lifted when they come back; `group` names them.
    Customer,
    /// The same of a bot whose end was displaced.
    Bot,
}

pub(crate) type Entry = RootEntry<BotRecord, Life>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Event,
    Reply,
    Customer,
    Bot,
    Redemption,
    List,
    Memory,
}

/// The records of a root the chain vouches for now.
pub(in crate::ext_store) type Fitting<'a> = Vec<&'a BotRecord>;

fn kind_of(recs: &[&BotRecord]) -> Option<Kind> {
    let kind = recs.iter().find_map(|r| match r {
        BotRecord::Event(_) => Some(Kind::Event),
        BotRecord::Reply(_) => Some(Kind::Reply),
        BotRecord::Contact(_) | BotRecord::Note(_) | BotRecord::Hold(_) => Some(Kind::Customer),
        BotRecord::Secret(_) => Some(Kind::Bot),
        BotRecord::Redemption(_) => Some(Kind::Redemption),
        BotRecord::List(_) => Some(Kind::List),
        BotRecord::Memory(_) => Some(Kind::Memory),
        BotRecord::Intake(_) | BotRecord::Report(_) | BotRecord::Mark(_) => None,
    })?;
    // nobody vouches for having received it
    (kind != Kind::Event || intakes(recs).next().is_some()).then_some(kind)
}

/// The contents under an event's id; their texts are cut.
fn contents<'a>(recs: &'a [&'a BotRecord]) -> impl Iterator<Item = &'a EventRecord> {
    recs.iter().filter_map(|r| if let BotRecord::Event(r) = r { Some(r) } else { None })
}

fn drafts<'a>(recs: &'a [&'a BotRecord]) -> impl Iterator<Item = &'a ReplyText> {
    recs.iter().filter_map(|r| if let BotRecord::Reply(r) = r { Some(r) } else { None })
}

fn intakes<'a>(recs: &'a [&'a BotRecord]) -> impl Iterator<Item = &'a Intake> {
    recs.iter().filter_map(|r| if let BotRecord::Intake(i) = r { Some(i) } else { None })
}

fn marks<'a>(recs: &'a [&'a BotRecord]) -> impl Iterator<Item = &'a Mark> {
    recs.iter().filter_map(|r| if let BotRecord::Mark(m) = r { Some(m) } else { None })
}

fn reports<'a>(recs: &'a [&'a BotRecord]) -> impl Iterator<Item = &'a ByMachine<Report>> + Clone {
    recs.iter().filter_map(|r| if let BotRecord::Report(r) = r { Some(r) } else { None })
}

/// What the marks of `seats` name at `place` of their lists, one each.
fn named<'a>(recs: &'a [&'a BotRecord], seats: &'a BTreeSet<String>, place: usize) -> impl Iterator<Item = &'a String> {
    marks(recs).filter(|m| seats.contains(&m.by)).filter_map(move |m| m.released.get(place))
}

pub(in crate::ext_store) fn delivery_of(recs: &[&BotRecord], f: &Facts) -> Delivery {
    let present = reports(recs).next().and_then(|r| f.g.machine(&r.said.bot));
    delivery_by(recs, &f.seats, present)
}

/// The same where `present` runs the bot.
pub(in crate::ext_store) fn delivery_by(recs: &[&BotRecord], seats: &BTreeSet<String>, present: Option<&str>) -> Delivery {
    let most = marks(recs).map(|m| m.released.len()).max().unwrap_or_default();
    let named: Vec<Option<&str>> = (0..most).map(|place| agreed(recs, seats, place).map(String::as_str)).collect();
    delivery(reports(recs), &named, present)
}

/// Whether a majority of `seats` names `r`, a beginning or a result.
fn is_agreed(recs: &[&BotRecord], seats: &BTreeSet<String>, r: &ByMachine<Report>) -> bool {
    let place = match step_of(&r.said.step) {
        (1, _) => 0,
        (2 | 3, part) => place_of(part),
        _ => return false,
    };
    agreed(recs, seats, place).is_some_and(|name| *name == report_name(r))
}

/// The name most of the marks of `seats` have at `place`, and how many.
fn most_named<'a>(recs: &'a [&'a BotRecord], seats: &'a BTreeSet<String>, place: usize) -> Option<(usize, &'a String)> {
    let mut count: BTreeMap<&String, usize> = BTreeMap::new();
    named(recs, seats, place).for_each(|n| *count.entry(n).or_default() += 1);
    count.into_iter().map(|(name, n)| (n, name)).max()
}

/// What a majority of `seats` names at `place`, whether its report is here or
/// not.
fn agreed<'a>(recs: &'a [&'a BotRecord], seats: &'a BTreeSet<String>, place: usize) -> Option<&'a String> {
    most_named(recs, seats, place).filter(|(n, _)| *n >= majority(seats.len())).map(|(_, name)| name)
}

/// The bot, the customer and the generation of an event or a reply.
fn whose<'a>(recs: &'a [&'a BotRecord]) -> Option<(&'a str, &'a str, u32)> {
    let event = contents(recs).next().map(|r| &r.event.said).map(|e| (e.bot.as_str(), e.customer.as_str(), e.gen));
    event.or_else(|| drafts(recs).next().map(|r| (r.bot.as_str(), r.customer.as_str(), r.gen)))
}

/// Taken in or written before the last `off`, or while it held.
fn stopped(mode: &Mode, epoch: u32) -> bool {
    mode.off_rev > 0 && epoch <= mode.off_rev
}

/// Whether an `off` closed it. One seat that took it in after that is enough
/// to keep it open: a wrong word closes nothing.
fn is_off(mode: &Mode, recs: &[&BotRecord]) -> bool {
    let epochs = intakes(recs).map(|i| i.epoch).chain(drafts(recs).map(|r| r.epoch));
    epochs.max().is_some_and(|epoch| stopped(mode, epoch))
}

/// The bots' book.
pub(crate) struct Bots;

impl Rules for Bots {
    const BOOK: Book = Book::Bots;
    /// A secret lets in contacts, a machine's words wait for its bot.
    const OPENS_OTHERS: bool = true;
    const COMPARES_FIRST: bool = true;

    /// Its beginning may be known elsewhere.
    fn may_return(end: &End) -> bool {
        matches!(end, End::Reply { begun: false, .. })
    }

    type Rec = BotRecord;
    type Life = Life;
    type End = End;
    type Facts = Facts;

    fn enabled(st: &State) -> bool {
        st.consulate_enabled() && st.bots_enabled()
    }

    fn runtime(st: &State) -> &ExtRuntime<Self> {
        &st.ext_bots
    }

    fn runtime_mut(st: &mut State) -> &mut ExtRuntime<Self> {
        &mut st.ext_bots
    }

    fn takes_from(st: &State, group: &str) -> bool {
        st.bots_take_files_of(group)
    }

    fn facts(st: &State, o: &mut Open<Self>, now: u64) -> Facts {
        let retention = st.consulate_retention(&mut o.shelf);
        st.bots_facts(retention, st.reply_cards(), now)
    }

    fn judge(st: &State, o: &mut Open<Self>, facts: &Facts, id: &Hash) {
        st.bots_judge(o, facts, id);
    }

    fn place(st: &State, o: &mut Open<Self>, rec: &BotRecord, now: u64, local: bool) -> Verdict {
        st.bots_place(o, rec, now, local).unwrap_or_else(|v| v)
    }

    /// An event that waits for the members.
    fn is_news(o: &Open<Self>, rec: &BotRecord) -> bool {
        (rec.is_a_clients() || matches!(rec, BotRecord::Reply(_))) && o.shelf.root(&StoreRecord::root(rec)).is_none()
    }

    fn begins(st: &State, o: &mut Open<Self>) {
        st.bots_list_begins(o);
    }

    /// Who came back, or never went, is taken in again.
    fn swept(st: &State, o: &mut Open<Self>, now: u64, all: bool) {
        let was = o.met;
        o.met = st.ext_has_met(o);
        o.level = st.ext_is_level(o);
        let fetched = o.note_fetching();
        if o.met && !was || fetched {
            // it may choose now
            o.swept_at = 0;
        }
        st.bots_release_beat(o, now);
        if !all {
            return;
        }
        st.bots_choices_beat(o, now);
        let group = &st.chain.consulate.group;
        let lists = st.lists_named();
        let back = |t: &Tomb<End>| match t.kind {
            End::Customer => bots::customer_of(group, &t.group).is_some_and(|(_, c)| c.state != CustomerState::Ended),
            End::Bot => bots::bot_of(group, &t.group).is_some_and(|b| b.state != BotState::Ended),
            End::List => lists.contains(&t.id),
            End::Event(_) | End::Reply { .. } | End::Redemption => false,
        };
        let lifted: Vec<Hash> = o.shelf.tombs().filter(|t| back(t)).map(|t| hash_of(&t.id)).collect();
        for id in lifted {
            o.shelf.unbury(&id);
        }
        // a vote names it now: there is room
        o.full.retain(|(id, _), _| !lists.contains(&hex::encode(id)));
    }
}
