//! Mail contacts: one vote on addresses makes customers, and the bridge hears
//! the address until it told of them itself.

use molt_core::consulate::bots::{customers, open_import, ImportAdmit, ImportSet, ImportState, Imported};
use molt_core::consulate::desk::{BotsView, CustomerItem, ImportStep, ImportView};
use molt_core::consulate::door::{ContactResult, CustomerRow};
use molt_core::consulate::export::Export;
use molt_core::consulate::VoidReason;
use molt_core::ext_store::bots::{list_root, ListPart};
use molt_core::wake::WakeAction;
use molt_core::{Command, ProposalId, Reply as Told};

use super::bridge::Bridge;
use super::super::super::bots::LISTS_PARSED;
use super::desk::no;
use super::*;
use crate::check::Caller;

const MAIL: &str = "00000000000000b7";
const OWN: &str = "noreply@example.org";
const KEPT: [u8; 32] = [9; 32];
/// What a seat may give of lists for one bot, and what the others take of it.
const OWN_BYTES: usize = 4 * 1024 * 1024;
const TAKEN_BYTES: usize = 2 * OWN_BYTES;

fn who(address: &str) -> String {
    customer_id(MAIL, &context_id(&KEPT, "email", OWN, address))
}

fn add(all: &[&str]) -> Command {
    Command::ConsulateCustomersAdd { bot: MAIL.into(), addresses: all.iter().map(|a| (*a).to_string()).collect(), people: vec![] }
}

fn op_of(p: &ProposalRecord) -> &str {
    p.payload.get("op").and_then(Value::as_str).unwrap_or_default()
}

impl Town {
    /// A town with an `email` bot beside the other.
    fn mailing(names: &[&str], m: u8) -> (Self, Bridge) {
        let (mut t, b) = Self::served_by(names, m);
        let bot = BotSet { bot: MAIL.into(), rev: 1, provider: "email".into(), account: OWN.into(), context: context_commitment(&KEPT), ..t.bot() };
        t.w.commit(val(ConsulateOp::BotSet(bot)));
        let mut s = BotSecret { bot: MAIL.into(), secret: MemberSecret(hex::encode(KEPT)), by: "a".into(), at: t.w.now, sig: String::new() };
        s.sig = t.w.sign("a", &s.signed_bytes(&t.w.rid()));
        t.put("a", vec![BotRecord::Secret(s)]).expect("kept");
        t.w.finalize();
        t.live(3);
        (t, b)
    }

    fn adds(&mut self, name: &str, all: &[&str]) -> u64 {
        let Ok(Told::Proposed { id, .. }) = self.ask(name, Caller::Seat, add(all)) else { panic!("a card") };
        self.live(3);
        id.0
    }

    fn signs(&mut self, name: &str, id: u64) {
        self.ask(name, Caller::Seat, Command::Approve { proposal: ProposalId(id), note: None }).expect("signs");
        self.talk();
    }

    fn import(&mut self, name: &str) -> Option<ImportView> {
        self.view(name).imports.into_iter().next()
    }

    fn view(&mut self, name: &str) -> BotsView {
        let Ok(Told::ConsulateBots(v)) = self.ask(name, Caller::Seat, Command::ConsulateBots) else { panic!("the bots") };
        *v
    }

    fn has(&mut self, name: &str, address: &str) -> bool {
        customers(&self.w.st(name).chain.consulate.group).contains_key(&who(address))
    }

    fn told(&mut self, b: &Bridge, name: &str) -> Vec<CustomerRow> {
        self.st(name).bridge_customers(&b.key, MAIL, "").expect("told")
    }

    fn row(&mut self, by: Caller, address: &str) -> CustomerItem {
        let Ok(Told::ConsulateCustomer(v)) = self.ask("b", by, Command::ConsulateCustomer { customer: who(address) }) else { panic!("a customer") };
        v.row
    }

    fn list_of(&mut self, name: &str) -> String {
        let v = self.w.st(name).chain.consulate.group.iter().map(|(_, p)| p.clone()).find(|p| p["op"] == "import_set");
        let v = v.or_else(|| self.w.st(name).proposals.values().find(|p| op_of(p) == "import_set").map(|p| p.payload.clone())).expect("an import");
        list_root(MAIL, v["digest"].as_str().expect("its digest"))
    }

    fn contact_of(&self, b: &Bridge, address: &str) -> ByMachine<Contact> {
        let at_ms = 1;
        b.sign(Contact { bot: MAIL.into(), customer: who(address), context: x(address), at_ms, reachable: true, name: x(""), username: None, home: None })
    }

    /// The members ended them, by votes made elsewhere.
    fn set_state(&mut self, address: &str, state: CustomerState) {
        let c = customers(&self.w.st("a").chain.consulate.group).remove(&who(address)).expect("a customer").1;
        self.w.commit(val(ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, state, ..c })));
        self.live(1);
    }
}

/// The members vote on the addresses once; the seats do the rest and wake
/// nobody for it.
#[test]
fn one_vote_makes_a_customer() {
    let (mut t, b) = Town::mailing(&ABC, 2);
    for name in ["b", "c"] {
        t.w.arm(name, &["vote_pending"]);
        t.w.wakes(name);
    }
    let id = t.adds("a", &["Zoe@example.org", "ann@example.org"]);
    assert_eq!((t.w.wakes("b"), t.w.wakes("c")), (vec!["vote_pending".to_string()], vec!["vote_pending".to_string()]));
    assert!(!t.has("a", "ann@example.org"));
    t.signs("c", id);
    t.live(15);
    for name in ABC {
        assert!(t.has(name, "ann@example.org") && t.has(name, "zoe@example.org"), "{name}");
        assert!(t.w.st(name).proposals.values().all(|p| p.state != ProposalState::Proposed), "{name}: nothing left to vote on");
        assert!(open_import(&t.w.st(name).chain.consulate.group, MAIL).is_none());
        assert_eq!(t.told(&b, name), [], "{name}: the block may be displaced");
    }
    assert_eq!(t.w.st("b").proposals.values().filter(|p| op_of(p) == "import_admit").count(), 1, "one seat drafts");
    assert!(t.w.wakes("b").is_empty() && t.w.wakes("c").is_empty());
    t.gate();
    for name in ABC {
        assert_eq!(t.told(&b, name).len(), 2, "{name}");
    }
}

/// A part on its way is nobody's to vote on.
#[test]
fn a_part_asks_nobody() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    t.signs("c", id);
    t.w.st("a").bots_admit(T0);
    let now = t.w.now;
    t.w.st("a").bots_admit(now);
    t.w.arm("b", &["vote_pending"]);
    t.w.st("b").identity_sk = None;
    t.talk();
    let card = t.w.st("b").proposals.iter().find(|(_, p)| op_of(p) == "import_admit").map(|(id, _)| *id).expect("it came");
    let payload = t.w.b_payload("b", card);
    assert!(t.w.st("b").admits_by_itself(&payload));
    let listed = t.w.st("b").read_actions();
    assert!(!listed.iter().any(|a| matches!(a, WakeAction::Vote { .. })), "{listed:?}");
}

impl World {
    fn b_payload(&mut self, name: &str, id: u64) -> Value {
        self.st(name).proposals[&id].payload.clone()
    }
}

#[test]
fn a_wrong_address_is_refused_before_the_vote() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let refused = |t: &mut Town, all: &[&str]| no(&t.ask("a", Caller::Window, add(all)));
    assert_eq!(refused(&mut t, &["ann@example.org", "a,b@example.org"]), Why::Malformed("address 2: no plain mail address".into()));
    assert_eq!(refused(&mut t, &[OWN]), Why::Malformed("address 1: the bot's own".into()));
    assert!(matches!(refused(&mut t, &[]), Why::Malformed(_)));
    let other = Command::ConsulateCustomersAdd { bot: BOT.into(), addresses: vec!["ann@example.org".into()], people: vec![] };
    assert!(matches!(no(&t.ask("a", Caller::Window, other)), Why::Malformed(_)), "a telegram bot has no addresses");
    let none = Command::ConsulateCustomersAdd { bot: "00000000000000ff".into(), addresses: vec!["ann@example.org".into()], people: vec![] };
    assert_eq!(no(&t.ask("a", Caller::Window, none)), Why::Void(VoidReason::UnknownBot));
    assert!(t.w.st("a").proposals.values().all(|p| op_of(p) != "import_set"));
    assert!(t.open("a").shelf.roots().all(|(_, e)| !e.records().any(|h| matches!(h.rec, BotRecord::List(_)))));
}

/// Whoever the DAO had, ended ones too, comes in by no list.
#[test]
fn a_known_address_is_refused_before_the_vote() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    t.signs("c", id);
    t.live(10);
    for state in [CustomerState::Active, CustomerState::Blocked, CustomerState::Ended] {
        if state != CustomerState::Active {
            t.set_state("ann@example.org", state);
        }
        assert_eq!(no(&t.ask("b", Caller::Seat, add(&["new@example.org", "ann@example.org"]))), Why::Void(VoidReason::CustomerKnown), "{state:?}");
    }
    // another program put it up all the same
    let list = Export::of_addresses(OWN, &["ann@example.org".into()], &[1; 32], T0).expect("a list");
    t.w.st("b").bots_put_list(MAIL, &serde_json::to_vec(&list).expect("json")).expect("kept");
    t.live(3);
    let set = ImportSet { import: "00000000000000e1".into(), bot: MAIL.into(), digest: list.digest.clone(), count: 1 };
    assert_eq!(t.blocker(val(ConsulateOp::ImportSet(set))), Some(Why::Void(VoidReason::CustomerKnown)));
}

/// A seat holds a list to the rule of what is typed, whoever made it.
#[test]
fn a_seat_signs_no_address_it_cannot_show() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let mut list = Export::of_addresses(OWN, &["ann@example.org".into()], &[1; 32], T0).expect("a list");
    for bad in ["a,b@example.org", OWN] {
        list.customers[0].context = x(bad);
        list.digest = list.computed_digest();
        t.w.st("b").bots_put_list(MAIL, &serde_json::to_vec(&list).expect("json")).expect("kept");
        t.live(3);
        let set = ImportSet { import: "00000000000000e1".into(), bot: MAIL.into(), digest: list.digest.clone(), count: 1 };
        assert_eq!(t.blocker(val(ConsulateOp::ImportSet(set))), Some(Why::NotTheList), "{bad}");
    }
}

/// A second list would replace the first, and its people would never come in.
#[test]
fn a_second_list_waits_for_the_first() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let one = t.adds("a", &["ann@example.org"]);
    let two = t.adds("b", &["zoe@example.org"]);
    t.w.st("a").session.settings.consulate_check = false;
    t.w.st("c").cmd_approve(ProposalId(one), None).expect("signs");
    t.talk();
    assert!(t.import("c").is_some_and(|i| i.step == ImportStep::Voting || i.step == ImportStep::Open));
    let second = t.w.b_payload("c", two);
    assert!(open_import(&t.w.st("c").chain.consulate.group, MAIL).is_some(), "voted for, nobody is in yet");
    assert_eq!(t.w.st("c").ext_sign_blocker(&second), Some(Why::VoteOpen));
    assert_eq!(no(&t.ask("c", Caller::Seat, add(&["max@example.org"]))), Why::VoteOpen);
    t.live(10);
    assert!(t.has("c", "ann@example.org"));
    assert_eq!(t.w.st("c").ext_sign_blocker(&second), None);
    t.signs("c", two);
    t.live(10);
    assert!(t.has("c", "zoe@example.org"));
}

/// Somebody of the list came in between the two votes: nobody of it can come
/// in any more, and it holds up no other.
#[test]
fn a_dead_list_blocks_nobody() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org", "zoe@example.org"]);
    t.signs("c", id);
    t.invite_mail();
    t.live(200);
    assert!(!t.has("a", "zoe@example.org"));
    let v = t.import("b").expect("still there");
    assert_eq!((v.step, v.card), (ImportStep::Stuck, None));
    let known: Vec<(&str, bool)> = v.addresses.iter().map(|a| (a.address.as_str(), a.known)).collect();
    assert_eq!(known, [("ann@example.org", true), ("zoe@example.org", false)]);
    assert!(t.w.st("a").proposals.values().all(|p| p.state != ProposalState::Proposed), "no seat drafts it");
    let id = t.adds("b", &["zoe@example.org"]);
    t.signs("c", id);
    t.live(10);
    assert!(t.has("a", "zoe@example.org"));
    assert_eq!(t.view("a").imports, []);
}

impl Town {
    /// `ann@example.org` comes in by an invitation.
    fn invite_mail(&mut self) {
        let limits = CustomerLimits::default();
        let i = InviteSet { invite: invite_of(5), bot: MAIL.into(), code: code_hash(&code(5)), until: T0 + 5 * DAY, second_vote: false, limits };
        self.w.commit(val(ConsulateOp::InviteSet(i)));
        let group = self.w.st("a").chain.consulate.group.clone();
        let context = context_id(&KEPT, "email", OWN, "ann@example.org");
        self.w.commit(val(ConsulateOp::CustomerSet(molt_core::consulate::bots::admission(&group, &invite_of(5), &context).expect("the one"))));
        self.live(1);
    }
}

/// The members turned a part down: it is not put up again, and a new list
/// may come.
#[test]
fn a_part_voted_down_stays_down() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    t.signs("c", id);
    // a drafts it alone, and the others say no before they sign
    let now = t.w.now + 1;
    t.w.st("a").bots_admit(now);
    let card = t.w.st("a").proposals.iter().find(|(_, p)| op_of(p) == "import_admit").map(|(id, _)| *id).expect("drafted");
    let payload = t.w.b_payload("a", card);
    t.talk();
    for name in ["b", "c"] {
        t.w.st(name).cmd_decline(ProposalId(card), None).expect("declines");
    }
    t.talk();
    t.live(400);
    assert!(!t.has("a", "ann@example.org"));
    for name in ABC {
        let again = t.w.st(name).proposals.values().filter(|p| p.payload == payload && p.state == ProposalState::Proposed).count();
        assert_eq!(again, 0, "{name}");
    }
    assert_eq!(t.import("b").expect("there").step, ImportStep::Stuck);
    let id = t.adds("b", &["ann@example.org"]);
    t.signs("c", id);
    t.live(10);
    assert!(t.has("a", "ann@example.org"));
}

/// Two seats draft the same part: all sign the same card.
#[test]
fn of_two_drafts_all_sign_one() {
    let names = ["a", "b", "c", "d"];
    let (mut t, _) = Town::mailing(&names, 3);
    let id = t.adds("a", &["ann@example.org"]);
    t.signs("b", id);
    t.signs("c", id);
    t.run(1);
    t.w.now += 600;
    let now = t.w.now;
    t.meet();
    for name in names {
        t.w.st(name).bots_turns_are_over();
        t.w.st(name).bots_admit(now);
    }
    t.live(5);
    assert!(t.has("d", "ann@example.org"));
    assert!(t.w.st("d").proposals.values().all(|p| p.state != ProposalState::Proposed), "the others close");
}

/// The bridge learns the address with the customer, from any seat.
#[test]
fn the_bridge_gets_the_address_of_a_listed_customer() {
    let (mut t, b) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    t.signs("c", id);
    t.live(10);
    t.gate();
    for name in ABC {
        let rows = t.told(&b, name);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].context.as_ref().map(|c| c.0.as_str()), Some("ann@example.org"), "{name}");
        assert_eq!(rows[0].context_id, Some(context_id(&KEPT, "email", OWN, "ann@example.org")));
    }
    let row = t.row(Caller::Seat, "ann@example.org");
    assert_eq!(row.address.as_deref(), Some("ann@example.org"));
    assert!(row.external.is_none() && !row.checked.withheld, "no text from outside");
}

/// The bridge's own word replaces the list, which goes; the row stays.
#[test]
fn the_contact_takes_over() {
    let (mut t, b) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    let root = t.list_of("a");
    t.signs("c", id);
    t.live(10);
    t.gate();
    let before = t.told(&b, "b");
    let c = t.contact_of(&b, "ann@example.org");
    assert_eq!(t.st("a").bridge_contact(&b.key, c), Ok(ContactResult::Stored));
    t.live(3);
    t.run(62);
    assert!(t.life("b", &root).is_some(), "its block may still be displaced");
    t.skip(DAY + 100);
    t.run(62);
    for name in ABC {
        assert_eq!(t.tomb(name, &root), Some(End::List), "{name}");
    }
    t.w.finalize();
    t.live(70);
    assert_eq!(t.told(&b, "b"), before);
    assert_eq!(t.row(Caller::Seat, "ann@example.org").address.as_deref(), Some("ann@example.org"));
}

/// The bridge may be set up weeks later.
#[test]
fn a_list_waits_for_its_bridge() {
    let (mut t, b) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    let root = t.list_of("a");
    t.signs("c", id);
    t.live(10);
    t.w.finalize();
    for _ in 0..30 {
        t.skip(DAY);
        t.run(62);
    }
    assert!(t.life("b", &root).is_some());
    t.w.finalize();
    t.live(70);
    assert_eq!(t.told(&b, "b")[0].context.as_ref().map(|c| c.0.as_str()), Some("ann@example.org"));
}

#[test]
fn an_ended_customers_address_goes() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    let root = t.list_of("a");
    t.signs("c", id);
    t.live(10);
    t.set_state("ann@example.org", CustomerState::Blocked);
    t.skip(3 * DAY);
    t.run(62);
    assert_eq!(t.row(Caller::Seat, "ann@example.org").address.as_deref(), Some("ann@example.org"), "a blocked one's stays");
    t.set_state("ann@example.org", CustomerState::Ended);
    t.run(62);
    assert!(t.life("b", &root).is_some());
    t.skip(DAY + 100);
    t.run(62);
    assert_eq!(t.tomb("b", &root), Some(End::List));
    assert_eq!(t.row(Caller::Seat, "ann@example.org").address, None);
}

/// A seat that cannot read the list yet does not take it for needless.
#[test]
fn a_list_waits_for_the_bots_secret() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    let root = t.list_of("a");
    t.signs("c", id);
    t.live(10);
    t.up("c");
    t.open("c").shelf.discard(&hash_of(&molt_core::ext_store::bots::bot_root(MAIL)));
    t.w.st("c").bots_lists_read.borrow_mut().clear();
    for _ in 0..2 {
        t.skip(DAY + 100);
        t.run(62);
    }
    assert!(t.life("c", &root).is_some() && t.tomb("c", &root).is_none());
}

/// Before the vote the card shows whom it is about, on every seat.
#[test]
fn the_card_shows_every_address() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["Zoe@example.org", "ann@example.org"]);
    for name in ABC {
        let v = t.import(name).expect("shown");
        assert_eq!((v.step, v.card, v.count, v.held, v.bot.as_str()), (ImportStep::Voting, Some(id), 2, true, MAIL));
        let all: Vec<&str> = v.addresses.iter().map(|a| a.address.as_str()).collect();
        assert_eq!(all, ["ann@example.org", "zoe@example.org"], "{name}");
    }
    t.signs("c", id);
    let v = t.import("b").expect("shown");
    assert_eq!((v.step, v.card), (ImportStep::Open, None));
}

/// One member's list alone shows nobody anything and lets nobody in.
#[test]
fn a_list_put_up_by_one_member_opens_nothing() {
    let (mut t, b) = Town::mailing(&ABC, 2);
    let list = Export::of_addresses(OWN, &["ann@example.org".into()], &[1; 32], T0).expect("a list");
    t.w.st("b").bots_put_list(MAIL, &serde_json::to_vec(&list).expect("json")).expect("kept");
    t.live(200);
    assert!(!t.has("a", "ann@example.org"));
    assert_eq!(t.view("a").imports, []);
    assert_eq!(t.told(&b, "a"), []);
    let customers = vec![Imported { customer: who("ann@example.org"), state: ImportState::Active }];
    let part = val(ConsulateOp::ImportAdmit(ImportAdmit { import: "00000000000000e1".into(), bot: MAIL.into(), part: 0, customers }));
    assert!(!t.w.st("a").admits_by_itself(&part), "no vote opened it");
}

/// The block that opened the import is displaced: no seat lets anybody in on
/// its word, and once it stands again the list is still there.
#[test]
fn a_displaced_vote_lets_nobody_in() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    let without = t.w.st("a").chain.blocks.clone();
    t.w.st("c").cmd_approve(ProposalId(id), None).expect("signs");
    t.talk();
    assert!(open_import(&t.w.st("a").chain.consulate.group, MAIL).is_some());
    let part = {
        let now = t.w.now + 1;
        t.w.st("a").bots_admit(now);
        t.w.st("a").proposals.values().find(|p| op_of(p) == "import_admit").expect("drafted").payload.clone()
    };
    for s in &mut t.w.seats {
        s.st.adopt_chain(without.clone());
        s.st.chain.lock.outbox.clear();
        assert!(!s.st.admits_by_itself(&part), "{}", s.name);
    }
    assert!(!t.has("a", "ann@example.org"));
}

/// A switch drops the vote on a list whose parts came in halfway: no part is
/// put up, signed or applied any more, not even by a member's own yes. The
/// same vote on the other branch lets all of them in, each once.
#[test]
fn a_switch_during_an_import_lets_no_part_in() {
    let (mut t, _) = Town::served();
    let list = super::door::export(150, 10);
    t.w.st("b").bots_put_list(BOT, &serde_json::to_vec(&list).expect("json")).expect("kept");
    t.live(5);
    let import = "00000000000000e1".to_string();
    let vote = val(ConsulateOp::ImportSet(ImportSet { import, bot: BOT.into(), digest: list.digest.clone(), count: 150 }));
    let without = t.w.st("a").chain.blocks.clone();
    let before = customers(&t.w.st("a").chain.consulate.group).len();
    t.w.commit(vote.clone());
    let parts = |t: &mut Town| open_import(&t.w.st("a").chain.consulate.group, BOT).map(|(_, parts)| parts.len());
    for _ in 0..600 {
        if parts(&mut t) != Some(0) {
            break;
        }
        t.live(1);
    }
    assert_eq!(parts(&mut t), Some(1), "halfway");
    // the second is put up and has one signature
    let now = t.w.now + 1;
    t.w.st("b").bots_admit(now);
    let is_open = |p: &ProposalRecord| op_of(p) == "import_admit" && p.state == ProposalState::Proposed;
    let (card, part) = t.w.st("b").proposals.iter().find(|(_, p)| is_open(p)).map(|(id, p)| (*id, p.payload.clone())).expect("put up");
    let keys = ["a", "c"].map(|name| t.w.st(name).identity_sk.take());
    t.talk();
    for (name, key) in ["a", "c"].into_iter().zip(keys) {
        t.w.st(name).identity_sk = key;
        assert!(t.w.st(name).proposals.get(&card).is_some_and(is_open), "{name} has the card");
    }
    assert_eq!(parts(&mut t), Some(1), "one signature is not enough");

    t.displace(&without);
    let count = |t: &mut Town, name: &str| customers(&t.w.st(name).chain.consulate.group).len();
    for name in ABC {
        assert!(open_import(&t.w.st(name).chain.consulate.group, BOT).is_none(), "{name}");
        assert_eq!(count(&mut t, name), before, "{name}: the first part went with the vote");
        assert!(!t.w.st(name).admits_by_itself(&part), "{name}");
    }
    for name in ["a", "c"] {
        assert!(t.w.st(name).cmd_approve(ProposalId(card), None).is_err(), "{name}: a member's yes changes nothing");
    }
    t.live(200);
    for name in ABC {
        assert_eq!(count(&mut t, name), before, "{name}");
        let open: Vec<u64> = t.w.st(name).proposals.iter().filter(|(_, p)| is_open(p)).map(|(id, _)| *id).collect();
        assert_eq!(open, [card], "{name}: no other part is put up, and this one asks for a no");
    }
    // sealed all the same, it lets nobody in
    t.w.commit(part);
    t.live(3);
    for name in ABC {
        assert_eq!(count(&mut t, name), before, "{name}");
    }

    t.w.commit(vote);
    t.live(200);
    for name in ABC {
        assert!(open_import(&t.w.st(name).chain.consulate.group, BOT).is_none(), "{name}");
        assert_eq!(count(&mut t, name), before + 150, "{name}");
    }
}

/// The block that let them in is displaced after the list was no longer named:
/// it is still here, and the seats let them in again.
#[test]
fn a_displaced_part_is_put_up_again() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    let root = t.list_of("a");
    t.signs("c", id);
    let without = t.w.st("a").chain.blocks.clone();
    t.live(10);
    assert!(t.has("a", "ann@example.org"));
    // older than a day already, as after a long vote
    t.w.now += 2 * DAY;
    t.meet();
    t.run(62);
    assert!(t.life("a", &root).is_some(), "no import names it, and it stays a while");
    t.displace(&without);
    t.live(200);
    assert!(t.has("a", "ann@example.org"));
}

/// The same mail is not voted twice by two members who both thought of it.
#[test]
fn the_same_text_is_not_sent_twice() {
    let (mut t, mut b) = Town::served();
    let say = |text: &str| Command::ConsulateReply { customer: person(1), closes: vec![], text: Some(text.into()), files: vec![], valid_secs: None };
    // longer than what the index holds of it
    let long = "Your order is ready. ".repeat(200);
    let other = format!("{long}!");
    let Ok(Told::Proposed { id, .. }) = t.ask("b", Caller::Seat, say(&long)) else { panic!("a card") };
    t.live(5);
    assert_eq!(no(&t.ask("a", Caller::Seat, say(&long))), Why::VoteOpen);
    t.ask("a", Caller::Seat, say(&other)).expect("another text");
    t.live(5);
    t.signs("c", id.0);
    t.live(5);
    assert_eq!(no(&t.ask("a", Caller::Seat, say(&long))), Why::NoChange, "decided");
    t.gate();
    let version = molt_core::consulate::bots::replies(&t.w.st("a").chain.consulate.group).pop().expect("a reply").1.version;
    b.deliver(&mut t, "a", &version, 1).expect("sent");
    t.live(3);
    assert_eq!(no(&t.ask("c", Caller::Seat, say(&long))), Why::NoChange, "sent");
    let Ok(Told::Proposed { id, .. }) = t.ask("c", Caller::Seat, say("a third")) else { panic!("a card") };
    t.live(5);
    t.ask("c", Caller::Seat, Command::Withdraw { proposal: id, note: None }).expect("taken back");
    t.live(3);
    t.ask("a", Caller::Seat, say("a third")).expect("nothing of it was sent");
}

/// A list is what its digest says: other pieces under the same name, signed by
/// a member, change nothing of it.
#[test]
fn nobody_changes_a_list_after_the_vote() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("b", &["ann@example.org"]);
    t.signs("c", id);
    let set = open_import(&t.w.st("a").chain.consulate.group, MAIL).expect("open").0;
    let mut list = Export::of_addresses(OWN, &["eve@example.org".into()], &[1; 32], T0).expect("a list");
    list.digest.clone_from(&set.digest);
    let json = x(&serde_json::to_string(&list).expect("json"));
    // before b's in every order of the seats
    let mut l = ListPart { bot: MAIL.into(), digest: set.digest.clone(), part: 0, parts: 1, json, by: "a".into(), sig: String::new() };
    l.sig = t.w.sign("a", &l.signed_bytes(&t.w.rid()));
    t.put("a", vec![BotRecord::List(l)]).expect("kept");
    let eve = vec![Imported { customer: who("eve@example.org"), state: ImportState::Active }];
    let part = val(ConsulateOp::ImportAdmit(ImportAdmit { import: set.import, bot: MAIL.into(), part: 0, customers: eve }));
    assert_eq!(t.blocker(part.clone()), Some(Why::NotTheList));
    assert!(!t.w.st("a").admits_by_itself(&part), "one that is not of the list asks for a no");
    let shown = t.import("a").expect("open").addresses;
    assert_eq!(shown.iter().map(|a| a.address.as_str()).collect::<Vec<_>>(), ["ann@example.org"]);
    t.live(10);
    assert!(t.has("a", "ann@example.org") && !t.has("a", "eve@example.org"));
}

/// The seat that has not got the list signs nothing of it; the others go on.
#[test]
fn a_seat_without_the_list_signs_nothing() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let id = t.adds("a", &["ann@example.org"]);
    let root = t.list_of("a");
    t.signs("c", id);
    t.open("c").shelf.discard(&hash_of(&root));
    let set = open_import(&t.w.st("c").chain.consulate.group, MAIL).expect("open").0;
    let customers = vec![Imported { customer: who("ann@example.org"), state: ImportState::Active }];
    let part = val(ConsulateOp::ImportAdmit(ImportAdmit { import: set.import, bot: MAIL.into(), part: 0, customers }));
    assert_eq!(t.w.st("c").ext_sign_blocker(&part), Some(Why::ContentAwaited));
    assert!(t.w.st("c").admits_by_itself(&part), "its member can do nothing for it");
    assert!(t.import("c").is_some_and(|i| !i.held && i.step == ImportStep::Open && i.addresses.is_empty()));
    assert_eq!(no(&t.ask("c", Caller::Seat, add(&["zoe@example.org"]))), Why::VoteOpen, "it may still go on");
    t.live(10);
    assert!(t.has("c", "ann@example.org"));
}

/// A bot moves with all its customers by one vote.
#[test]
fn one_vote_takes_over_a_bots_customers() {
    let (mut t, _) = Town::served();
    let list = super::door::export(150, 10);
    t.w.st("b").bots_put_list(BOT, &serde_json::to_vec(&list).expect("json")).expect("kept");
    t.live(5);
    let set = ImportSet { import: "00000000000000e1".into(), bot: BOT.into(), digest: list.digest.clone(), count: 150 };
    let Ok(Told::Proposed { id, .. }) = t.st("b").propose_consulate(&ConsulateOp::ImportSet(set)) else { panic!("a card") };
    t.talk();
    let v = t.import("a").expect("shown");
    assert!(v.held && v.addresses.is_empty(), "no member sees a chat id");
    assert_eq!((v.blocked, v.known), (30, 0));
    t.signs("c", id.0);
    t.live(20);
    let group = &t.w.st("a").chain.consulate.group;
    assert!(open_import(group, BOT).is_none());
    let blocked = customers(group).values().filter(|(_, c)| c.state == CustomerState::Blocked).count();
    assert_eq!((customers(group).len(), blocked), (151, 30));
    assert_eq!(t.w.st("c").proposals.values().filter(|p| op_of(p) == "import_admit").count(), 3, "one card for each part");
}

/// A list says of each address whether it comes in blocked, and the voters read
/// it.
#[test]
fn the_card_shows_who_comes_in_blocked() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let mut list = Export::of_addresses(OWN, &["ann@example.org".into(), "bea@example.org".into()], &[3; 32], T0).expect("a list");
    list.customers[1].state = ImportState::Blocked;
    list.digest = list.computed_digest();
    t.w.st("b").bots_put_list(MAIL, &serde_json::to_vec(&list).expect("json")).expect("kept");
    t.live(5);
    let set = ImportSet { import: "00000000000000e1".into(), bot: MAIL.into(), digest: list.digest.clone(), count: 2 };
    t.st("b").propose_consulate(&ConsulateOp::ImportSet(set)).expect("a card");
    t.talk();
    for name in ABC {
        let v = t.import(name).expect("shown");
        let got: Vec<_> = v.addresses.iter().map(|a| (a.address.as_str(), a.state)).collect();
        assert_eq!(got, [("ann@example.org", None), ("bea@example.org", Some(ImportState::Blocked))], "{name}");
        assert_eq!((v.blocked, v.known), (1, 0), "{name}");
    }
}

/// A list `by` gave that no vote names; `sound`: its digest is right.
fn loose(t: &Town, by: &str, n: u32, of: &str, sound: bool) -> BotRecord {
    let salt = [n.to_be_bytes(); 8].concat().try_into().expect("32");
    let mut list = Export::of_addresses(OWN, &[of.to_string()], &salt, T0).expect("a list");
    if !sound {
        list.digest = hex::encode([n.to_be_bytes(); 8].concat());
    }
    let json = x(&serde_json::to_string(&list).expect("json"));
    piece(t, by, MAIL, &list.digest, (0, 1), json)
}

fn piece(t: &Town, by: &str, bot: &str, digest: &str, (part, parts): (u32, u32), json: ExtText) -> BotRecord {
    let mut l = ListPart { bot: bot.into(), digest: digest.into(), part, parts, json, by: by.into(), sig: String::new() };
    l.sig = t.w.sign(by, &l.signed_bytes(&t.w.rid()));
    BotRecord::List(l)
}

/// The most pieces one list has, each as long as it may be.
fn heavy(t: &Town, by: &str, n: u8) -> Vec<BotRecord> {
    (0..32).map(|part| piece(t, by, MAIL, &hex::encode([n; 32]), (part, 32), x(&"x".repeat(65_536)))).collect()
}

impl Town {
    /// How many lists `name` puts together for one look at everything.
    fn parsed_by_a_look(&mut self, b: &Bridge, name: &str) -> usize {
        LISTS_PARSED.set(0);
        let all = Command::ConsulateCustomers { bot: None, after: None, search: String::new() };
        self.ask(name, Caller::Seat, all).expect("the customers");
        self.ask(name, Caller::Seat, Command::ConsulateCustomer { customer: person(1) }).expect("one");
        self.told(b, name);
        LISTS_PARSED.get()
    }

    /// The pieces of `by` that `name` holds, and their lists.
    fn holds_of(&mut self, name: &str, by: &str) -> (usize, usize) {
        let of = |e: &super::super::super::bots::Entry| e.records().filter(|h| matches!(&h.rec, BotRecord::List(l) if l.by == by)).count();
        let held: Vec<usize> = self.open(name).shelf.roots().map(|(_, e)| of(e)).filter(|n| *n > 0).collect();
        (held.iter().sum(), held.len())
    }
}

/// A look at the customers puts no list together that was read before, a bad
/// one neither, and none of a bot whose bridge brings the names along.
#[test]
fn a_list_is_read_once() {
    let (mut t, b) = Town::mailing(&ABC, 2);
    let mut all: Vec<BotRecord> = (0..40).map(|n| loose(&t, "b", n, "ann@example.org", n % 2 == 0)).collect();
    let chats = super::door::export(3, 1);
    all.push(piece(&t, "b", BOT, &chats.digest, (0, 1), x(&serde_json::to_string(&chats).expect("json"))));
    LISTS_PARSED.set(0);
    t.send("b", "c", &all);
    t.run(62);
    assert_eq!(t.holds_of("c", "b"), (41, 41));
    assert!(LISTS_PARSED.get() <= 3 * 40, "each once at each seat: {}", LISTS_PARSED.get());
    assert_eq!(t.parsed_by_a_look(&b, "c"), 0);
    t.run(62);
    assert_eq!(t.parsed_by_a_look(&b, "c"), 0);
}

/// One seat has so much room for the lists of a bot, and a little more at the
/// others; a list a vote names always has a place.
#[test]
fn a_seats_lists_have_a_bound() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let mut put = 0;
    let why = loop {
        let more = heavy(&t, "b", put);
        match t.put("b", more) {
            Ok(()) => put += 1,
            Err(why) => break why,
        }
        assert!(put < 9, "no bound");
    };
    assert!(matches!(why, NotPut::Full(_)), "{why}");
    assert!(usize::from(put) * 32 * 65_536 <= OWN_BYTES && put > 0, "{put}");
    let again = heavy(&t, "b", 0);
    assert!(t.put("b", again).is_ok(), "it is here");
    for n in 0..6 {
        let more = heavy(&t, "b", 100 + n);
        t.send("b", "c", &more);
        t.skip(40);
    }
    let pieces = t.holds_of("c", "b").0;
    assert!(pieces * 65_536 <= TAKEN_BYTES && pieces * 65_536 >= OWN_BYTES, "{pieces}");
    let late = heavy(&t, "b", 200);
    t.send("b", "c", &late);
    assert_eq!(t.holds_of("c", "b").0, pieces);
    assert!(!t.open("c").full.is_empty());
    let named = hex::encode([200; 32]);
    t.w.commit(val(ConsulateOp::ImportSet(ImportSet { import: "00000000000000e1".into(), bot: MAIL.into(), digest: named, count: 1 })));
    t.run(3);
    assert!(t.open("c").full.keys().all(|(id, _)| *id != hash_of(&list_root(MAIL, &hex::encode([200; 32])))), "it is asked for again");
    t.skip(40);
    t.send("b", "c", &late);
    assert_eq!(t.holds_of("c", "b").0, pieces + 32);
    // another seat's room is its own
    let one = loose(&t, "a", 1, "ann@example.org", true);
    t.send("a", "c", &[one]);
    assert_eq!(t.holds_of("c", "a"), (1, 1));
}

/// Many small ones count as well.
#[test]
fn a_seat_gives_so_many_lists() {
    let (mut t, _) = Town::mailing(&ABC, 2);
    let all: Vec<BotRecord> = (0..2_060).map(|n| loose(&t, "b", n, "ann@example.org", false)).collect();
    for some in all.chunks(400) {
        t.send("b", "c", some);
        t.skip(40);
    }
    assert_eq!(t.holds_of("c", "b"), (2_048, 2_048));
}
