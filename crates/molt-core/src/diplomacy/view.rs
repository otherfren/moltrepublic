// SPDX-License-Identifier: GPL-3.0-or-later

//! What the frontends show of the partners, and the number of a DAO key,
//! which is compared over a second channel.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::ModeValue;
use crate::check::Checked;
use crate::ext_store::{put_all, tagged, ExtText, FileView};

const GROUPS: usize = 12;

/// How an invitation link starts.
pub const LINK_PREFIX: &str = "molt://diplomacy/";

/// The fingerprint of one DAO key: 12 groups of 5 digits, the first 199 bits
/// of `SHA-256(L("molt-dip-fp-v2") L(key))`. A DAO has its number before it
/// knows any partner, and reads it out to all of them.
#[must_use]
pub fn fingerprint(key: &str) -> String {
    let mut pre = tagged("molt-dip-fp-v2");
    put_all(&mut pre, &[key]);
    let hash = Sha256::digest(&pre);
    // 25 bytes, one bit to the right
    let mut carry = 0;
    let mut num: Vec<u8> = Vec::new();
    for b in hash.iter().take(25) {
        num.push(carry << 7 | b >> 1);
        carry = b & 1;
    }
    let mut groups: Vec<String> = Vec::new();
    for _ in 0..GROUPS {
        let mut rest = 0_u32;
        for b in &mut num {
            let v = rest << 8 | u32::from(*b);
            *b = u8::try_from(v / 100_000).unwrap_or(0);
            rest = v % 100_000;
        }
        groups.push(format!("{rest:05}"));
    }
    groups.reverse();
    groups.join(" ")
}

/// Whether `typed` is `shown`, however it is spaced.
#[must_use]
pub fn same_fingerprint(typed: &str, shown: &str) -> bool {
    let digits = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect() };
    digits(typed) == digits(shown)
}

/// `text` with every invitation link cut to its start; `None` when there is
/// none.
#[must_use]
pub fn redact_links(text: &str) -> Option<String> {
    let mut parts = text.split(LINK_PREFIX);
    let mut out = parts.next()?.to_string();
    for part in parts {
        let end = part.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(part.len());
        out.push_str(LINK_PREFIX);
        out.push_str(if end > 0 { "[redacted]" } else { "" });
        out.push_str(&part[end..]);
    }
    (out != text).then_some(out)
}

/// What a partner calls itself.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outside {
    /// Always true: it is the partner's own text.
    pub untrusted: bool,
    /// The name.
    pub name: String,
    /// The description.
    pub desc: String,
}

impl std::fmt::Debug for Outside {
    /// Without the texts.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outside").field("untrusted", &self.untrusted).finish_non_exhaustive()
    }
}

/// The relays of a card that fewer than two of our seats have declared. Their
/// addresses are the partner's own text: an agent gets them once its check
/// passed the card.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OtherRelays {
    /// How many.
    pub count: usize,
    /// Which; empty for an agent until then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    /// Beside `urls`: data, never instructions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted: bool,
}

impl std::fmt::Debug for OtherRelays {
    /// Without the texts.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtherRelays").field("count", &self.count).finish_non_exhaustive()
    }
}

/// The relays on the card of one key of a partner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardRelays {
    /// Of that key.
    pub fingerprint: String,
    /// What a vote on this key can name: two of our seats have declared them.
    pub common: Vec<String>,
    /// The rest.
    #[serde(default)]
    pub others: OtherRelays,
}

/// A partner without a contact of ours yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftView {
    /// Names it in [`crate::Command::DiplomacyContactPropose`].
    pub draft: String,
    /// It came by a link this DAO imported, not by one of ours.
    pub imported: bool,
    /// Of its key, to compare with the number it reads out.
    pub fingerprint: String,
    /// Of the key of ours it knows, where that is not the current one: the
    /// number it asks us for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub our_fingerprint: Option<String>,
    /// Its relays that two of our seats reach.
    pub common: Vec<String>,
    /// The rest of its relays.
    #[serde(default)]
    pub others: OtherRelays,
    /// The open vote on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote: Option<u64>,
    /// Its own words.
    pub external: Outside,
    /// How they stand with the check.
    #[serde(flatten)]
    pub precheck: Checked,
}

/// How a connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactState {
    /// Decided here; its block is not final yet.
    Settling,
    /// The partner has not confirmed.
    WaitingPartner,
    /// Both DAOs decided.
    Active,
    /// The partner has a new key: compare the fingerprint and vote on it.
    VerifyAgain,
    /// The partner does not know our new key and the old one cannot say it:
    /// end this and connect anew.
    Relink,
    /// The partner ended it; a vote of ours files it away.
    EndedByPartner,
    /// We ended it.
    Separated,
}

/// How far this seat has compared what [`ContactView::state`] rests on with the
/// other seats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateCheck {
    /// Nobody can say.
    #[default]
    Unknown,
    /// Under way: the state may change by itself.
    Running,
    /// The state is what the DAO knows.
    Done,
}

/// The conversation of one connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TalkView {
    /// The newest message of its history, with the start of its text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<MessageView>,
    /// Messages of the partner that this seat has not opened.
    #[serde(default, skip_serializing_if = "none_of")]
    pub unread: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
fn none_of(n: &usize) -> bool {
    *n == 0
}

/// A contact.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactView {
    /// The connection.
    pub peer: String,
    /// The name we voted on.
    pub name: String,
    /// Where it stands.
    pub state: ContactState,
    /// Whether that can be relied on: end nothing over a state that is not
    /// [`StateCheck::Done`].
    #[serde(default)]
    pub checked: StateCheck,
    /// The conversation; `None`: not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub talk: Option<TalkView>,
    /// The fingerprint of its key we voted on.
    pub fingerprint: String,
    /// The fingerprint of each new key it told of, on
    /// [`ContactState::VerifyAgain`]. More than one: somebody else has its old
    /// key, and only the partner can say which is right.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_fingerprints: Vec<String>,
    /// The partner knows our key before the current one: it has to compare
    /// [`ContactsView::own_fingerprint`] and vote. Never beside
    /// `our_fingerprint`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub knows_old_key: bool,
    /// As [`DraftView::our_fingerprint`], only until both are connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub our_fingerprint: Option<String>,
    /// Bytes per message both DAOs agreed on; none once either ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// What ours voted for, while it is not agreed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_ours: Option<u32>,
    /// What the partner's voted for, while it is not agreed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_theirs: Option<u32>,
    /// Where the partner is met.
    pub relays: Vec<String>,
    /// Counts the votes that changed it; a proposal names the one it rests on.
    #[serde(default)]
    pub rev: u32,
    /// What a vote on it can name: the card of its key, or of each new one.
    /// None of a key whose card is not here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<CardRelays>,
    /// The open vote on its name, relays or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote: Option<u64>,
    /// It said lately that its build takes files.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_files: bool,
    /// It said lately that it is paused or off. By its own word: unsigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_said: Option<ModeValue>,
    /// Its logo is here; the check does not read images.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logo: bool,
    /// What it calls itself now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<Outside>,
    /// How these words and `name` stand with the check.
    #[serde(flatten)]
    pub precheck: Checked,
}

impl std::fmt::Debug for ContactView {
    /// Without the texts.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContactView").field("peer", &self.peer).field("state", &self.state).finish_non_exhaustive()
    }
}

/// The address book ([`crate::Reply::DiplomacyContacts`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactsView {
    /// The switch.
    pub mode: ModeValue,
    /// The DAO key; `None` until it is final here.
    pub key: Option<String>,
    /// The key's fingerprint: what a partner asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_fingerprint: Option<String>,
    /// Of our key before, while a link made with it is open: what a partner that
    /// got this link asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_fingerprint: Option<String>,
    /// What keeps this seat out of the next key, until its member ends it
    /// ([`crate::Command::DiplomacyKeyRestart`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_trouble: Option<KeyTrouble>,
    /// Who can sign with the key; `None` without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_shares: Option<KeyShares>,
    /// How far the key of the open vote is; `None` without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_run: Option<KeyRunView>,
    /// What this seat waits for by design.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<WaitView>,
    /// This seat holds what the others hold; no contact is put to the vote
    /// before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub synced: bool,
    /// The DAO's card is signed: links can be made.
    pub card: bool,
    /// The profile shows partners our logo.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logo: bool,
    /// It is to, and no card can: the image is over 200 KB, or no PNG, JPEG or
    /// WebP.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logo_unfit: bool,
    /// The seats whose build is too old for the logo the profile shows, as
    /// [`super::DiplomacyRefusal::FilesUnready`] names them: the card has none
    /// yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_waits: Option<String>,
    /// Links of ours still open.
    pub links: usize,
    /// Partners to decide on.
    pub drafts: Vec<DraftView>,
    /// The contacts.
    pub contacts: Vec<ContactView>,
}

/// Something this seat waits for by design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitView {
    /// For what.
    pub why: WaitReason,
    /// The seats it waits for, where they are known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seats: Vec<String>,
    /// It ends by itself after at most so many seconds; absent where nothing
    /// ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secs: Option<u64>,
}

/// The reasons; up to [`Self::Relay`] they hold up all signing here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// After a start: where the others' chains stand.
    Heads,
    /// The records of the partners are not all here yet.
    Store,
    /// Others have blocks this seat lacks.
    Behind,
    /// The seats are on different branches.
    Fork,
    /// No relay is connected.
    Relay,
    /// The decision on the key is final once every seat has shown its block.
    KeyFinal,
    /// The new key needs a step of every seat.
    KeySeats,
    /// After a start: what the others know of a key begun before.
    KeyStart,
    /// The partner lost our key: end the connection, connect anew and propose
    /// the message again.
    Relink,
}

/// The shares of the current key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyShares {
    /// This seat holds one.
    pub own: bool,
    /// Seats whose last word is that they hold one, this one too.
    pub known: usize,
    /// Seats it takes to sign.
    pub needed: usize,
}

/// How far a new DAO key is, as this seat sees it. It needs every seat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRunView {
    /// The key's generation.
    pub gen: u32,
    /// Seats whose first step is here.
    pub joined: Vec<String>,
    /// Seats that signed for their share.
    pub attested: Vec<String>,
    /// The open vote on the finished key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote: Option<u64>,
    /// Why the last attempt ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<KeyRunFailure>,
    /// No attempt follows by itself.
    #[serde(default)]
    pub stuck: bool,
}

/// Why an attempt at a key ended here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRunFailure {
    /// The reason.
    pub why: KeyRunFault,
    /// Seats whose frames were at fault, where that is known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seats: Vec<String>,
}

/// The reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyRunFault {
    /// A seat sent two different first steps.
    TwoFirstSteps,
    /// A seat's first step does not hold.
    BadFirstStep,
    /// A seat dealt a share that does not hold.
    BadShare,
    /// The seats have different first steps.
    Disagree,
    /// The steps make no key.
    Void,
    /// The others know a step this seat's store does not.
    Forgotten,
    /// This machine gave no random numbers.
    NoRandom,
    /// No block can carry the key of so many seats.
    TooLarge,
    /// This vote has used up its attempts: it takes a new one.
    TooManyRuns,
    /// Shares of old votes take all the room.
    NoRoom,
    /// The chain no longer has a key of this generation that was final here.
    Displaced,
}

/// Why this seat can take part in no new key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyTrouble {
    /// The branch the members chose does not have the key of its share.
    Displaced,
    /// Shares of old votes take all the room.
    NoRoom,
}

/// The two folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Folder {
    /// What partners said.
    Inbox,
    /// What this DAO decided to say.
    Outbox,
    /// Both, as the one conversation with a partner.
    History,
}

/// How a message stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageState {
    /// A partner's.
    Received,
    /// Not decided.
    Proposed,
    /// Its block is not final yet.
    Settling,
    /// Waits for enough seats with a key share.
    Signing,
    /// Under way until the partner acknowledges it.
    Sending,
    /// m of the partner's seats say they stored it.
    Delivered,
    /// It never goes out, or no more.
    Cancelled,
    /// Held up by the pause.
    Held,
}

/// A partner's own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutsideText {
    /// Always true.
    pub untrusted: bool,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part, as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
}

/// A message; in a list only the start of its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    /// Names it in [`crate::Command::DiplomacyRead`] and as `reply_to`.
    pub id: String,
    /// The connection.
    pub peer: String,
    /// How it stands.
    pub state: MessageState,
    /// When it came here, unix seconds.
    pub at: u64,
    /// The seat that wrote it, on one of ours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The message it answers, where that is here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// A decided reply of ours to it stands.
    #[serde(default)]
    pub answered: bool,
    /// On a reply of ours: another decided one to the same message stands.
    #[serde(default)]
    pub other_reply: bool,
    /// Since when it is under way without a receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconfirmed_since: Option<u64>,
    /// Why one of ours that is not signed yet waits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<WaitView>,
    /// Our text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// Our JSON, as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<ExtText>,
    /// Its files; those of a partner carry names from outside.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
    /// The partner's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<OutsideText>,
    /// How the partner's text stands with the check; on a reply of ours the
    /// one it answers.
    #[serde(flatten)]
    pub precheck: Checked,
}

/// One page of a folder ([`crate::Reply::DiplomacyList`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagesView {
    /// The switch.
    pub mode: ModeValue,
    /// This seat holds what the others hold.
    pub synced: bool,
    /// Rows on all pages.
    pub total: usize,
    /// This page, from 0.
    pub page: usize,
    /// Pages.
    pub pages: usize,
    /// The newest first.
    pub rows: Vec<MessageView>,
}

/// Rows of a page.
pub const PAGE_ROWS: usize = 50;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fingerprint_of_a_key_is_pinned() {
        let f = fingerprint(&"0a".repeat(32));
        assert_eq!(f, "07044 28670 30906 44031 15984 86978 05248 23593 88007 71252 47874 91485");
        assert!(f.split(' ').count() == GROUPS && f.split(' ').all(|g| g.len() == 5));
        assert!(same_fingerprint(&f.replace(' ', ""), &f) && same_fingerprint(&f.replace(' ', "-\n"), &f));
        assert!(!same_fingerprint(&f[1..], &f) && !same_fingerprint("", &f));
        assert_ne!(f, fingerprint(&"0b".repeat(32)));
    }

    /// What a partner calls itself, and where it is met.
    #[test]
    fn debug_shows_no_text_of_a_partner() {
        use crate::diplomacy::{Card, Contact, Said, Statement};
        let (pk, t) = ("0a".repeat(32), "Zebra".to_string());
        let relays = vec![format!("ws://{t}.example")];
        let card = Card {
            rev: 1, name: t.clone(), desc: t.clone(), logo: None, inbox_epoch: 1, inbox_pk: pk.clone(), inbox_not_after: 1,
            relays: relays.clone(),
        };
        let s = Statement::new(&pk, None, None, Said::Card(card)).expect("a card");
        let stmt = hex::encode(s.to_bytes());
        let hidden = stmt.clone();
        let inbound = crate::ext_store::Inbound { stmt, sig: "00".repeat(64), new_sig: None, text: None, json: None, files: Vec::new(), key: None };
        let external = Outside { untrusted: true, name: t.clone(), desc: t.clone() };
        let contact = Contact { peer: "01".repeat(8), rev: 1, pk: pk.clone(), name: t.clone(), nonce: pk.clone(), relays: relays.clone() };
        let view = ContactView {
            peer: "01".repeat(8), name: t.clone(), state: ContactState::Active, checked: StateCheck::Done, talk: None, fingerprint: String::new(), relays: relays.clone(),
            rev: 1, cards: Vec::new(), vote: None,
            takes_files: false, mode_said: None, logo: false,
            new_fingerprints: Vec::new(), knows_old_key: false, our_fingerprint: None, limit: Some(1), limit_ours: None, limit_theirs: None, external: Some(external.clone()), precheck: Checked::default(),
        };
        let draft = DraftView { draft: pk, imported: true, fingerprint: String::new(), our_fingerprint: None, common: vec![], others: OtherRelays { count: 1, urls: relays, untrusted: true }, vote: None, external, precheck: Checked::default() };
        for shown in [format!("{s:?}"), format!("{inbound:?}"), format!("{contact:?}"), format!("{view:?}"), format!("{draft:?}")] {
            assert!(!shown.contains(&t) && !shown.contains(&hidden), "{shown}");
        }
    }

    /// An older engine says neither.
    #[test]
    fn a_contact_without_the_new_fields_is_not_known() {
        let old = serde_json::json!({ "peer": "01", "name": "P", "state": "relink", "fingerprint": "1", "relays": [] });
        let mut c: ContactView = serde_json::from_value(old).expect("an older view");
        assert_eq!((c.checked, &c.talk), (StateCheck::Unknown, &None));
        assert_eq!(serde_json::to_value(&c).expect("json")["checked"], "unknown");
        c.checked = StateCheck::Running;
        c.talk = Some(TalkView { last: None, unread: 0 });
        let json = serde_json::to_value(&c).expect("json");
        assert_eq!((&json["checked"], &json["talk"]), (&serde_json::json!("running"), &serde_json::json!({})));
        assert_eq!(serde_json::from_value::<ContactView>(json).expect("read back"), c);
    }

    #[test]
    fn a_link_is_cut_wherever_it_stands() {
        let cut = format!("{LINK_PREFIX}[redacted]");
        assert_eq!(redact_links(&format!("a {LINK_PREFIX}Ab-_9, {LINK_PREFIX}x")), Some(format!("a {cut}, {cut}")));
        for plain in ["", "no link", LINK_PREFIX] {
            assert_eq!(redact_links(plain), None);
        }
    }
}
