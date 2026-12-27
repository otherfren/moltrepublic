// SPDX-License-Identifier: GPL-3.0-or-later
//! The bots' rows, without a window.

use molt_core::consulate::bots::{BotState, CustomerLimits, Machine};
use molt_core::consulate::bots::ImportState;
use molt_core::consulate::desk::{ImportAddress, ImportPerson, ImportStep, ImportView, InviteView, LastContact};
use molt_core::consulate::KeysView;

use super::customers::{bots, BOT};
use crate::bots::{BotsUi, Views};

pub(super) const KEY: &str = "5e1f00000000000a";
pub(super) const INVITE: &str = "0c0c0c0c0c0c0c0c";

pub(super) fn keys() -> KeysView {
    let limits = serde_json::json!({ "open": 5, "bytes": 65_536, "per_min": 5, "per_hour": 20, "polls_per_min": 60 });
    let mut large = limits.clone();
    large["bytes"] = 5_000_000.into();
    let none = serde_json::json!({ "open": null, "bytes": null, "per_min": null, "per_hour": null, "polls_per_min": null });
    serde_json::from_value(serde_json::json!({
        "mode": { "rev": 1, "value": "on", "off_rev": 0 },
        "settings": { "rev": 1, "limits": limits, "retention_secs": 86_400 },
        "keys": [{ "key": KEY, "desc": "Bot bridge", "rev": 1, "gen": 1, "limits": none, "effective": large, "stopped": false, "to_reveal": false }],
        "revoked": [],
    }))
    .expect("keys")
}

/// Two bots: the first has a bridge and an invitation, the second neither.
pub(super) fn views() -> Views {
    let mut v = bots(&["Desk", "Shop"]);
    v.bots[0].machine = Some(Machine { key: KEY.into(), pk: "0a".repeat(32) });
    v.bots[1].has_secret = false;
    v.invites = vec![InviteView { invite: INVITE.into(), bot: BOT.into(), until: 5, second_vote: true, limits: CustomerLimits::default(), to_reveal: true }];
    Views { bots: Some(v), keys: Some(keys()) }
}

/// A bot says what runs it, how large a message may be now and what is missing
/// here.
#[test]
fn a_bot_says_what_it_can_take() {
    let mut st = BotsUi { asked: 1, ..BotsUi::default() };
    assert!(st.land(1, views()) && !st.land(1, views()));
    let rows = st.rows();
    assert_eq!((rows[0].state.as_str(), rows[0].files.as_str(), rows[0].lacks.as_str()), ("Running", "A message with its files: up to 5 MB", ""));
    assert!(rows[0].bridge.starts_with("5e1f · Bot bridge · "), "{}", rows[0].bridge);
    assert_eq!((rows[0].invites.len(), rows[0].invites[0].to_reveal), (1, true));
    assert_eq!((rows[1].state.as_str(), rows[1].files.as_str()), ("No bridge yet", ""));
    assert!(!rows[1].lacks.is_empty() && rows[1].invites.is_empty());
    assert_eq!(rows[0].raise, "");
    if let Some(k) = st.keys.as_mut() {
        k.keys[0].effective.bytes = 65_536;
    }
    let small = &st.rows()[0];
    assert_eq!((small.files.as_str(), small.raise.as_str()), ("Files hardly fit: only 66 kB per message", KEY));
    if let Some(b) = st.bots.as_mut() {
        b.bots[1].state = BotState::Ended;
    }
    let ended = &st.rows()[1];
    assert_eq!((ended.phase, ended.files.as_str(), ended.lacks.as_str()), (2, "", ""));
    st.land(2, Views::default());
    assert!(st.failed && st.rows().len() == 2, "what was read stays");
}

/// When the bridge was last heard of: at this seat's door, or by the records
/// it made.
#[test]
fn a_bot_says_when_its_bridge_called() {
    let mut v = views();
    let b = v.bots.as_mut().expect("bots");
    b.bots[1].machine = b.bots[0].machine.clone();
    let at = 1_798_200_000;
    b.bots[0].last_contact = Some(LastContact { at, here: true });
    b.bots[1].last_contact = Some(LastContact { at, here: false });
    let mut st = BotsUi { asked: 1, ..BotsUi::default() };
    st.land(1, v);
    let when = crate::labels::stamp_label(at);
    let said: Vec<String> = st.rows().into_iter().map(|r| r.contact).collect();
    assert_eq!(said, [format!("Last contact: {when}"), format!("Last data from the bridge: {when}")]);
    for b in st.bots.iter_mut().flat_map(|v| &mut v.bots) {
        b.last_contact = None;
    }
    assert_eq!(st.rows()[0].contact, "No contact yet");
    if let Some(v) = st.bots.as_mut() {
        v.bots[0].machine = None;
        v.bots[1].state = BotState::Ended;
    }
    assert!(st.rows().iter().all(|r| r.contact.is_empty()), "nobody to hear of");
}

pub(super) fn list(step: ImportStep, held: bool, of: &[(&str, bool)]) -> ImportView {
    let addresses = of.iter().filter(|_| held).map(|(a, known)| ImportAddress { address: (*a).into(), known: *known, state: None }).collect();
    ImportView { import: "0e".repeat(8), bot: BOT.into(), count: 2, step, card: (step == ImportStep::Voting).then_some(7), held, blocked: 0, known: 0, addresses, people: vec![], withheld: false }
}

/// Members vote on every address, so none is left out.
#[test]
fn a_list_shows_every_address() {
    let mut v = views();
    let b = v.bots.as_mut().expect("bots");
    b.bots[0].provider = "email".into();
    let two = [("ann@example.org", false), ("bea@example.org", true)];
    b.imports = vec![list(ImportStep::Voting, true, &two), list(ImportStep::Voting, false, &two), list(ImportStep::Open, true, &two), list(ImportStep::Stuck, true, &two)];
    let mut st = BotsUi { asked: 1, ..BotsUi::default() };
    st.land(1, v);
    let row = st.rows().remove(0);
    let all = "ann@example.org\nbea@example.org (known already)";
    let got: Vec<_> = row.imports.iter().map(|i| (i.line.as_str(), i.addresses.as_str(), i.warns)).collect();
    assert!(row.mail && !st.rows()[1].mail);
    assert_eq!(got[..3], [
        ("customers: 2 · vote open", all, true),
        ("customers: 2 · vote open", "The list is not on this seat yet", true),
        ("customers: 2 · being let in", all, false),
    ]);
    assert!(got[3].0.contains("without the known ones") && got[3].2, "{got:?}");
}

/// Who comes in blocked is named, and counted where no address is shown.
#[test]
fn a_list_shows_who_comes_in_blocked() {
    let mut v = views();
    let b = v.bots.as_mut().expect("bots");
    let mut mail = list(ImportStep::Voting, true, &[("ann@example.org", false), ("bea@example.org", false), ("cy@example.org", true)]);
    mail.addresses[1].state = Some(ImportState::Blocked);
    mail.addresses[2].state = Some(ImportState::Blocked);
    let plain = ImportView { addresses: vec![], ..mail.clone() };
    b.imports = vec![mail, ImportView { blocked: 30, known: 2, ..plain.clone() }, plain];
    let mut st = BotsUi { asked: 1, ..BotsUi::default() };
    st.land(1, v);
    let row = st.rows().remove(0);
    let got: Vec<_> = row.imports.iter().map(|i| (i.addresses.as_str(), i.warns)).collect();
    assert_eq!(got, [
        ("ann@example.org\nbea@example.org (comes in blocked)\ncy@example.org (known already, comes in blocked)", true),
        ("come in blocked: 30\nknown already: 2", true),
        ("", false),
    ]);
}

/// Of people the voters see the name and, beside it, the id that counts.
#[test]
fn a_list_of_people_shows_name_and_id() {
    let id = "0c0c0c0c-0000-4000-8000-00000000000a";
    let ann = ImportPerson { customer: "0d".repeat(8), id: Some(id.into()), name: "Ann\nExample".into(), username: None, known: false, state: None };
    let zoe = ImportPerson { id: None, name: "Zoe".into(), username: Some("zoe_example".into()), state: Some(ImportState::Blocked), ..ann.clone() };
    let mut v = views();
    let b = v.bots.as_mut().expect("bots");
    b.bots[0].provider = "teams".into();
    let of = |people| ImportView { people, ..list(ImportStep::Voting, true, &[]) };
    b.imports = vec![of(vec![ann]), of(vec![zoe])];
    let mut st = BotsUi { asked: 1, ..BotsUi::default() };
    st.land(1, v);
    let row = st.rows().remove(0);
    let got: Vec<_> = row.imports.iter().map(|i| (i.addresses.as_str(), i.warns)).collect();
    let nameless = crate::consulate::short(&"0d".repeat(8));
    assert_eq!(got, [
        (format!("The names are the list's own, no proof\n{id} · Ann Example").as_str(), false),
        (format!("The names are the list's own, no proof\n{nameless} · Zoe · @zoe_example (comes in blocked)").as_str(), true),
    ]);
    assert!(row.team && !row.mail && !st.rows()[1].team);
}

/// Whatever an agent can do with bots and customers the window can, and it
/// does nothing an agent cannot.
#[test]
fn the_window_has_every_bot_command() {
    let commands = |src: &str| {
        let names = src.split("Command::").skip(1).filter_map(|s| s.split(|c: char| !c.is_alphanumeric()).next());
        names.filter(|n| ["ConsulateBot", "ConsulateInvite", "ConsulateCustomer", "ConsulateHold", "ConsulateNote", "ConsulateReply"].iter().any(|p| n.starts_with(p)))
            .map(str::to_string)
            .collect::<std::collections::BTreeSet<_>>()
    };
    let mcp = commands(include_str!("../../../molt-mcp/src/bots.rs"));
    let window = commands(concat!(include_str!("../actions/bots.rs"), include_str!("../actions/customers.rs")));
    assert!(mcp.len() >= 11, "{mcp:?}");
    assert_eq!(mcp, window);
}
