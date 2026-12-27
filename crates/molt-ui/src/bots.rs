// SPDX-License-Identifier: GPL-3.0-or-later
//! The bots and their invitations on screen (`docs_archive/consulate/bots_and_customers.md`):
//! from the engine's views to the rows. Pure; the window wiring is
//! `actions/bots.rs`.

use molt_core::consulate::bots::{BotState, ImportState};
use molt_core::consulate::desk::{BotView, BotsView, ImportStep, ImportView, InviteView};
use molt_core::consulate::{KeyText, KeyView, KeysView};

use crate::consulate::{key_label_of, one_line, short};
use crate::customers::fill;
use crate::ext_files::size;
use crate::dialog::Dialogs;
use crate::i18n::Lexicon;
use crate::labels::stamp_label;

/// The messengers by their words and their names.
pub(crate) const PROVIDERS: [(&str, &str); 3] = [("telegram", "Telegram"), ("email", "E-Mail"), ("teams", "Microsoft Teams")];

pub(crate) const MAIL: &str = "email";

pub(crate) const TEAMS: &str = "teams";

/// How many of them a released bridge runs: the dialog offers these. 2 with a
/// MoltBridge that sends mail, 3 with one that has Teams.
pub(crate) const OFFERED: usize = 1;

/// A limit below this leaves hardly a file room.
const FILES_ROOM: u32 = 1_000_000;

/// A shown-once code, kept until the member closed its dialog.
pub(crate) struct Code {
    pub(crate) workspace: String,
    /// The bot's name.
    pub(crate) bot: String,
    /// Its messenger opens a link with the code.
    pub(crate) telegram: bool,
    pub(crate) code: KeyText,
}

/// The answer to one refresh; `None`: the read failed.
#[derive(Default)]
pub(crate) struct Views {
    pub(crate) bots: Option<BotsView>,
    pub(crate) keys: Option<KeysView>,
}

/// The pane's state between pushes.
#[derive(Default)]
pub(crate) struct BotsUi {
    pub(crate) workspace: String,
    pub(crate) lang: i32,
    pub(crate) bots: Option<BotsView>,
    pub(crate) keys: Option<KeysView>,
    pub(crate) failed: bool,
    pub(crate) asked: u64,
    pub(crate) landed: u64,
    pub(crate) dialogs: Dialogs,
    /// The bot or the invitation the open dialog is about.
    pub(crate) about: String,
    /// The keys the open dialog offers.
    pub(crate) key_ids: Vec<String>,
    pub(crate) codes: Vec<Code>,
    /// An invitation whose code is on its way.
    pub(crate) revealing: Option<String>,
}

/// An open invitation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invite {
    pub(crate) id: String,
    pub(crate) line: String,
    pub(crate) to_reveal: bool,
}

/// A list of customers put to the vote or being let in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Import {
    pub(crate) id: String,
    pub(crate) line: String,
    pub(crate) addresses: String,
    pub(crate) warns: bool,
}

/// A bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) name: String,
    /// Its messenger, the account there and how many customers it has.
    pub(crate) under: String,
    pub(crate) state: String,
    pub(crate) tone: i32,
    /// 0 on, 1 paused, 2 ended.
    pub(crate) phase: i32,
    pub(crate) bridge: String,
    /// When the bridge was last heard of.
    pub(crate) contact: String,
    /// How large a message with its files may be now.
    pub(crate) files: String,
    /// The key whose limit leaves files no room.
    pub(crate) raise: String,
    /// What this seat lacks.
    pub(crate) lacks: String,
    pub(crate) invites: Vec<Invite>,
    pub(crate) imports: Vec<Import>,
    /// Customers come by their address.
    pub(crate) mail: bool,
    /// They are people of an organisation.
    pub(crate) team: bool,
}

/// A messenger's name, or its word.
fn provider_name(word: &str) -> &str {
    PROVIDERS.iter().find(|p| p.0 == word).map_or(word, |p| p.1)
}

/// Name, messenger and account: two bots may share a name.
pub(crate) fn whole_name(b: &BotView) -> String {
    format!("{} · {} · {}", one_line(&b.name), provider_name(&b.provider), one_line(&b.account))
}

fn state_word(l: &Lexicon, b: &BotView) -> (String, i32, i32) {
    match b.state {
        BotState::Ended => (l.bc_ended.into(), 0, 2),
        BotState::Paused => (l.bo_paused.into(), 1, 1),
        BotState::On if b.rests => (l.bo_rests.into(), 1, 0),
        BotState::On if b.machine.is_none() => (l.bo_no_bridge.into(), 1, 0),
        BotState::On => (l.bo_on.into(), 3, 0),
    }
}

fn invite(l: &Lexicon, i: &InviteView) -> Invite {
    let mut line = vec![short(&i.invite), fill(l.bo_n_until, &stamp_label(i.until))];
    if i.second_vote {
        line.push(l.bo_second_short.into());
    }
    Invite { id: i.invite.clone(), line: line.join(" · "), to_reveal: i.to_reveal }
}

/// Everybody of a list, one per line, or how many need a look where nobody is
/// shown; and whether somebody does.
pub(crate) fn listed(l: &Lexicon, i: &ImportView) -> (String, bool) {
    if !i.held {
        return (l.bo_im_away.into(), true);
    }
    let line = |who: &str, known: bool, state: Option<ImportState>| match (known, state) {
        (true, Some(ImportState::Blocked)) => fill(l.bo_im_known_blocked, who),
        (true, _) => fill(l.bo_im_known, who),
        (false, Some(ImportState::Blocked)) => fill(l.bo_im_blocked, who),
        (false, _) => who.to_string(),
    };
    if i.addresses.is_empty() && i.people.is_empty() {
        let counts = [(l.bo_im_blocked_n, i.blocked), (l.bo_im_known_n, i.known)];
        let lines: Vec<String> = counts.iter().filter(|(_, n)| *n > 0).map(|(word, n)| fill(word, &n.to_string())).collect();
        return (lines.join("\n"), !lines.is_empty());
    }
    let warns = i.addresses.iter().any(|a| a.known || a.state.is_some()) || i.people.iter().any(|p| p.known || p.state.is_some());
    let mut lines: Vec<String> = i.addresses.iter().map(|a| line(&one_line(&a.address), a.known, a.state)).collect();
    if !i.people.is_empty() {
        lines.push(l.bo_im_names.into());
    }
    // the id first: a name could end in another one
    lines.extend(i.people.iter().map(|p| {
        let id = p.id.clone().unwrap_or_else(|| short(&p.customer));
        let user = p.username.as_ref().map(|u| format!("@{}", one_line(u)));
        let who: Vec<String> = [Some(id), Some(one_line(&p.name)), user].into_iter().flatten().filter(|w| !w.is_empty()).collect();
        line(&who.join(" · "), p.known, p.state)
    }));
    (lines.join("\n"), warns)
}

fn import(l: &Lexicon, i: &ImportView) -> Import {
    let step = match i.step {
        ImportStep::Voting => l.bo_im_voting,
        ImportStep::Open => l.bo_im_open,
        ImportStep::Stuck => l.bo_im_stuck,
    };
    let (addresses, warns) = listed(l, i);
    // one being let in names those who are in already
    let warns = warns && !(i.held && i.step == ImportStep::Open);
    Import { id: i.import.clone(), line: format!("{} · {step}", fill(l.bo_customers, &i.count.to_string())), addresses, warns }
}

impl BotsUi {
    pub(crate) fn lex(&self) -> Lexicon {
        Lexicon::of(self.lang)
    }

    /// Another republic: nothing of the one before stays but its codes, which
    /// wait until it is open again.
    pub(crate) fn enter(&mut self, workspace: &str) -> bool {
        if self.workspace == workspace {
            return false;
        }
        let codes = std::mem::take(&mut self.codes);
        *self = Self { workspace: workspace.to_string(), lang: self.lang, asked: self.asked, landed: self.asked, codes, ..Self::default() };
        true
    }

    /// Takes the answer to question `n`; an older one than the last is late.
    pub(crate) fn land(&mut self, n: u64, v: Views) -> bool {
        if n <= self.landed {
            return false;
        }
        self.landed = n;
        self.failed = v.bots.is_none();
        self.bots = v.bots.or(self.bots.take());
        self.keys = v.keys.or(self.keys.take());
        true
    }

    pub(crate) fn bot(&self, id: &str) -> Option<&BotView> {
        self.bots.iter().flat_map(|v| &v.bots).find(|b| b.bot == id)
    }

    fn key(&self, id: &str) -> Option<&KeyView> {
        self.keys.iter().flat_map(|v| &v.keys).find(|k| k.key == id)
    }

    /// The keys a bridge can use: their names, and their ids.
    pub(crate) fn key_choice(&self) -> (Vec<String>, Vec<String>) {
        self.keys.iter().flat_map(|v| &v.keys).filter(|k| !k.stopped).map(|k| (key_label_of(k), k.key.clone())).unzip()
    }

    /// The code to show: of this republic, the oldest.
    pub(crate) fn code(&self) -> Option<&Code> {
        self.codes.iter().find(|c| c.workspace == self.workspace)
    }

    pub(crate) fn rows(&self) -> Vec<Row> {
        let l = self.lex();
        let Some(v) = &self.bots else { return Vec::new() };
        let row = |b: &BotView| {
            let (state, tone, phase) = state_word(&l, b);
            let ended = phase == 2;
            let key = b.machine.as_ref().map(|m| self.key(&m.key).map_or_else(|| short(&m.key), key_label_of));
            let bridge = match (key, &b.machine) {
                (Some(key), Some(m)) if !ended => format!("{key} · {}", short(&m.pk)),
                _ => String::new(),
            };
            let contact = match b.last_contact {
                _ if ended || b.machine.is_none() => String::new(),
                None => l.bo_no_contact.into(),
                Some(c) => fill(if c.here { l.bo_contact } else { l.bo_contact_other }, &stamp_label(c.at)),
            };
            let key = b.machine.as_ref().filter(|_| !ended).and_then(|m| self.key(&m.key));
            let small = key.filter(|k| k.effective.bytes < FILES_ROOM);
            let files = if small.is_some() { l.bo_files_small } else { l.bo_files };
            let customers = fill(l.bo_customers, &b.customers.to_string());
            Row {
                id: b.bot.clone(),
                name: one_line(&b.name),
                under: format!("{} · {} · {customers}", provider_name(&b.provider), one_line(&b.account)),
                state,
                tone,
                phase,
                bridge,
                contact,
                files: key.map(|k| fill(files, &size(k.effective.bytes.into()))).unwrap_or_default(),
                raise: small.map(|k| k.key.clone()).unwrap_or_default(),
                lacks: if b.has_secret || ended { String::new() } else { l.bo_no_secret.into() },
                imports: v.imports.iter().filter(|i| i.bot == b.bot).map(|i| import(&l, i)).collect(),
                mail: b.provider == MAIL,
                team: b.provider == TEAMS,
                invites: v.invites.iter().filter(|i| i.bot == b.bot).map(|i| invite(&l, i)).collect(),
            }
        };
        v.bots.iter().map(row).collect()
    }
}
