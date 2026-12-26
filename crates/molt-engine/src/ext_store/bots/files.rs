// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of the customers' messages and of the replies. An upload names
//! no bot, so it counts against its API key; the event that names it takes it
//! over for the machine that signed.

use std::collections::BTreeSet;

use molt_core::consulate::bots::{self, BotState, CustomerState};
use molt_core::consulate::door::{BridgeRefusal, EventResult, Stop};
use molt_core::consulate::bridge::Event;
use molt_core::consulate::{ConsulateRefusal, VoidReason};
use molt_core::ext_store::bots::{BotRecord, ByMachine, EventRecord};
use molt_core::ext_store::{clean_file_name, ExtFile, ExtText};
use molt_core::MoltError;

use super::door::{not_put, FULL_SECS};
use super::{hash_of, Bots, Told};
use crate::check::verdict::FILE_NOT_PASSED;
use crate::ext_store::files::{Attached, BlobAt, Seed};
use crate::ext_store::NotPut;
use crate::State;

pub(super) fn event_files(e: &EventRecord) -> Option<Attached<'_>> {
    let m = &e.event;
    // the first half of a signature: the same at every door, and nobody
    // outside can work it out
    let a = Attached { group: &m.pk, ours: false, seed: Seed::Salt(m.sig.get(..64)?), files: &m.said.files };
    (!a.files.is_empty()).then_some(a)
}

/// The machine or the bot of a record pays for its files.
pub(super) fn attached(rec: &BotRecord) -> Option<Attached<'_>> {
    let a = match rec {
        BotRecord::Event(e) => return event_files(e),
        BotRecord::Reply(r) => Attached { group: &r.bot, ours: true, seed: Seed::Salt(&r.salt), files: &r.files },
        _ => return None,
    };
    (!a.files.is_empty()).then_some(a)
}

impl State {
    /// Whether `key` runs a bot.
    pub(crate) fn is_bridge(&self, key: &str) -> bool {
        !bots::bots_of_key(&self.chain.consulate.group, key).is_empty()
    }

    /// Takes the files `e` names out of what `key` brought. One its machine
    /// has no room for stays with the key, and the bridge comes again.
    pub(super) fn bridge_takes_files(&mut self, key: &str, e: &ByMachine<Event>) -> Told<Option<EventResult>> {
        let machines = bots::bots_of_key(&self.chain.consulate.group, key).into_iter().filter_map(|b| b.machine).map(|m| m.pk);
        let more = machines.collect::<BTreeSet<_>>().len() > 1;
        for f in &e.said.files {
            match self.ext_file_hand_over::<Bots>(key, &e.pk, f, more) {
                Ok(()) => {}
                Err(NotPut::Full(_)) => return Ok(Some(EventResult::Limit { retry_after: FULL_SECS })),
                Err(why) => return Err(not_put(&why)),
            }
        }
        Ok(None)
    }

    pub(super) fn bots_take_files_of(&self, group: &str) -> bool {
        let runs = |b: &bots::BotSet| b.bot == group || b.machine.as_ref().is_some_and(|m| m.pk == group || m.key == group);
        bots::bots(&self.chain.consulate.group).iter().any(|b| b.state != BotState::Ended && runs(b))
    }

    /// The bot that pays for the files of a reply to `customer`, who is to get
    /// one.
    pub(crate) fn takes_replies(&self, customer: &str) -> Result<String, MoltError> {
        let (o, f) = self.bots_desk()?;
        let refused = |why| MoltError::Consulate(why);
        if !o.is_current() {
            return Err(refused(ConsulateRefusal::StoreBehind));
        }
        let (_, c) = f.g.customers.get(customer).ok_or(refused(ConsulateRefusal::Void(VoidReason::UnknownCustomer)))?;
        match c.state {
            CustomerState::Active => Ok(c.bot.clone()),
            CustomerState::Blocked => Err(refused(ConsulateRefusal::Void(VoidReason::CustomerBlocked))),
            CustomerState::Ended => Err(refused(ConsulateRefusal::Void(VoidReason::CustomerEnded))),
        }
    }

    /// File `sha256` of the message or reply `id`, if this caller may have it.
    pub(crate) fn customer_file(&self, id: &str, sha256: &str) -> Result<(ExtFile, BlobAt), MoltError> {
        let (o, _) = self.bots_desk()?;
        let root = hash_of(id);
        let e = o.shelf.root(&root).filter(|_| hex::encode(root) == id);
        let e = e.ok_or(MoltError::Consulate(ConsulateRefusal::RequestUnknown))?;
        let names = |rec: &BotRecord| attached(rec).is_some_and(|a| a.files.iter().any(|f| f.sha256 == sha256));
        let reads = |rec: &BotRecord| match rec {
            BotRecord::Event(_) => !self.content_checked(e, rec).withheld,
            BotRecord::Reply(r) => !self.quote_shut(&self.quotes_of(&r.customer), r.at, &root).0,
            _ => false,
        };
        let held = || e.records().filter(|h| !h.inert && names(&h.rec));
        if held().next().is_some() && !held().any(|h| reads(&h.rec)) {
            return Err(MoltError::Check(FILE_NOT_PASSED));
        }
        self.file_of(o, &root, |rec| names(rec) && reads(rec), sha256)
    }

    /// `GET /v1/bridge/actions/{id}/files/{sha256}`: while its text is given
    /// out. `again`: one under way goes on while seats are waited for.
    pub(crate) fn bridge_file(&mut self, key: &str, id: &str, sha256: &str, again: bool) -> Told<(ExtFile, BlobAt)> {
        let view = self.bridge_action(key, id)?;
        let file = view.files.into_iter().find(|f| f.sha256 == sha256).ok_or(BridgeRefusal::NotFound)?;
        if let Some(stop) = view.stop.filter(|s| !(again && matches!(s, Stop::Seats { .. }))) {
            return Err(BridgeRefusal::Stopped { stop });
        }
        let o = self.bots_open().ok_or(BridgeRefusal::NotSynced)?;
        let root = hash_of(id);
        let held = |h: &&crate::ext_store::shelf::Held<BotRecord>| matches!(h.rec, BotRecord::Reply(_));
        let rec = o.shelf.root(&root).and_then(|e| e.records().find(held)).ok_or(BridgeRefusal::NotFound)?.hash;
        // it was whole here when it was voted on: the seat fetches it again
        let at = self.ext_file_at::<Bots>(o, &root, &rec, sha256).ok_or(BridgeRefusal::NotSynced)?;
        Ok((ExtFile { name: ExtText(clean_file_name(&file.name.0)), ..file }, at))
    }
}
