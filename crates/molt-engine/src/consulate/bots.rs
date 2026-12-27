// SPDX-License-Identifier: GPL-3.0-or-later

//! The members' commands on bots and customers
//! (`docs_archive/consulate/bots_and_customers.md`): each opens an ordinary card, but for the
//! hold, which one member may do at once.

use std::io::Read;

use molt_core::consulate::bots::{self, BotSet, BotState, CustomerLimits, CustomerSet, CustomerState, InviteEnd, InviteSet, Machine};
use molt_core::consulate::bridge::{code_hash, context_commitment};
use molt_core::consulate::desk::{Answers, INVITE_DEFAULT_SECS, INVITE_MAX_SECS, REPLY_DEFAULT_SECS};
use molt_core::consulate::door::REPLY_WAIT_MAX;
use molt_core::consulate::export::{person_of, Export};
use molt_core::consulate::{ConsulateOp, ConsulateRefusal, KeyText, VoidReason};
use molt_core::ext_store::ExtFile;
use molt_core::{Command, MoltError, Reply};
use zeroize::Zeroizing;

use super::files::{Beside, Slot};
use super::{next, refused};
use crate::ext_store::member_files::plain_file;
use crate::Envelope;

/// The largest file of a list: what fits in a list's records.
const LIST_BYTES_MAX: u64 = 2 * 1024 * 1024;

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, MoltError> {
    let mut b = Zeroizing::new([0u8; N]);
    getrandom::getrandom(b.as_mut_slice()).map_err(|e| MoltError::Engine(format!("os rng: {e}")))?;
    Ok(b)
}

/// The list in the file at `path`.
fn read_list(path: &std::path::Path) -> Result<Export, MoltError> {
    let (from, size) = plain_file(path)?;
    if size > LIST_BYTES_MAX {
        return Err(malformed(format!("list: at most {LIST_BYTES_MAX} bytes")));
    }
    let mut json = Vec::new();
    from.take(LIST_BYTES_MAX).read_to_end(&mut json).map_err(|e| malformed(format!("list: not readable: {e}")))?;
    Export::read(&json).map_err(|why| malformed(format!("list: {why}")))
}

fn malformed(why: String) -> MoltError {
    refused(ConsulateRefusal::Malformed(why))
}

fn void(why: VoidReason) -> MoltError {
    refused(ConsulateRefusal::Void(why))
}

impl crate::State {
    fn bot(&self, bot: &str) -> Result<BotSet, MoltError> {
        self.require_bots()?;
        bots::bot_of(&self.chain.consulate.group, bot).ok_or(void(VoidReason::UnknownBot))
    }

    /// [`molt_core::Command::ConsulateBotCreate`].
    pub(crate) fn cmd_consulate_bot_create(
        &mut self,
        provider: &str,
        account: &str,
        name: &str,
        machine: Option<Machine>,
    ) -> Result<Reply, MoltError> {
        self.require_bots()?;
        // the card is worth nothing without the secret
        self.desk()?;
        let secret = random::<32>()?;
        let bot = hex::encode(random::<8>()?.as_slice());
        let op = ConsulateOp::BotSet(BotSet {
            bot: bot.clone(),
            rev: 1,
            provider: provider.trim().to_string(),
            account: account.trim().to_string(),
            context: context_commitment(&secret),
            name: name.trim().to_string(),
            state: BotState::On,
            machine,
            past: Vec::new(),
        });
        let put_up = self.propose_consulate(&op)?;
        if let Err(why) = self.bots_give_secret(&bot, &secret) {
            if let Reply::Proposed { id, .. } = put_up {
                if let Err(error) = self.cmd_withdraw(id, None) {
                    tracing::warn!(bot, %error, "bot_card=stays_without_secret");
                }
            }
            return Err(why);
        }
        Ok(put_up)
    }

    /// [`molt_core::Command::ConsulateBotEdit`].
    pub(crate) fn cmd_consulate_bot_edit(
        &mut self,
        bot: &str,
        name: Option<String>,
        state: Option<BotState>,
        machine: Option<Machine>,
    ) -> Result<Reply, MoltError> {
        let cur = self.bot(bot)?;
        let machine = machine.or_else(|| cur.machine.clone());
        let new = BotSet {
            rev: next(cur.rev)?,
            name: name.map_or_else(|| cur.name.clone(), |n| n.trim().to_string()),
            state: state.unwrap_or(cur.state),
            past: cur.past_with(machine.as_ref()),
            machine,
            ..cur.clone()
        };
        if cur.state != BotState::Ended && (&new.name, new.state, &new.machine) == (&cur.name, cur.state, &cur.machine) {
            return Err(refused(ConsulateRefusal::NoChange));
        }
        self.propose_consulate(&ConsulateOp::BotSet(new))
    }

    /// [`molt_core::Command::ConsulateInviteCreate`].
    pub(crate) fn cmd_consulate_invite_create(
        &mut self,
        bot: &str,
        valid_secs: Option<u32>,
        second_vote: bool,
        limits: CustomerLimits,
    ) -> Result<Reply, MoltError> {
        let bot = self.bot(bot)?.bot;
        Self::sendable(limits.bytes)?;
        let secs = valid_secs.unwrap_or(INVITE_DEFAULT_SECS);
        if !(1..=INVITE_MAX_SECS).contains(&secs) {
            return Err(refused(ConsulateRefusal::Malformed(format!("valid_secs: 1 to {INVITE_MAX_SECS}"))));
        }
        let code = random::<32>()?;
        let set = InviteSet {
            invite: hex::encode(random::<8>()?.as_slice()),
            bot,
            code: code_hash(&code),
            until: self.presence_now().saturating_add(secs.into()),
            second_vote,
            limits,
        };
        self.propose_invite(KeyText(hex::encode(code.as_slice())), set)
    }

    /// [`molt_core::Command::ConsulateCustomersAdd`].
    pub(crate) fn cmd_consulate_customers_add(&mut self, bot: &str, addresses: &[String], people: &[String]) -> Result<Reply, MoltError> {
        let bot = self.bot(bot)?;
        if !addresses.is_empty() && bot.provider != "email" {
            return Err(malformed("addresses: only for an email bot".to_string()));
        }
        if !people.is_empty() && bot.provider != "teams" {
            return Err(malformed("people: only for a teams bot".to_string()));
        }
        let (salt, now) = (random::<32>()?, self.presence_now());
        let list = match bot.provider.as_str() {
            "email" => Export::of_addresses(&bot.account, addresses, &salt, now),
            "teams" => Export::of_people(&bot.account, people, &salt, now),
            _ => Err("this messenger takes no typed list".to_string()),
        };
        let list = list.map_err(malformed)?;
        if bot.provider == "teams" {
            let contexts: Vec<_> = people.iter().map(|l| person_of(&bot.account, l).ok().map(|p| p.0)).collect();
            let known: Vec<String> = self.bots_known(&bot, &contexts)?.iter().map(|n| (n + 1).to_string()).collect();
            if !known.is_empty() {
                return Err(malformed(format!("known already, leave out line {}", known.join(", "))));
            }
        }
        self.bots_put_up_list(&bot, hex::encode(random::<8>()?.as_slice()), &list)
    }

    /// [`molt_core::Command::ConsulateCustomersImport`]. The file is read off the
    /// actor; the command then comes again with what it says beside it.
    pub(crate) fn cmd_consulate_customers_import(&mut self, bot: &str, path: &str) -> Result<Reply, MoltError> {
        let to = self.bot(bot)?;
        if let Some(Beside::List(list)) = self.beside.take().and_then(|s| s.take()) {
            if (&list.provider, &list.account) != (&to.provider, &to.account) {
                // no value of the file: the call log keeps a refusal
                return Err(malformed("list: made for another bot".to_string()));
            }
            return self.bots_put_up_list(&to, hex::encode(random::<8>()?.as_slice()), &list);
        }
        if to.provider == "teams" {
            return Err(malformed("a teams bot's people are typed, not imported".to_string()));
        }
        self.desk()?;
        let from = molt_storage::expand_tilde(&self.host_path(path)?);
        let engine = self.cmd_tx.upgrade().ok_or_else(|| MoltError::Engine("the engine is shutting down".to_string()))?;
        let reply = self.deferred_reply.take().ok_or_else(|| MoltError::Engine("no reply channel".to_string()))?;
        let again = Command::ConsulateCustomersImport { bot: to.bot, path: path.to_string() };
        let (workspace, caller, by) = (self.session.active_workspace.clone(), self.caller, self.by.clone());
        tokio::spawn(async move {
            let read = tokio::task::spawn_blocking(move || read_list(&from)).await;
            match read.unwrap_or_else(|e| Err(MoltError::Engine(format!("list: {e}")))) {
                Ok(list) => {
                    let slot = Slot::default();
                    slot.put(Beside::List(Box::new(list)));
                    let env = Envelope { beside: Some(slot), caller, by, ..Envelope::internal_in(workspace, again, reply) };
                    // a closed engine drops the reply with it
                    let _ = engine.send(env).await;
                }
                Err(e) => drop(reply.send(Err(e))),
            }
        });
        Ok(Reply::Ack)
    }

    /// [`molt_core::Command::ConsulateInviteEnd`].
    pub(crate) fn cmd_consulate_invite_end(&mut self, invite: &str) -> Result<Reply, MoltError> {
        self.require_bots()?;
        self.propose_consulate(&ConsulateOp::InviteEnd(InviteEnd { invite: invite.to_string() }))
    }

    /// [`molt_core::Command::ConsulateCustomerSet`].
    pub(crate) fn cmd_consulate_customer_set(
        &mut self,
        customer: &str,
        state: Option<CustomerState>,
        limits: Option<CustomerLimits>,
    ) -> Result<Reply, MoltError> {
        self.require_bots()?;
        Self::sendable(limits.and_then(|l| l.bytes))?;
        let (_, cur) = bots::customer_of(&self.chain.consulate.group, customer).ok_or(void(VoidReason::UnknownCustomer))?;
        if cur.state == CustomerState::Ended {
            return Err(void(VoidReason::CustomerEnded));
        }
        let (state, limits) = (state.unwrap_or(cur.state), limits.unwrap_or(cur.limits));
        if (state, limits) == (cur.state, cur.limits) {
            return Err(refused(ConsulateRefusal::NoChange));
        }
        let back = cur.state == CustomerState::Blocked && state == CustomerState::Active;
        let gen = if back { next(cur.gen)? } else { cur.gen };
        self.propose_consulate(&ConsulateOp::CustomerSet(CustomerSet { rev: next(cur.rev)?, gen, state, limits, ..cur }))
    }

    /// [`molt_core::Command::ConsulateHold`].
    pub(crate) fn cmd_consulate_hold(&mut self, customer: &str, secs: u32) -> Result<Reply, MoltError> {
        self.require_bots()?;
        self.bots_hold(customer, (secs > 0).then_some(secs.into()))
    }

    /// [`molt_core::Command::ConsulateNote`].
    pub(crate) fn cmd_consulate_note(&mut self, customer: &str, text: &str) -> Result<Reply, MoltError> {
        self.require_bots()?;
        self.bots_note(customer, text.trim())
    }

    /// [`molt_core::Command::ConsulateReply`].
    pub(crate) fn cmd_consulate_reply(
        &mut self,
        customer: &str,
        closes: &[Answers],
        text: Option<String>,
        files: Vec<ExtFile>,
        valid_secs: Option<u32>,
    ) -> Result<Reply, MoltError> {
        self.require_bots()?;
        let secs = u64::from(valid_secs.unwrap_or(REPLY_DEFAULT_SECS));
        if !(1..=REPLY_WAIT_MAX).contains(&secs) {
            return Err(refused(ConsulateRefusal::Malformed(format!("valid_secs: 1 to {REPLY_WAIT_MAX}"))));
        }
        if closes.is_empty() {
            if !self.bots_reaches(customer) {
                return Err(malformed("they have not written yet".to_string()));
            }
            if let Some(why) = self.bots_said_before(customer, text.as_deref(), &files) {
                return Err(refused(why));
            }
        }
        let until = self.presence_now().saturating_add(secs);
        let events: Vec<_> = closes.iter().map(|c| (c.event.clone(), c.digest.clone())).collect();
        self.bots_answer(customer, &events, (text, files), until)
    }
}
