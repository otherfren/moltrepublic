// SPDX-License-Identifier: GPL-3.0-or-later

//! Two DAOs get to know each other.

use molt_core::diplomacy::{
    fingerprint, ContactState, ContactsView, DiplomacyRefusal, DraftView, ModeValue, Said, Statement, VoidReason,
    DIPLOMACY_FEATURE,
};
use molt_core::ext_store::{DipRecord, MemberSecret};
use molt_core::vault::SecretBytes;
use molt_core::{Command, GatedEffect, MoltError, Reply};
use molt_daokey::seal;
use serde_json::{json, Value};

use super::book::own;
use super::drive_tests::{found_as, runtime, Desk};
use super::inbox_key::{first_epoch, held, not_after};
use super::post::Parcel;
use crate::chain::membership_tests::heard;
use crate::ext_store::relay_tests::{common, on};
use crate::wallet_run::tests::finalize;
use crate::{State, WalletHandle};

const RELAY: &str = "ws://relay.example";
const DAY: u64 = 86_400;

/// A DAO with a key, a profile, and what its seats sent so far.
pub(super) struct Dao {
    pub(super) d: Desk,
    pub(super) out: Vec<Parcel>,
    /// What went beside the statements.
    pub(super) aside: Vec<Parcel>,
}

impl Dao {
    pub(super) fn new(name: &str) -> Self {
        Self::of(Desk::new(&[DIPLOMACY_FEATURE]), name)
    }

    pub(super) fn of(mut d: Desk, name: &str) -> Self {
        d.all(|st| {
            for seat in st.roster() {
                st.chain.member_relays.insert(seat.to_string(), vec![RELAY.to_string()]);
            }
        });
        let mut dao = Self { d, out: Vec::new(), aside: Vec::new() };
        dao.decide(json!({ "op": "key_init", "gen": 1, "reason": "first" }));
        dao.d.pass(400);
        dao.d.pass(400);
        let (id, record) = dao.d.record();
        dao.d.commit(id, record);
        dao.d.all(finalize);
        dao.decide(json!({ "op": "profile", "rev": 1, "name": name, "desc": "", "logo": false }));
        dao.pass(300);
        dao
    }

    /// Clear of the ids the seats draw, one past the last.
    pub(super) fn next(&self) -> u64 {
        (self.d.b.blocks.last().expect("tip").height + 1) * 1_000_000
    }

    pub(super) fn apply(&mut self, payload: Value) -> u64 {
        let id = self.next();
        self.d.commit(id, payload);
        id
    }

    pub(super) fn decide(&mut self, payload: Value) -> u64 {
        let id = self.apply(payload);
        self.d.all(finalize);
        id
    }

    pub(super) fn mode(&mut self, value: &str) {
        let cur = self.seat().diplomacy_mode();
        let rev = cur.rev + 1;
        let off_rev = if value == "off" { rev } else { cur.off_rev };
        self.decide(json!({ "op": "mode", "rev": rev, "value": value, "off_rev": off_rev }));
    }

    /// Ten seconds at a time.
    pub(super) fn pass(&mut self, secs: u64) {
        self.pass_by(secs, 10, 3);
    }

    pub(super) fn pass_by(&mut self, secs: u64, step: u64, beats: usize) {
        for _ in 0..secs.div_ceil(step) {
            self.d.now += step;
            for _ in 0..beats {
                self.d.beat();
            }
            for (st, _) in &mut self.d.seats {
                self.out.append(st.dip.post.out.as_mut().expect("kept"));
                self.aside.append(&mut st.dip.post.beside.out);
            }
        }
    }

    pub(super) fn seat(&mut self) -> &mut State {
        &mut self.d.seats[0].0
    }

    pub(super) fn view(&mut self) -> ContactsView {
        match self.seat().cmd_diplomacy_contacts().expect("view") {
            Reply::DiplomacyContacts(v) => *v,
            other => panic!("{other:?}"),
        }
    }

    pub(super) fn state(&mut self) -> ContactState {
        self.view().contacts[0].state
    }

    pub(super) fn link(&mut self) -> MemberSecret {
        match self.seat().cmd_diplomacy_link_create().expect("a link") {
            Reply::DiplomacyLink { link } => link,
            other => panic!("{other:?}"),
        }
    }

    pub(super) fn import(&mut self, link: &MemberSecret) -> DraftView {
        match self.seat().cmd_diplomacy_link_import(link).expect("a draft") {
            Reply::DiplomacyDraft(d) => *d,
            other => panic!("{other:?}"),
        }
    }

    /// Puts the draft up; the block is this DAO's vote.
    pub(super) fn propose(&mut self, draft: &DraftView) -> Value {
        self.seat().cmd_diplomacy_contact_propose(&draft.draft, &draft.fingerprint, Some(draft.external.name.clone()), Vec::new(), None).expect("put up");
        let of = |st: &State| st.proposals.iter().filter(|(_, p)| p.payload["op"] == "contact").max_by_key(|(id, _)| **id).map(|(_, p)| p.payload.clone());
        of(self.seat()).expect("put up")
    }

    /// Hands what went beside the statements of `from` to both listening seats.
    pub(super) fn hear_aside(&mut self, from: &mut Dao) -> usize {
        let parcels = std::mem::take(&mut from.aside);
        for p in &parcels {
            self.take_aside(p);
        }
        self.pass(30);
        parcels.len()
    }

    pub(super) fn take_aside(&mut self, p: &Parcel) {
        for (st, _) in &mut self.d.seats {
            let (now, o) = (st.presence_now(), st.dip.ext.open.as_ref().expect("open"));
            let at = st.dip_mailboxes(o, now).into_iter().find(|(_, at)| at.nonce == p.nonce);
            let Some((mailbox, _)) = at.filter(|(m, at)| st.dip_listens(m, &at.relays, now)) else { continue };
            for e in &p.envelopes {
                st.cmd_net_dip_mail(&mailbox, &SecretBytes(e.to_vec()), None).expect("taken");
            }
        }
    }

    /// Hands every envelope of `from` to a seat that listens at its mailbox.
    pub(super) fn hear(&mut self, from: &mut Dao) -> usize {
        let parcels = std::mem::take(&mut from.out);
        for p in &parcels {
            let st = self.seat();
            let Some(mailbox) = st.dip_mailbox_of(&p.nonce) else { continue };
            for e in &p.envelopes {
                st.cmd_net_dip_mail(&mailbox, &SecretBytes(e.to_vec()), None).expect("stored");
            }
        }
        self.pass(30);
        parcels.len()
    }
}

pub(super) fn refusal(r: Result<Reply, MoltError>) -> DiplomacyRefusal {
    match r {
        Err(MoltError::Diplomacy(r)) => r,
        other => panic!("{other:?}"),
    }
}

pub(super) fn said(parcel: &Parcel) -> Vec<Statement> {
    let read = |e: &molt_daokey::SecretBytes| Statement::from_bytes(&seal::Envelope::decode(e).expect("envelope").statement).expect("statement");
    parcel.envelopes.iter().map(read).collect()
}

/// `b` takes `a`'s link and both decide.
pub(super) fn connected() -> (Dao, Dao) {
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    connect(&mut a, &mut b);
    (a, b)
}

pub(super) fn connect(a: &mut Dao, b: &mut Dao) {
    let link = a.link();
    let draft = b.import(&link);
    let vote = b.propose(&draft);
    b.decide(vote);
    b.pass(120);
    a.hear(b);
    let draft = a.view().drafts.remove(0);
    let vote = a.propose(&draft);
    a.decide(vote);
    a.pass(120);
    b.hear(a);
    b.pass(120);
    a.hear(b);
}

#[test]
fn nothing_is_sent_before_both_decided() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let link = a.link();
    let draft = b.import(&link);
    assert_eq!((draft.external.name.as_str(), draft.imported, draft.common.as_slice()), ("Ada", true, [RELAY.to_string()].as_slice()));
    let vote = b.propose(&draft);
    b.pass(700);
    assert!(b.out.is_empty(), "a link and an open vote send nothing");

    let id = b.apply(vote);
    b.pass(300);
    assert!(b.out.is_empty(), "not final");
    let waits = b.seat().effects_waiting();
    assert!(waits.iter().any(|w| w.effect == GatedEffect::DiplomacySend && w.id == id.to_string()), "{waits:?}");
    // no operator hastens it
    assert!(matches!(b.seat().cmd_release_effects(), Ok(Reply::Released { count: 0 })));
    b.pass(100);
    assert!(b.out.is_empty(), "released");
    b.pass(600);
    assert!(!b.out.is_empty(), "it stood for ten minutes");
    assert!(b.out.iter().all(|p| matches!(said(p)[1].said(), Said::Confirm { peer_nonce: None, .. })));

    // the inviting DAO has heard of it and says nothing
    a.hear(&mut b);
    a.pass(700);
    assert!(a.out.is_empty() && a.view().contacts.is_empty());
    let draft = a.view().drafts.remove(0);
    assert_eq!((draft.external.name.as_str(), draft.imported), ("Ben", false));
    let vote = a.propose(&draft);
    a.decide(vote);
    a.pass(120);
    assert_eq!(a.state(), ContactState::WaitingPartner);
    assert_eq!(b.state(), ContactState::WaitingPartner);
    assert!(b.hear(&mut a) > 0);
    assert_eq!(b.state(), ContactState::Active);
    b.pass(120);
    assert!(a.hear(&mut b) > 0);
    assert_eq!(a.state(), ContactState::Active);
    let (x, y) = (a.view().contacts.remove(0), b.view().contacts.remove(0));
    let own = [&mut a, &mut b].map(|d| d.view().own_fingerprint.expect("a key"));
    assert_eq!([y.fingerprint, x.fingerprint], own, "each shows what the other reads out");
    assert_eq!((x.name.as_str(), y.name.as_str()), ("Ben", "Ada"));
    // the link is used up on both sides, also on the other seats
    a.pass(120);
    assert_eq!(a.view().links, 0);
    for d in [&mut a, &mut b] {
        for (st, _) in &mut d.d.seats {
            assert!(matches!(st.cmd_diplomacy_contacts().expect("view"), Reply::DiplomacyContacts(v) if v.contacts[0].state == ContactState::Active));
        }
    }
}

/// Ten minutes that passed, not ten minutes by a clock somebody set, and in
/// the block that carries this vote: its number alone may be another's.
#[test]
fn a_decision_waits_for_its_own_block_and_time_that_passed() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    let id = b.apply(vote);
    b.pass(60);
    let running = b.d.now;
    b.d.now += DAY;
    b.d.all(|st| st.ext.mono = Some(running));
    b.pass(700);
    assert!(b.out.is_empty(), "a clock that was set");
    let now = b.d.now;
    b.d.all(|st| st.ext.mono = None);
    b.d.now = now;
    b.pass(10);
    b.pass(600);
    assert_eq!(b.seat().dip_gate(id), super::contact::Gate::Due);
    let st = b.seat();
    st.chain.blocks.last_mut().expect("tip").prev = "00".repeat(32);
    st.chain.head.as_mut().expect("head").hash = "00".repeat(32);
    assert!(matches!(st.dip_gate(id), super::contact::Gate::Wait(_)), "another block under that number");
}

#[test]
fn an_old_confirm_activates_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    let mut contact = a.seat().dip_contacts()[0].1.clone();
    let peer = contact.peer.clone();
    b.pass(6 * 3_600 + 6_000);
    let old: Vec<Vec<u8>> = b.out.iter().flat_map(|p| p.envelopes.iter().map(|e| e.to_vec())).collect();
    assert!(!old.is_empty());
    a.decide(json!({ "op": "separate", "peer": peer, "history": "delete" }));
    (contact.peer, contact.nonce, contact.rev) = ("ab".repeat(8), "cd".repeat(32), 1);
    let mut again = serde_json::to_value(&contact).expect("json");
    again["op"] = json!("contact");
    a.decide(again);
    a.pass(120);
    for e in old {
        a.seat().cmd_net_dip_mail(&"ab".repeat(8), &SecretBytes(e), None).expect("ack");
    }
    a.pass(60);
    let v = a.view();
    let of = |s| v.contacts.iter().filter(|c| c.state == s).count();
    assert_eq!((of(ContactState::Separated), of(ContactState::WaitingPartner), of(ContactState::Active)), (1, 1, 0));
}

/// What an old confirm says stays old, however late it comes and whichever
/// seat hands it on.
#[test]
fn an_older_confirm_that_comes_last_changes_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    let confirm = |d: &Dao, i: usize| {
        let o = d.d.seats[i].0.dip.ext.open.as_ref().expect("open");
        let pk = d.d.seats[i].0.dip_contacts()[0].1.pk.clone();
        let all: Vec<Statement> = o.shelf.index().confirms_of(&pk).filter_map(|r| o.shelf.index().inbound(r)).map(|t| t.said.clone()).collect();
        assert_eq!(all.len(), 1, "the newest alone is kept");
        all[0].clone()
    };
    let old = confirm(&a, 0);
    let st = b.seat();
    let mine = st.dip.ext.open.as_ref().expect("open").shelf.index().own_said(&old.digest()).copied();
    let envelope = |st: &State, root: Option<molt_net::ext_frames::Hash>| {
        let o = st.dip.ext.open.as_ref().expect("open");
        let s = own(o.shelf.root(&root.expect("ours")).expect("held")).expect("a statement");
        let mut signature = [0; 64];
        hex::decode_to_slice(&s.sig, &mut signature).expect("hex");
        let e = seal::Envelope { statement: hex::decode(&s.stmt).expect("hex"), signature, text: Vec::new(), json: Vec::new(), second: None };
        e.encode().expect("fits").to_vec()
    };
    let old_mail = envelope(st, mine);
    b.decide(json!({ "op": "profile", "rev": 2, "name": "Ben II", "desc": "", "logo": false }));
    b.pass(900);
    a.hear(&mut b);
    let new = confirm(&a, 0);
    assert!(super::contact::rev_of(&new) > super::contact::rev_of(&old), "{new:?}");
    a.pass(DAY);
    let peer = a.view().contacts[0].peer.clone();
    for i in [0, 1] {
        a.d.seats[i].0.cmd_net_dip_mail(&peer, &SecretBytes(old_mail.clone()), None).expect("ack");
        a.pass(60);
    }
    for i in 0..3 {
        assert_eq!(confirm(&a, i), new, "seat {i}");
    }
    assert_eq!(a.state(), ContactState::Active);
}

/// A secret far up in its period would leave no number for the next one.
#[test]
fn an_epoch_follows_the_last_one() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let first = first_epoch(a.d.now);
    let far = |st: &State, epoch: u32| {
        let mut k = held(st.dip.ext.open.as_ref().expect("open"))[0].clone();
        (k.epoch, k.by) = (epoch, st.member());
        k.sig = molt_storage::identity_sign(st.identity_sk.as_ref().expect("key"), &k.signed_bytes(&st.republic_id()));
        DipRecord::InboxKey(k)
    };
    let rec = far(&a.d.seats[1].0, first + 4_000);
    assert!(a.seat().ext_put::<super::Diplomacy>(vec![rec]).is_err());
    let rec = far(&a.d.seats[1].0, first + 1);
    a.seat().ext_put::<super::Diplomacy>(vec![rec]).expect("the next one");
}

/// Relays come and go; each card is a confirm to every partner.
#[test]
fn relays_alone_make_one_card_a_day() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let rev = |a: &mut Dao| {
        let now = a.d.now;
        let st = a.seat();
        st.dip_own_card(st.dip.ext.open.as_ref().expect("open"), now).expect("a card").card
    };
    let first = rev(&mut a);
    a.d.all(|st| {
        for seat in super::drive_tests::ABC {
            st.chain.member_relays.insert(seat.to_string(), vec![RELAY.to_string(), "ws://second.example".to_string()]);
        }
    });
    a.pass(3 * 3_600);
    assert_eq!(rev(&mut a), first, "not for the relays alone");
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada II", "desc": "", "logo": false }));
    a.pass(900);
    let second = rev(&mut a);
    assert_eq!((second.name.as_str(), second.relays.len()), ("Ada II", 2), "a new name takes them along");
    a.d.all(|st| {
        for seat in super::drive_tests::ABC {
            st.chain.member_relays.insert(seat.to_string(), vec![RELAY.to_string()]);
        }
    });
    a.pass_by(DAY + 1_200, 20, 1);
    assert_eq!(rev(&mut a).relays.len(), 1, "after a day");
}

/// What the partner's card offers, what of it can be voted on, and the vote
/// under way: all a member needs to change a contact.
#[test]
fn a_contact_shows_what_a_vote_can_change() {
    const SECOND: &str = "ws://second.example";
    let rt = runtime();
    let _guard = rt.enter();
    let reach = |d: &mut Dao, relays: &[&str]| {
        let relays: Vec<String> = relays.iter().map(|r| r.to_string()).collect();
        d.d.all(|st| {
            for seat in super::drive_tests::ABC {
                st.chain.member_relays.insert(seat.to_string(), relays.clone());
            }
        });
    };
    let as_window = |d: &mut Dao| {
        d.seat().caller = crate::Caller::Window;
        let v = d.view();
        d.seat().caller = crate::Caller::Seat;
        v
    };
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    reach(&mut a, &[RELAY, SECOND]);
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "we trade", "logo": false }));
    a.pass(900);
    let draft = b.import(&a.link());
    assert_eq!((draft.common.as_slice(), draft.others.count, draft.others.urls.len()), ([RELAY.to_string()].as_slice(), 1, 0), "no agent reads the partner's own text");
    let shown = as_window(&mut b);
    assert!(shown.synced);
    assert_eq!((shown.drafts[0].others.urls.as_slice(), shown.drafts[0].vote), ([SECOND.to_string()].as_slice(), None));
    let vote = b.propose(&draft);
    let open = b.seat().proposals.iter().find(|(_, p)| p.payload == vote).map(|(id, _)| *id);
    assert!(open.is_some() && b.view().drafts[0].vote == open);
    b.decide(vote);

    let c = b.view().contacts.remove(0);
    assert_eq!((c.vote, c.cards.len(), c.cards[0].others.count, c.cards[0].others.urls.len()), (None, 1, 1, 0));
    assert_eq!((&c.cards[0].fingerprint, &c.cards[0].common), (&c.fingerprint, &c.relays));
    assert_eq!(as_window(&mut b).contacts[0].cards[0].others.urls, [SECOND]);
    let put = |b: &mut Dao, name: Option<&str>, relays: &[&str]| {
        let relays = relays.iter().map(|r| r.to_string()).collect();
        b.seat().cmd_diplomacy_contact_propose(&c.peer, &c.fingerprint, name.map(str::to_string), relays, None)
    };
    assert_eq!(refusal(put(&mut b, None, &[SECOND])), DiplomacyRefusal::NoCommonRelay);

    // its name alone, then its relays alone; a second open vote is no error
    reach(&mut b, &[RELAY, SECOND]);
    assert_eq!(b.view().contacts[0].cards[0].common, [RELAY, SECOND]);
    put(&mut b, Some("Tower"), &[RELAY]).expect("put up");
    let first = b.view().contacts[0].vote.expect("open");
    put(&mut b, None, &[SECOND]).expect("put up");
    assert_eq!(b.view().contacts[0].vote, Some(first));
    let renamed = b.seat().proposals[&first].payload.clone();
    b.decide(renamed);
    let now = b.view().contacts.remove(0);
    assert_eq!((now.name.as_str(), now.relays.as_slice(), now.vote), ("Tower", [RELAY.to_string()].as_slice(), None), "the other one is void");
    put(&mut b, None, &[SECOND]).expect("put up");
    let id = b.view().contacts[0].vote.expect("open");
    let moved = b.seat().proposals[&id].payload.clone();
    b.decide(moved);
    let now = b.view().contacts.remove(0);
    assert_eq!((now.name.as_str(), now.relays.as_slice()), ("Tower", [SECOND.to_string()].as_slice()));
}

/// A proposal rests on the contact its proposer saw: a new name brings no
/// older relays back, and the order of the relays is no change.
#[test]
fn a_contact_is_changed_only_as_the_proposer_saw_it() {
    const SECOND: &str = "ws://second.example";
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    for d in [&mut a, &mut b] {
        d.d.all(|st| {
            for seat in super::drive_tests::ABC {
                st.chain.member_relays.insert(seat.to_string(), vec![RELAY.to_string(), SECOND.to_string()]);
            }
        });
    }
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "we trade", "logo": false }));
    a.pass(900);
    let draft = b.import(&a.link());
    let first = |b: &mut Dao, rev| b.seat().cmd_diplomacy_contact_propose(&draft.draft, &draft.fingerprint, Some("Ada".into()), Vec::new(), rev);
    assert_eq!(refusal(first(&mut b, Some(1))), DiplomacyRefusal::Changed, "a draft is no contact yet");
    first(&mut b, Some(0)).expect("put up");
    let made = b.seat().proposals.values().find(|p| p.payload["op"] == "contact").expect("open").payload.clone();
    b.decide(made);

    let seen = b.view().contacts.remove(0);
    assert_eq!((seen.rev, seen.relays.len()), (1, 2));
    let put = |b: &mut Dao, name: Option<&str>, relays: Vec<String>, rev| {
        b.seat().cmd_diplomacy_contact_propose(&seen.peer, &seen.fingerprint, name.map(str::to_string), relays, rev)
    };
    let turned: Vec<String> = seen.relays.iter().rev().cloned().collect();
    assert_eq!(refusal(put(&mut b, None, turned, Some(1))), DiplomacyRefusal::NoChange);
    put(&mut b, None, vec![SECOND.into()], Some(1)).expect("put up");
    let id = b.view().contacts[0].vote.expect("open");
    let moved = b.seat().proposals[&id].payload.clone();
    b.decide(moved);
    assert_eq!(b.view().contacts[0].rev, 2);
    let open = b.seat().proposals.len();
    assert_eq!(refusal(put(&mut b, Some("Tower"), seen.relays.clone(), Some(1))), DiplomacyRefusal::Changed);
    assert_eq!(b.seat().proposals.len(), open);
    put(&mut b, Some("Tower"), vec![SECOND.into()], Some(2)).expect("put up");
}

/// The card changes only once the chain is what the others have.
#[test]
fn nothing_is_signed_beside_a_longer_chain() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let name = |a: &mut Dao| {
        let now = a.d.now;
        let st = a.seat();
        st.dip_own_card(st.dip.ext.open.as_ref().expect("open"), now).expect("a card").card.name
    };
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada II", "desc": "", "logo": false }));
    let head = a.d.b.blocks.last().expect("tip").height;
    let others = |st: &State| super::drive_tests::ABC.into_iter().filter(|s| *s != st.member()).map(|s| (s.to_string(), head + 1)).collect();
    a.d.all(|st| st.chain.peer_heights = others(st));
    a.pass(1_800);
    assert_eq!(name(&mut a), "Ada");
    a.d.all(|st| st.chain.peer_heights.clear());
    a.pass(900);
    assert_eq!(name(&mut a), "Ada II");
}

#[test]
fn a_wrong_fingerprint_opens_no_card() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let read_out = a.view().own_fingerprint.expect("before any partner");
    let ours = b.view().own_fingerprint.expect("a key");
    let draft = b.import(&a.link());
    let mut wrong = read_out.clone();
    let last = if wrong.ends_with('0') { "1" } else { "0" };
    wrong.replace_range(wrong.len() - 1.., last);
    for typed in ["", wrong.as_str(), &read_out[..65], &ours] {
        let r = b.seat().cmd_diplomacy_contact_propose(&draft.draft, typed, Some("A".into()), Vec::new(), None);
        assert_eq!(refusal(r), DiplomacyRefusal::Fingerprint);
    }
    assert!(b.seat().proposals.values().all(|p| p.payload["op"] != "contact"));
    let r = b.seat().cmd_diplomacy_contact_propose(&draft.draft, &draft.fingerprint, Some("A".into()), vec!["ws://other.example".into()], None);
    assert_eq!(refusal(r), DiplomacyRefusal::NoCommonRelay);
    let r = b.seat().cmd_diplomacy_contact_propose(&"0".repeat(64), &draft.fingerprint, Some("A".into()), Vec::new(), None);
    assert_eq!(refusal(r), DiplomacyRefusal::UnknownDraft);
    assert_eq!(draft.fingerprint, read_out);
    assert_eq!(read_out, fingerprint(&a.view().key.expect("key")));
    b.seat().cmd_diplomacy_contact_propose(&draft.draft, &read_out.replace(' ', ""), Some("A".into()), Vec::new(), None).expect("put up");
}

#[test]
fn a_link_works_as_it_is_or_not_at_all() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let link = a.link();
    assert_eq!(refusal(a.seat().cmd_diplomacy_link_import(&link)), DiplomacyRefusal::OwnLink);
    let mut bad = vec![String::new(), "molt://diplomacy/".into(), link.0.replace("molt", "http"), format!("{}A", link.0)];
    bad.push(link.0[..link.0.len() - 8].to_string());
    let mut other = link.0.clone();
    other.replace_range(60..61, if &link.0[60..61] == "A" { "B" } else { "A" });
    bad.push(other);
    for text in bad {
        assert_eq!(refusal(b.seat().cmd_diplomacy_link_import(&MemberSecret(text))), DiplomacyRefusal::BadLink);
    }
    assert!(b.view().drafts.is_empty());
    b.import(&link);
    b.pass(60);
    assert_eq!(b.view().drafts.len(), 1);
    // the token is in no text a log could take
    let secret = &link.0[link.0.len() - 20..];
    assert!(!format!("{:?}", Command::DiplomacyLinkImport { link: link.clone() }).contains(secret));
    assert!(!format!("{:?}", Reply::DiplomacyLink { link: link.clone() }).contains(secret));
    // thirty days later it is gone on both sides
    for d in [&mut a, &mut b] {
        d.d.now += 31 * DAY;
        d.pass(120);
        assert_eq!((d.view().links, d.view().drafts.len()), (0, 0));
    }
}

#[test]
fn a_lower_card_rev_is_refused() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    b.out.clear();
    let old = b.seat().dip_parcel_of(0).expect("sent before").envelopes.remove(0);
    b.decide(json!({ "op": "profile", "rev": 2, "name": "Ben II", "desc": "", "logo": false }));
    b.pass(900);
    a.hear(&mut b);
    let named = |a: &mut Dao| a.view().contacts[0].external.clone().expect("a card").name;
    assert_eq!(named(&mut a), "Ben II");
    assert_eq!(a.view().contacts[0].name, "Ben", "the voted name stays");
    let peer = a.view().contacts[0].peer.clone();
    a.seat().cmd_net_dip_mail(&peer, &SecretBytes(old.to_vec()), None).expect("ack");
    a.pass(60);
    assert_eq!(named(&mut a), "Ben II");
    let cards = |st: &State| super::contact::cards(st.dip.ext.open.as_ref().expect("open")).count();
    assert!(a.d.seats.iter().all(|(st, _)| cards(st) == 1), "on no seat");
}

#[test]
fn the_old_inbox_secret_goes_after_21_days() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let epochs = |a: &Dao, i: usize| -> Vec<u32> {
        let o = a.d.seats[i].0.dip.ext.open.as_ref().expect("open");
        held(o).iter().map(|k| k.epoch).collect()
    };
    let first = epochs(&a, 0);
    assert_eq!(first, [first_epoch(a.d.now)]);
    assert_eq!((epochs(&a, 1), epochs(&a, 2)), (first.clone(), first.clone()), "drawn once, held by all");
    let end = not_after(first[0]);
    let rev = |a: &mut Dao| {
        let now = a.d.now;
        let st = a.seat();
        st.dip_own_card(st.dip.ext.open.as_ref().expect("open"), now).expect("a card").card
    };
    let card = rev(&mut a);
    assert_eq!(card.inbox_not_after, end);

    a.d.now = end - 21 * DAY + 10;
    a.pass(900);
    let next = first_epoch(a.d.now);
    assert!(next > first[0]);
    assert_eq!(epochs(&a, 1), [next, first[0]], "mail to the old card still opens");
    let new = rev(&mut a);
    assert!(new.inbox_epoch == next && new.rev > card.rev);
    a.d.now = end - 60;
    a.pass(10);
    assert!(epochs(&a, 0).contains(&first[0]));
    a.pass(120);
    for i in 0..3 {
        assert!(!epochs(&a, i).contains(&first[0]), "seat {i}");
        let disk = a.d.seats[i].0.active.as_ref().expect("open").handle.load_ext_blocking(molt_core::ext_store::Book::Diplomacy);
        let body = disk.expect("store").index.expect("index").body;
        assert!(!String::from_utf8_lossy(&body).contains(&format!("\"epoch\":{},", first[0])), "seat {i}");
    }
}

/// What no relay took is told again a minute after they are back.
#[test]
fn a_link_from_an_outage_is_not_left_to_the_next_summary() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.pass(200);
    a.d.all(|st| {
        let later = st.ext_clock() + 900;
        st.dip.ext.open.as_mut().expect("open").summary_due = later;
    });
    a.link();
    for _ in 0..30 {
        a.d.now += 1;
        let now = a.d.now;
        for (st, _) in &mut a.d.seats {
            let me = st.member();
            // one that comes back online is told by itself
            super::drive_tests::ABC.iter().filter(|s| **s != me).for_each(|other| heard(st, other, now, now));
            st.dip_tick(now);
            st.ext_send(now);
            let lost = st.dip.ext.sent.replace(Vec::new()).expect("a test wire").len();
            st.dip.ext.failed += u64::try_from(lost).expect("fits");
        }
    }
    let links = |a: &Dao, i: usize| a.d.seats[i].0.dip.ext.open.as_ref().expect("open").shelf.index().links.len();
    assert_eq!((links(&a, 0), links(&a, 1), links(&a, 2)), (1, 0, 0));
    a.pass(120);
    assert_eq!((links(&a, 1), links(&a, 2)), (1, 1));
}

/// A seat that lost its share no longer counts, whatever it said before.
/// The finished key needs a vote of its own; the run names it.
#[test]
fn a_finished_run_names_its_vote() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let run = |a: &mut Dao| serde_json::to_value(a.view().key_run).expect("json");
    a.decide(json!({ "op": "key_init", "gen": 2, "reason": "planned" }));
    assert_eq!(run(&mut a)["vote"], Value::Null);
    a.d.pass(400);
    a.d.pass(400);
    let of = |st: &State| st.proposals.iter().find(|(_, p)| p.payload["op"] == "key_set" && p.payload["gen"] == 2).map(|(id, p)| (*id, p.payload.clone()));
    let (id, set) = of(a.seat()).expect("put up");
    let now = run(&mut a);
    assert_eq!((&now["vote"], now["attested"].as_array().map(Vec::len)), (&json!(id), Some(3)), "{now}");
    a.d.commit(id, set);
    a.d.all(finalize);
    a.pass(60);
    assert_eq!(run(&mut a), Value::Null);
}

#[test]
fn members_see_who_can_sign() {
    use molt_core::diplomacy::KeyShares;
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let shares = |a: &Dao, i: usize| match a.d.seats[i].0.cmd_diplomacy_contacts().expect("view") {
        Reply::DiplomacyContacts(v) => v.key_shares,
        other => panic!("{other:?}"),
    };
    for i in 0..3 {
        assert_eq!(shares(&a, i), Some(KeyShares { own: true, known: 3, needed: 2 }), "seat {i}");
    }
    let lose = |a: &mut Dao| {
        let file = super::drive_tests::store_dir(a.d.seats[2].1.path()).join("shares.state");
        std::fs::write(file, b"junk").expect("damage");
        a.d.reopen_seat(2);
        a.pass(200);
    };
    // it said so beside the secret of the period before
    a.d.now = not_after(first_epoch(a.d.now)) - 21 * DAY + 10;
    a.pass(900);
    lose(&mut a);
    assert_eq!(shares(&a, 0), Some(KeyShares { own: true, known: 2, needed: 2 }));
    assert_eq!(shares(&a, 2), Some(KeyShares { own: false, known: 2, needed: 2 }));
}

/// Partners seal to the secret a card names: it must outlive a crash.
#[test]
fn no_card_names_a_secret_that_is_not_on_disk() {
    use molt_net::ext_frames::ExtFrame;
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let book = |root: &std::path::Path| {
        let all = std::fs::read_dir(root.parent().expect("root")).expect("root").flatten().map(|e| e.path().join("diplomacy"));
        all.filter(|p| p.is_dir()).collect::<Vec<_>>()
    };
    let stores: Vec<_> = a.d.seats.iter().flat_map(|(_, tmp)| book(&super::drive_tests::store_dir(tmp.path()))).collect();
    assert_eq!(stores.len(), 3);
    for s in &stores {
        std::fs::rename(s, s.with_extension("aside")).expect("moved");
        std::fs::write(s, b"in the way").expect("blocked");
    }
    let next = not_after(first_epoch(a.d.now)) - 21 * DAY + 10;
    a.d.now = next;
    let drawn = |st: &State| held(st.dip.ext.open.as_ref().expect("open")).iter().any(|k| k.epoch == first_epoch(next));
    let wants_card = |st: &State, now: u64| st.dip_wants(now).iter().any(|(s, _)| s.kind == molt_net::dip_frames::SignKind::Card);
    for _ in 0..30 {
        a.d.now += 10;
        a.d.beat();
        for (st, _) in &a.d.seats {
            assert!(!wants_card(st, a.d.now));
        }
    }
    let i = a.d.seats.iter().position(|(st, _)| drawn(st)).expect("in memory");
    // nor does another seat get it for the asking
    let root = crate::ext_store::shelf::hash_of(&molt_core::ext_store::inbox_root(first_epoch(next)));
    let ask = molt_net::ext_frames::want_frame(molt_core::ext_store::Book::Diplomacy, &[root].into(), &Default::default()).expect("fits");
    let (now, asker) = (a.d.now, super::drive_tests::ABC[(i + 1) % 3]);
    let st = &mut a.d.seats[i].0;
    st.cmd_net_ext_frame(asker, &ask).expect("ack");
    for s in 1..30 {
        st.dip_tick(now + s);
        st.ext_send(now + s);
    }
    let sent = st.dip.ext.sent.replace(Vec::new()).expect("a test wire");
    assert!(!sent.iter().any(|f| matches!(ExtFrame::from_frame(f), Ok(ExtFrame::Part(_)))));
    for s in &stores {
        std::fs::remove_file(s).expect("out of the way");
        std::fs::rename(s.with_extension("aside"), s).expect("back");
    }
    a.pass(900);
    let now = a.d.now;
    let st = a.seat();
    let card = st.dip_own_card(st.dip.ext.open.as_ref().expect("open"), now).expect("a card").card;
    assert_eq!(card.inbox_epoch, first_epoch(next));
}

#[test]
fn a_restored_seat_ends_the_epoch() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    let newest = |a: &Dao| held(a.d.seats[1].0.dip.ext.open.as_ref().expect("open"))[0].epoch;
    let before = newest(&a);
    let pk = "07".repeat(32);
    a.d.all(|st| {
        st.chain.anchors.insert("c".to_string(), pk.clone());
    });
    a.pass(200);
    assert_eq!(newest(&a), before + 1);
}

/// The vote and the connection are looked at again before every envelope and
/// every attempt, also after a restart.
#[test]
fn a_separation_stops_what_is_under_way() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    let peer = vote["peer"].as_str().expect("peer").to_string();
    b.decide(vote);
    b.pass(120);
    let p = b.seat().dip_parcel_of(0).expect("a parcel");
    let due = |b: &mut Dao, root: &str| b.seat().cmd_net_dip_due(&peer, root, None).is_ok();
    assert!(due(&mut b, p.root()) && !due(&mut b, &"0".repeat(64)));
    b.mode("paused");
    assert!(!due(&mut b, p.root()), "paused");
    b.mode("on");
    b.pass(60);
    assert!(due(&mut b, p.root()));
    b.out.clear();
    b.decide(json!({ "op": "separate", "peer": peer, "history": "delete" }));
    assert!(!due(&mut b, p.root()), "between two envelopes");
    b.pass(DAY);
    b.d.reopen();
    b.pass(DAY);
    assert!(b.out.is_empty(), "no attempt after it");
}

#[test]
fn a_pause_holds_the_post_and_still_takes_mail() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    b.decide(vote);
    a.mode("paused");
    b.mode("paused");
    b.pass(900);
    assert!(b.out.is_empty());
    let stored = |st: &State| st.dip.ext.open.as_ref().expect("open").shelf.roots().filter(|(_, e)| own(e).is_some()).count();
    assert_eq!(stored(b.seat()), 1, "the card, and no confirm");
    assert_eq!(refusal(b.seat().cmd_diplomacy_link_create()), DiplomacyRefusal::NotOn);
    b.mode("on");
    b.pass(300);
    a.hear(&mut b);
    assert_eq!(a.view().drafts.len(), 1, "taken in while paused");

    a.mode("off");
    b.decide(json!({ "op": "profile", "rev": 2, "name": "Ben II", "desc": "", "logo": false }));
    b.pass(900);
    a.hear(&mut b);
    assert_eq!(a.view().drafts[0].external.name, "Ben", "dropped while off");
}

/// Mail counts as read once it is on the disk.
#[test]
fn mail_that_is_not_stored_is_not_read() {
    use std::os::unix::fs::PermissionsExt;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    b.decide(vote);
    b.pass(120);
    let parcel = b.out.remove(0);
    // every write goes through here
    let dir = find(a.d.seats[0].1.path(), "diplomacy").with_file_name("tmp");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("mode");
    let st = a.seat();
    let mailbox = st.dip_mailbox_of(&parcel.nonce).expect("a mailbox");
    let mail = SecretBytes(parcel.envelopes[0].to_vec());
    assert_eq!(refusal(st.cmd_net_dip_mail(&mailbox, &mail, None)), DiplomacyRefusal::NotWritten);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("mode");
    st.cmd_net_dip_mail(&mailbox, &mail, None).expect("stored");
    // another workspace's mail is not this one's
    assert!(matches!(st.cmd_net_dip_mail(&mailbox, &mail, Some(u64::MAX)), Ok(Reply::Ack)));
}

pub(super) fn find(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).expect("dir").flatten().filter(|e| e.path().is_dir()) {
            if e.file_name() == name {
                return e.path();
            }
            dirs.push(e.path());
        }
    }
    panic!("no {name}")
}

/// One seat at a time, the next one in turn, and less and less often.
#[test]
fn an_attempt_is_made_by_one_seat() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    let vote = b.propose(&draft);
    b.decide(vote);
    b.pass(100);
    assert!((1..=2).contains(&b.out.len()), "the second waits a minute");
    b.pass_by(DAY, 20, 1);
    let n = b.out.len();
    let ks: Vec<u32> = b.out.iter().map(Parcel::attempt).collect();
    assert!((8..=16).contains(&n), "{n} attempts on the first day: {ks:?}");
    assert!(ks.windows(2).all(|w| w[1] == w[0] + 1), "{ks:?}");
}

#[test]
fn only_seats_of_the_dao_vouch() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    let draft = b.import(&a.link());
    b.pass(60);
    // the partner's card without a link of ours that is open
    let st = b.seat();
    let card = super::contact::cards(st.dip.ext.open.as_ref().expect("open")).next().expect("held").1;
    let rec = DipRecord::Inbound(molt_core::ext_store::Inbound { stmt: card.stmt, sig: card.sig, new_sig: None, text: None, json: None, files: Vec::new(), key: None });
    let st = a.seat();
    assert!(st.ext_put::<super::Diplomacy>(vec![rec]).is_err(), "nobody vouches, and it is our own");
    let r = b.seat().cmd_diplomacy_contact_propose(&draft.draft, &draft.fingerprint, Some("A".into()), Vec::new(), None);
    assert!(r.is_ok());
    assert_eq!(refusal(b.seat().cmd_diplomacy_mode(ModeValue::On)), DiplomacyRefusal::NoChange);
    assert!(!matches!(refusal(b.seat().cmd_diplomacy_key_init(molt_core::diplomacy::KeyReason::First)), DiplomacyRefusal::Void(VoidReason::Early)));
}

/// It signs the handover, for a partner that knows the old key and for one that
/// may still come by a link of it.
#[test]
fn the_old_share_goes_with_the_last_handover() {
    let rt = runtime();
    let _guard = rt.enter();
    for partner in [false, true] {
        let mut a = if partner { connected().0 } else { Dao::new("Ada") };
        a.decide(json!({ "op": "key_init", "gen": 2, "reason": "planned" }));
        a.d.pass(400);
        a.d.pass(400);
        let record = a.seat().proposals.values().find(|p| p.payload["op"] == "key_set" && p.payload["gen"] == 2);
        let record = record.expect("put up").payload.clone();
        a.decide(record);
        // the others list what they hold
        a.pass(1_000);
        assert_eq!(a.d.held(), [2; 3]);
        if let Some(c) = a.view().contacts.first().map(|c| c.peer.clone()) {
            a.decide(json!({ "op": "separate", "peer": c, "history": "delete" }));
            a.pass(600);
            // the partner may still get the notice, with the key it knows
            assert_eq!(a.d.slots(), vec![vec![(1, true), (2, true)]; 3]);
            a.d.now += 31 * 86_400;
            a.pass(1_000);
            // whatever else of the partner has left the store
            for _ in 0..2 {
                assert_eq!(a.d.slots(), vec![vec![(2, true)]; 3]);
                a.d.now += 10 * 86_400;
                a.pass(300);
            }
        } else {
            a.d.now += 31 * 86_400;
            a.pass(1_000);
        }
        assert_eq!(a.d.slots(), vec![vec![(2, true)]; 3]);
    }
}

/// Votes for the planned key `gen` and returns the record its run put up.
pub(super) fn next_key(a: &mut Dao, gen: u32) -> Value {
    a.decide(json!({ "op": "key_init", "gen": gen, "reason": "planned" }));
    a.d.pass(400);
    a.d.pass(400);
    let is = |p: &Value| p["op"] == "key_set" && p["gen"] == gen;
    let record = a.seat().proposals.values().find(|p| is(&p.payload)).expect("put up");
    record.payload.clone()
}

/// The third key pushes the first out of the group. Its share waits for that
/// block to be final, as a branch choice may take the block back.
#[test]
fn a_displaced_key_brings_the_older_share_back() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = connected().0;
    let record = next_key(&mut a, 2);
    a.decide(record);
    a.pass(60);
    let record = next_key(&mut a, 3);
    let before = a.d.b.clone();
    assert_eq!(a.d.held(), [2; 3]);

    let stored = vec![vec![(1, true), (2, true), (3, false)]; 3];
    let opened = a.d.opened();
    let id = a.apply(record.clone());
    a.pass(90);
    assert_eq!(a.d.opened(), opened);
    assert_eq!((a.d.slots(), a.d.waiting()), (stored.clone(), vec![id.to_string()]), "not final");
    assert_eq!(a.d.held(), [1; 3], "kept, but not to sign with");
    a.d.reopen();
    a.pass(60);
    assert_eq!((a.d.slots(), a.d.waiting()), (stored, vec![id.to_string()]), "over a restart too");
    assert_eq!(a.d.held(), [1; 3]);

    a.d.b = before;
    let chosen = a.d.b.blocks.clone();
    a.d.all(|st| st.adopt_chain(chosen.clone()));
    a.decide(json!({ "op": "profile", "rev": 2, "name": "Ada", "desc": "", "logo": false }));
    a.pass(60);
    assert_eq!((a.d.held(), a.d.waiting()), (vec![2; 3], vec![]), "both sign again");

    a.decide(record);
    a.pass(60);
    assert_eq!((a.d.slots(), a.d.waiting()), (vec![vec![(2, true), (3, true)]; 3], vec![]));
    assert_eq!(a.d.held(), [2; 3]);
}

/// The vote on the older key came behind the next key: its share goes with that
/// vote's final block, whoever still knows us by it, and not before.
#[test]
fn a_late_loss_drops_the_old_share() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = connected().0;
    let record = next_key(&mut a, 2);
    a.decide(record);
    a.pass(60);
    let both = vec![vec![(1, true), (2, true)]; 3];
    assert_eq!(a.d.slots(), both);

    let id = a.apply(json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    a.pass(60);
    assert_eq!((a.d.slots(), a.d.waiting()), (both.clone(), vec![id.to_string()]), "not final");
    assert_eq!(a.d.held(), [1; 3], "a stolen key signs nothing");
    a.d.reopen();
    a.pass(60);
    assert_eq!((a.d.slots(), a.d.waiting()), (both, vec![id.to_string()]), "over a restart too");
    a.d.all(finalize);
    a.pass(60);
    assert_eq!((a.d.slots(), a.d.waiting()), (vec![vec![(2, true)]; 3], vec![]));
    assert!(a.d.seats.iter().all(|(st, _)| st.dao_shape().0 == 0), "no run for it");
    assert_eq!(a.d.held(), [1; 3]);
}

const ADA: [&str; 3] = ["dipl-ada", "dipl-ann", "dipl-ali"];
const BEN: [&str; 3] = ["dipl-ben", "dipl-bea", "dipl-bob"];

async fn with_key(root: &std::path::Path, url: &str, names: &[&'static str; 3], title: &str, image: Option<&[u8]>) -> Vec<WalletHandle> {
    let seats = found_as(root, url, names).await;
    for s in *names {
        on(s, |st| st.dao.ahead = 400).await;
    }
    seats[0].execute(Command::DiplomacyKeyInit { reason: molt_core::diplomacy::KeyReason::First }).await.expect("put up");
    common::approve_op(&seats[1], "key_init").await;
    common::eventually("the record", 400, || async {
        on(names[1], |st| st.proposals.values().any(|p| p.payload["op"] == "key_set")).await
    })
    .await;
    common::approve_op(&seats[1], "key_set").await;
    if let Some(image) = image {
        use base64::Engine as _;
        let image = json!({ "op": "set_image", "value": "x.png", "bytes_b64": base64::engine::general_purpose::STANDARD.encode(image) });
        seats[0].execute(Command::Propose { surface: molt_core::Surface::Organization, payload: image }).await.expect("put up");
        common::approve_op(&seats[1], "set_image").await;
        // or the first card has none, and the next one waits for its slot
        common::eventually("every seat may show it", 300, || async {
            let mut all = true;
            for s in *names {
                all &= on(s, |st| {
                    st.chain.diplomacy_ready_override = Some(true);
                    st.dip_image_stands()
                })
                .await;
            }
            all
        })
        .await;
    }
    seats[0].execute(Command::DiplomacyProfile { name: title.into(), desc: String::new(), logo: image.map(|_| true) }).await.expect("put up");
    common::approve_op(&seats[1], "profile").await;
    common::eventually("a signed card at every seat", 300, || async {
        let mut all = true;
        for s in &seats {
            all &= contacts(s).await.card;
        }
        all
    })
    .await;
    seats
}

async fn contacts(w: &WalletHandle) -> ContactsView {
    match w.execute(Command::DiplomacyContacts).await.expect("view") {
        Reply::DiplomacyContacts(v) => *v,
        other => panic!("{other:?}"),
    }
}

async fn decide(seats: &[WalletHandle], draft: DraftView) {
    let propose = Command::DiplomacyContactPropose { draft: draft.draft, fingerprint: draft.fingerprint, name: Some("Ada".into()), relays: Vec::new(), rev: Some(0) };
    seats[0].execute(propose).await.expect("put up");
    common::approve_op(&seats[1], "contact").await;
}

/// Two DAOs of real engines, over a relay: key, card, link, both votes, and
/// both confirms, each signed by two seats.
async fn two_daos(root: &std::path::Path, ada: &[&'static str; 3], ben: &[&'static str; 3]) -> (Vec<WalletHandle>, Vec<WalletHandle>) {
    two_daos_showing(root, ada, ben, None).await
}

/// The same; the first card of `ada` names the logo `image`.
async fn two_daos_showing(root: &std::path::Path, ada: &[&'static str; 3], ben: &[&'static str; 3], image: Option<&[u8]>) -> (Vec<WalletHandle>, Vec<WalletHandle>) {
    let (relay, url) = common::relay().await;
    std::mem::forget(relay);
    let (x, y) = (root.join("a"), root.join("b"));
    let (a, b) = tokio::join!(with_key(&x, &url, ada, "Ada", image), with_key(&y, &url, ben, "Ben", None));
    let Reply::DiplomacyLink { link } = a[2].execute(Command::DiplomacyLinkCreate).await.expect("a link") else { panic!() };
    assert_eq!(super::link_fingerprint(&link), contacts(&a[0]).await.own_fingerprint);
    let Reply::DiplomacyDraft(draft) = b[0].execute(Command::DiplomacyLinkImport { link }).await.expect("a draft") else { panic!() };
    decide(&b, *draft).await;
    common::eventually("the draft at the inviting DAO", 300, || async { !contacts(&a[0]).await.drafts.is_empty() }).await;
    decide(&a, contacts(&a[0]).await.drafts.remove(0)).await;
    common::eventually("active on every seat of both", 400, || async {
        let mut all = true;
        for s in a.iter().chain(&b) {
            all &= contacts(s).await.contacts.first().is_some_and(|c| c.state == ContactState::Active);
        }
        all
    })
    .await;
    (a, b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_daos_connect_over_a_relay() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = two_daos(tmp.path(), &ADA, &BEN).await;
    super::drive_tests::close_seats(&a).await;
    super::drive_tests::close_seats(&b).await;
}

fn whole(st: &mut State) -> usize {
    st.dip.ext.open.as_ref().map_or(0, |o| crate::ext_store::files::whole_files(o))
}

fn logo_here(st: &mut State) -> bool {
    let peer = st.dip_contacts()[0].1.peer.clone();
    super::beside_tests::shown(st, &peer).is_some()
}

fn check_file_sends(out: &[u64], logo_size: u64, sent: usize) {
    // The logo may have gone out before reopen reset the in-memory list.
    let files = out.iter().filter(|n| **n != logo_size).count();
    assert!(files >= sent, "each went out to the own seats unasked: {out:?} {sent}");
}

#[test]
fn file_sends_after_reopen_need_no_second_logo() {
    check_file_sends(&[1_800_000, 60_000], 12_000, 2);
}

/// Files of two messages at once, and a logo, from the disk of one seat to
/// every seat of the other DAO: over the mailbox to those that listen, over
/// the group to the third.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_and_a_logo_reach_every_seat_of_the_partner() {
    use molt_core::ext_store::{sha256_hex, ExtFile, ExtText};
    const ADA: [&str; 3] = ["flog-ada", "flog-ann", "flog-ali"];
    const BEN: [&str; 3] = ["flog-ben", "flog-bea", "flog-bob"];
    let tmp = tempfile::tempdir().expect("tmp");
    let good = crate::image_fit::tests::noisy(64, 64, image::ImageFormat::Png);
    let (mut a, mut b) = two_daos_showing(tmp.path(), &ADA, &BEN, Some(&good)).await;
    // a piece a second within a DAO
    for w in a.iter_mut().chain(&mut b) {
        w.execute(Command::PatchSettings { patch: json!({ "mirror_publish_interval_secs": 1 }) }).await.expect("the pace");
        let id = common::read_session(w).await.active_workspace.clone();
        w.execute(Command::CloseWorkspace).await.expect("close");
        w.execute(Command::OpenWorkspace { id }).await.expect("open");
    }
    for s in ADA.iter().chain(&BEN) {
        on(s, |st| {
            st.chain.diplomacy_ready_override = Some(true);
            st.dao.ahead = 400;
        })
        .await;
    }
    let takes = |st: &mut State| {
        let (now, c) = (st.presence_now(), st.dip_contacts()[0].1.clone());
        st.dip.ext.open.as_ref().is_some_and(|o| st.dip_takes_files(o, &c, now))
    };
    common::eventually("each knows that the other takes files", 300, || async {
        let mut all = true;
        for s in ADA.iter().chain(&BEN) {
            all &= on(s, takes).await;
        }
        all
    })
    .await;

    let went = |s: &'static str| on(s, |st| st.dip.ext.open.as_ref().and_then(|o| o.files.as_ref()).map_or_else(Vec::new, |f| f.__went().to_vec()));
    let logo_size = u64::try_from(good.len()).expect("fits");
    // the first takes over a minute; more follow, so that one seat may have two to
    // send. Which seat sends is no rule: `files_of_a_second_message_wait_for_the_first`
    let of = |seed: u8, n: usize| -> Vec<u8> { (0..n).map(|i| i.to_le_bytes()[usize::from(i % 3 == 0)] ^ seed).collect() };
    let mut sent = 0usize;
    for seed in 0..4u8 {
        let bytes = of(seed, if seed == 0 { 1_800_000 } else { 60_000 });
        on(ADA[0], move |st| {
            let peer = st.dip_contacts()[0].1.peer.clone();
            let size = u64::try_from(bytes.len()).expect("fits");
            let (ticket, blobs) = st.ext_file_begin::<super::Diplomacy>(&peer, true, size).expect("room");
            let mut w = blobs.stage(size).expect("stage");
            w.push(&bytes).expect("push");
            st.ext_file_staged::<super::Diplomacy>(ticket, Some(w.finish().expect("whole"))).expect("in");
            let f = ExtFile { name: ExtText(format!("{seed}")), mime: ExtText("a/b".into()), size, sha256: sha256_hex(&bytes) };
            st.dip_message_with(peer, Some(ExtText(format!("see {seed}"))), None, vec![f], None).map(drop).expect("put up");
        })
        .await;
        sent += 1;
        common::eventually("the files at the second voice", 180, || async { on(ADA[1], whole).await >= sent }).await;
        common::approve_op(&a[1], "message").await;
        common::eventually("it is signed", 120, || on(ADA[0], move |st| st.dip.ext.open.as_ref().is_some_and(|o| o.shelf.index().own_messages() == sent))).await;
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let mut waited = 0;
        for s in &ADA {
            waited += on(s, |st| st.dip.post.beside.waited).await;
        }
        if waited > 0 {
            break;
        }
    }

    // sooner than anybody asks the partner for what stays away
    common::eventually("all files and the logo at every seat of the partner", 420, || async {
        let mut all = true;
        for s in &BEN {
            all &= on(s, move |st| whole(st) > sent && logo_here(st)).await;
        }
        all
    })
    .await;
    let mut out = Vec::new();
    for s in &BEN {
        out.extend(went(s).await);
    }
    check_file_sends(&out, logo_size, sent);
    common::eventually("all receipts", 300, || async {
        let rows = on(ADA[2], |st| match st.cmd_diplomacy_list(&super::message_tests::listing(molt_core::diplomacy::Folder::Outbox)) {
            Ok(Reply::DiplomacyList(v)) => v.rows,
            other => panic!("{other:?}"),
        })
        .await;
        rows.len() == sent && rows.iter().all(|r| r.state == molt_core::diplomacy::MessageState::Delivered)
    })
    .await;

    // one that does not listen, started again
    let mut quiet = None;
    for (i, s) in BEN.iter().enumerate() {
        let listens = on(s, |st| {
            let (now, c) = (st.presence_now(), st.dip_contacts()[0].1.clone());
            let o = st.dip.ext.open.as_ref().expect("open");
            st.dip_mailboxes(o, now).get(&c.peer).is_some_and(|m| st.dip_listens(&c.peer, &m.relays, now))
        });
        if !listens.await {
            quiet = Some(i);
        }
    }
    let i = quiet.expect("two of three listen");
    let id = common::read_session(&b[i]).await.active_workspace.clone();
    b[i].execute(Command::CloseWorkspace).await.expect("close");
    b[i].execute(Command::OpenWorkspace { id }).await.expect("open");
    on(BEN[i], |st| st.chain.diplomacy_ready_override = Some(true)).await;
    common::eventually("all of it after a restart", 60, || on(BEN[i], move |st| whole(st) > sent && logo_here(st))).await;
    super::drive_tests::close_seats(&a).await;
    super::drive_tests::close_seats(&b).await;
}

/// A member's file, from the disk of one DAO to the disk of the other, with
/// the commands alone: at the window, while it stays shut for an agent until
/// it is checked. The logo beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_adds_a_file_and_the_partner_saves_it() {
    use molt_core::diplomacy::Folder;
    use molt_core::ext_store::{sha256_hex, Book, ExtText};
    const ADA: [&str; 3] = ["fadd-ada", "fadd-ann", "fadd-ali"];
    const BEN: [&str; 3] = ["fadd-ben", "fadd-bea", "fadd-bob"];
    let tmp = tempfile::tempdir().expect("tmp");
    let image = crate::image_fit::tests::noisy(64, 64, image::ImageFormat::Png);
    let (a, b) = two_daos_showing(tmp.path(), &ADA, &BEN, Some(&image)).await;
    for s in ADA.iter().chain(&BEN) {
        on(s, |st| {
            st.chain.diplomacy_ready_override = Some(true);
            st.dao.ahead = 400;
        })
        .await;
    }
    let bytes: Vec<u8> = (0..60_000u32).map(|i| i.to_le_bytes()[usize::from(i % 3 == 0)]).collect();
    let (from, to) = (tmp.path().join("plan.txt"), tmp.path().join("saved.txt"));
    std::fs::write(&from, &bytes).expect("written");
    let peer = contacts(&a[0]).await.contacts[0].peer.clone();
    // refused until the partner said that it takes files
    let start = tokio::time::Instant::now();
    let file = loop {
        let add = Command::ExternalFileAdd { store: Book::Diplomacy, to: peer.clone(), path: from.to_string_lossy().into_owned(), name: None, mime: None };
        match a[0].execute(add).await {
            Ok(Reply::ExternalFile { file }) => break file,
            other => assert!(start.elapsed().as_secs() < 300, "{other:?}"),
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    };
    assert_eq!((file.name.0.as_str(), file.size, &file.sha256), ("plan.txt", 60_000, &sha256_hex(&bytes)));
    let message = Command::DiplomacyMessage { peer, text: Some(ExtText("see".into())), json: None, files: vec![file.clone()], reply_to: None };
    a[0].execute(message).await.expect("put up");
    common::eventually("the file at the second voice", 180, || async { on(ADA[1], whole).await >= 1 }).await;
    common::approve_op(&a[1], "message").await;

    let list = || Command::DiplomacyList { folder: Folder::Inbox, peer: None, search: String::new(), oldest_first: false, around: None, page: 0 };
    for (w, name) in b.iter().zip(&BEN) {
        let start = tokio::time::Instant::now();
        let mut last = "no message".to_string();
        let (window, agent) = (w.for_caller(crate::Caller::Window), w.for_caller(crate::Caller::Seat));
        loop {
            let Reply::DiplomacyList(v) = window.execute(list()).await.expect("a list") else { panic!("no list") };
            if let Some(row) = v.rows.first() {
                assert_eq!(row.files.iter().map(|f| f.sha256.as_str()).collect::<Vec<_>>(), [file.sha256.as_str()]);
                let dest = Some(to.to_string_lossy().into_owned());
                let save = Command::ExternalFileSave { store: Book::Diplomacy, id: row.id.clone(), version: None, sha256: file.sha256.clone(), dest };
                let shut = agent.execute(save.clone()).await;
                match window.execute(save).await {
                    Ok(Reply::ExternalFileSaved { path, bytes: n }) => {
                        assert!(shut.is_err(), "{name}: open to an agent unchecked");
                        assert_eq!((std::fs::read(&path).expect("saved") == bytes, n), (true, 60_000), "{name}");
                        std::fs::remove_file(path).expect("removed");
                        break;
                    }
                    other => last = format!("{other:?} {:?}", row.files),
                }
            }
            assert!(start.elapsed().as_secs() < 420, "nothing to save at {name}: {last}");
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        common::eventually("the logo", 420, || on(name, logo_here)).await;
        let window = w.for_caller(crate::Caller::Window);
        let peer = contacts(w).await.contacts[0].peer.clone();
        let Reply::UploadBytes { bytes } = window.execute(Command::ReadPartnerLogo { peer }).await.expect("a logo") else { panic!("no bytes") };
        assert!(crate::outside_image(&bytes, 64).is_some(), "{name}");
        // what a preview reads
        let Reply::DiplomacyList(v) = w.execute(list()).await.expect("a list") else { panic!("no list") };
        let look = Command::ReadExternalFile { store: Book::Diplomacy, id: v.rows[0].id.clone(), version: None, sha256: file.sha256.clone(), cap: 65_536 };
        let Reply::UploadBytes { bytes: seen } = window.execute(look).await.expect("read") else { panic!("no bytes") };
        assert!(seen.len() == 60_000 && sha256_hex(&seen) == file.sha256, "{name}");
    }
    super::drive_tests::close_seats(&a).await;
    super::drive_tests::close_seats(&b).await;
}
