// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of the customers' messages and of the replies. An upload names
//! no bot yet, so what a bridge brings counts against its machine, as the
//! event that names it does.

use molt_core::consulate::bots::{self, BotState};
use molt_core::consulate::door::{BridgeRefusal, Stop};
use molt_core::ext_store::bots::{BotRecord, EventRecord};
use molt_core::ext_store::{clean_file_name, ExtFile, ExtText};

use super::{hash_of, Bots, Told};
use crate::ext_store::files::{Attached, BlobAt};
use crate::State;

pub(super) fn event_files(e: &EventRecord) -> Option<Attached<'_>> {
    let m = &e.event;
    // the first half of a signature: the same at every door, and nobody
    // outside can work it out
    let a = Attached { group: &m.pk, ours: false, salt: m.sig.get(..64)?, files: &m.said.files };
    (!a.files.is_empty()).then_some(a)
}

/// The machine or the bot of a record pays for its files.
pub(super) fn attached(rec: &BotRecord) -> Option<Attached<'_>> {
    let a = match rec {
        BotRecord::Event(e) => return event_files(e),
        BotRecord::Reply(r) => Attached { group: &r.bot, ours: true, salt: &r.salt, files: &r.files },
        _ => return None,
    };
    (!a.files.is_empty()).then_some(a)
}

impl State {
    /// Whose files `key` brings; `None`: it runs no bot.
    pub(crate) fn bridge_brings_for(&self, key: &str) -> Option<String> {
        bots::bots_of_key(&self.chain.consulate.group, key).into_iter().find_map(|b| b.machine).map(|m| m.pk)
    }

    pub(super) fn bots_take_files_of(&self, group: &str) -> bool {
        let runs = |b: &bots::BotSet| b.bot == group || b.machine.as_ref().is_some_and(|m| m.pk == group);
        bots::bots(&self.chain.consulate.group).iter().any(|b| b.state != BotState::Ended && runs(b))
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
