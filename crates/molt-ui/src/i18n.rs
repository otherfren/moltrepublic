// SPDX-License-Identifier: GPL-3.0-or-later
//! Localization (E2-E6): the `Strings` table for the Slint side, the
//! German renderings of engine-authored phrases (errors, headlines, run-log
//! shapes, transport/S3/Tor verdicts), and the honest English fallback for
//! anything unknown. Engine strings stay the stable keys.

use slint::ComponentHandle;

use crate::{AppWindow, Strings};

/// E3 (`i18n_error_codes_plan.md`): the wizard headline, localized BY
/// PHRASE — the engine's English phrase is the stable key (one inventory,
/// `molt_engine::known_headlines`, pinned producible engine-side). An
/// unknown phrase renders as itself: honest English fallback instead of
/// silence, and the coverage test below keeps the map complete.
pub(crate) fn localize_headline(lang: i32, phrase: &str) -> String {
    if lang != 1 || phrase.is_empty() {
        return phrase.to_string();
    }
    match phrase {
        "No shared relay" => "Kein gemeinsames Relay",
        "Clearnet dialing is off" => "Clearnet-Verbindungen sind aus",
        "Relay check running" => "Relay-Prüfung läuft",
        "No dialable relay" => "Kein wählbares Relay",
        "Relay not answering" => "Relay antwortet nicht",
        "No relay configured" => "Kein Relay konfiguriert",
        "No relay confirmed" => "Kein Relay bestätigt",
        "Tor cannot reach the relay" => "Tor erreicht das Relay nicht",
        "No answer in time" => "Keine Antwort rechtzeitig",
        "No relay took it" => "Kein Relay hat es angenommen",
        "Invite already used" => "Einladung bereits benutzt",
        "The founder ended it" => "Der Gründer hat es beendet",
        "The founder refused it" => "Der Gründer hat es abgelehnt",
        "Workspace already exists" => "Workspace existiert bereits",
        "Cannot decrypt the backup" => "Backup lässt sich nicht entschlüsseln",
        "Chain does not verify" => "Chain verifiziert nicht",
        "Backup carries no chain" => "Backup trägt keine Chain",
        "No seat in this roster" => "Kein Sitz in diesem Roster",
        "Workspace is open" => "Workspace ist geöffnet",
        "Cannot read the file" => "Datei lässt sich nicht lesen",
        "Backup file too big" => "Backup-Datei zu groß",
        "No backup in the bucket" => "Kein Backup im Bucket",
        "Download failed" => "Download fehlgeschlagen",
        other => return other.to_string(),
    }
    .to_string()
}

/// Why an open Consulate vote can no longer pass.
pub(crate) fn localize_consulate_moot(lang: i32, why: &str) -> String {
    use molt_core::consulate::{ConsulateRefusal as C, VoidReason as V};
    let all = [
        V::Stale, V::KeyChange, V::KeyReused, V::TooManyKeys, V::UnknownKey, V::Revoked, V::ModeChange, V::Off, V::Decided,
        V::BridgeKey, V::UnknownBot, V::BotEnded, V::BotChange, V::MachineKeyUsed, V::TooManyMachines, V::AccountTaken, V::TooManyBots, V::InviteKnown,
        V::UnknownInvite, V::InviteUsed, V::InviteEnded, V::TooManyInvites, V::UnknownCustomer, V::CustomerChange,
        V::CustomerActive, V::CustomerBlocked, V::CustomerEnded, V::TooManyCustomers, V::GenerationOver, V::ImportKnown,
        V::UnknownImport, V::ImportPart, V::CustomerKnown, V::GenerationAhead,
    ];
    match all.into_iter().map(C::Void).find(|r| lang == 1 && r.to_string() == why) {
        Some(r) => consulate_refusal_de(&r),
        None => why.to_string(),
    }
}

/// Why an open Diplomacy vote can no longer pass.
pub(crate) fn localize_diplomacy_moot(lang: i32, why: &str) -> String {
    use molt_core::diplomacy::{DiplomacyRefusal as D, VoidReason as V};
    let all = [
        V::Stale, V::Early, V::Off, V::BeforeOff, V::ModeChange, V::Compromised, V::OtherRun, V::KeyProof, V::KeyReused,
        V::UnknownContact, V::Separated, V::ContactChange, V::KeyTaken, V::TooManyContacts, V::Decided, V::UnknownMessage,
        V::Cancelled, V::NotSeparated, V::Deleted,
    ];
    match all.into_iter().map(D::Void).find(|r| lang == 1 && r.to_string() == why) {
        Some(r) => diplomacy_refusal_de(&r),
        None => why.to_string(),
    }
}

/// One Consulate refusal in German; a malformed payload keeps its field name.
fn consulate_refusal_de(r: &molt_core::consulate::ConsulateRefusal) -> String {
    use molt_core::consulate::{ConsulateRefusal as C, VoidReason as V};
    match r {
        C::UseConsulate => "eigene Befehle benutzen".into(),
        C::Malformed(t) => format!("ungültig: {t}"),
        C::NoChange => "nichts zu ändern".into(),
        C::VoteOpen => "Abstimmung läuft noch".into(),
        C::NoSecret => "kein Geheimnis hier - Schlüssel erneuern".into(),
        C::NoCode => "kein Code hier - neue Einladung anlegen".into(),
        C::KeysFile => "Schlüsseldatei nicht verfügbar".into(),
        C::StoreBehind => "wartet noch auf die Daten der anderen Mitglieder".into(),
        C::StoreComparing => "Speicher wird abgeglichen".into(),
        C::ListsMissing => "Listen anderer Mitglieder fehlen noch".into(),
        C::DraftOutdated => "Entwurf veraltet - neuen Entwurf erstellen".into(),
        C::RequestUnknown => "Anfrage nicht hier".into(),
        C::MessageUnknown => "Nachricht nicht hier".into(),
        C::Withdrawing => "Rückzug angefragt".into(),
        C::RequestClosed => "Anfrage geschlossen".into(),
        C::MessageClosed => "Nachricht geschlossen".into(),
        C::ContentAwaited => "Inhalt noch unterwegs".into(),
        C::VersionUnknown => "Fassung nicht hier".into(),
        C::KeyStopped => "Schlüssel hier gesperrt".into(),
        C::AboutUnknown => "Bezug nicht gefunden".into(),
        C::TooManyDrafts => "zu viele offene Entwürfe".into(),
        C::Undelivered => "frühere Antworten nicht zugestellt".into(),
        C::NothingAsks => "nichts hier verlangt das".into(),
        C::TooLate => "Zeit abgelaufen".into(),
        C::BotRests => "Bot nicht an".into(),
        C::KeyInUse => "Schlüssel hat noch Anfragen".into(),
        C::NotTheList => "nicht die exportierte Liste".into(),
        C::SentBefore => "nennt frühere Zustellung nicht".into(),
        C::StoreFull => "Speicher voll".into(),
        C::NotWritten => "nicht gespeichert".into(),
        C::FilesUnready(seats) => format!("noch keine Dateien - älterer Build: {seats}"),
        C::FilesAwaited => "Dateien noch unterwegs".into(),
        C::FileMissing => "Datei nicht hochgeladen".into(),
        C::Void(v) => match v {
            V::Stale => "überholt",
            V::KeyChange => "keine gültige Schlüsseländerung",
            V::KeyReused => "Schlüssel schon benutzt",
            V::TooManyKeys => "zu viele Schlüssel",
            V::UnknownKey => "unbekannter Schlüssel",
            V::Revoked => "Schlüssel widerrufen",
            V::ModeChange => "keine gültige Umschaltung",
            V::Off => "ausgeschaltet",
            V::Decided => "schon entschieden",
            V::BridgeKey => "Schlüssel einer Bridge",
            V::UnknownBot => "unbekannter Bot",
            V::BotEnded => "Bot beendet",
            V::BotChange => "keine gültige Bot-Änderung",
            V::MachineKeyUsed => "API-Schlüssel gehörte einer anderen Maschine",
            V::TooManyMachines => "zu viele Maschinen",
            V::AccountTaken => "Konto hat schon einen Bot",
            V::TooManyBots => "zu viele Bots",
            V::InviteKnown => "Einladung schon einmal benutzt",
            V::UnknownInvite => "unbekannte Einladung",
            V::InviteUsed => "Einladung eingelöst",
            V::InviteEnded => "Einladung beendet",
            V::TooManyInvites => "zu viele Einladungen",
            V::UnknownCustomer => "unbekannter Kunde",
            V::CustomerChange => "keine gültige Kundenänderung",
            V::CustomerActive => "schon Kunde",
            V::CustomerBlocked => "Kunde gesperrt",
            V::CustomerEnded => "Kunde beendet",
            V::TooManyCustomers => "zu viele Kunden",
            V::GenerationOver => "Generation des Kunden vorbei",
            V::ImportKnown => "Import-Id schon in Gebrauch",
            V::UnknownImport => "unbekannter Import",
            V::ImportPart => "kein Teil des Imports",
            V::CustomerKnown => "nennt bekannte Kunden",
            V::GenerationAhead => "Generation des Kunden noch nicht begonnen",
        }
        .into(),
    }
}

/// One Diplomacy refusal in German; a malformed payload keeps its field name.
fn diplomacy_refusal_de(r: &molt_core::diplomacy::DiplomacyRefusal) -> String {
    use molt_core::diplomacy::{DiplomacyRefusal as D, VoidReason as V};
    match r {
        D::UseDiplomacy => "eigene Befehle benutzen".into(),
        D::TooManySeats => "zu viele Sitze für einen Schlüssel".into(),
        D::NotOn => "pausiert oder ausgeschaltet".into(),
        D::NoKey => "noch kein DAO-Schlüssel".into(),
        D::NoProfile => "noch kein Profil".into(),
        D::NoCard => "Karte noch nicht signiert".into(),
        D::StoreBehind => "holt noch auf".into(),
        D::NotWritten => "nicht gespeichert".into(),
        D::FilesUnready(seats) => format!("noch keine Dateien - älterer Build: {seats}"),
        D::FilesAwaited => "Dateien noch unterwegs".into(),
        D::FileMissing => "Datei nicht hochgeladen".into(),
        D::PartnerTakesNoFiles => "Partner kann noch keine Dateien empfangen".into(),
        D::Full => "zu viele offen".into(),
        D::BadLink => "kein gültiger Link".into(),
        D::OwnLink => "eigener Link".into(),
        D::UnknownDraft => "unbekannter Entwurf".into(),
        D::NameNeeded => "dem Partner einen Namen geben".into(),
        D::Fingerprint => "nicht die Nummer des Partner-Schlüssels".into(),
        D::Changed => "der Kontakt hat sich inzwischen geändert".into(),
        D::NoCommonRelay => "kein gemeinsames Relay".into(),
        D::NoChange => "keine Änderung".into(),
        D::NotActive => "der Partner hat noch nicht zugestimmt".into(),
        D::EndedByPartner => "vom Partner beendet".into(),
        D::EndFirst => "der Partner hat diese Verbindung beendet: erst hier beenden, dann den Link öffnen".into(),
        D::Relink => "der Partner kennt unseren neuen Schlüssel nicht: diese Verbindung beenden, dann neu verbinden".into(),
        D::NoContent => "der Text ist noch nicht hier".into(),
        D::Undelivered => "zu viele unzugestellte Nachrichten".into(),
        D::OverLimit(n) => format!("über den vereinbarten {n} Bytes"),
        D::LimitMoved => "die Grenze hat sich geändert: neu vorschlagen".into(),
        D::ConfirmRestart => "ein Schlüssel aus den aufgegebenen Anteilen ist nie nutzbar: bestätigen".into(),
        D::Malformed(t) => format!("ungültig: {t}"),
        D::Void(v) => match v {
            V::Stale => "überholt",
            V::Early => "zu früh",
            V::Off => "ausgeschaltet",
            V::BeforeOff => "durch das Ausschalten abgebrochen",
            V::ModeChange => "keine gültige Umschaltung",
            V::Compromised => "Schlüssel kompromittiert",
            V::OtherRun => "anderer Schlüssellauf",
            V::KeyProof => "Schlüssel nicht belegt",
            V::KeyReused => "Schlüssel schon benutzt",
            V::UnknownContact => "unbekannter Kontakt",
            V::Separated => "Verbindung beendet",
            V::ContactChange => "keine gültige Kontaktänderung",
            V::KeyTaken => "Schlüssel schon vergeben",
            V::TooManyContacts => "zu viele Kontakte",
            V::Decided => "schon entschieden",
            V::UnknownMessage => "unbekannte Nachricht",
            V::Cancelled => "schon abgebrochen",
            V::NotSeparated => "Verbindung besteht noch",
            V::Deleted => "schon gelöscht",
        }
        .into(),
    }
}

/// One purse refusal in the active language; English keeps the MCP text
/// except the daemon and op words (U1).
fn localize_wallet_refusal(lang: i32, r: &molt_core::wallet::WalletRefusal) -> String {
    use molt_core::wallet::WalletRefusal as W;
    if lang != 1 {
        return match r {
            W::NoDaemon => "no node".into(),
            W::Checking => "asking the node".into(),
            W::Daemon(_) => Lexicon::en().wl_node_offline.into(),
            W::UseInit => Lexicon::en().wl_set_up.into(),
            W::Held(inner) => format!("{} - approval held", localize_wallet_refusal(lang, inner)),
            other => other.to_string(),
        };
    }
    match r {
        W::NotYet => "noch nicht verfügbar".into(),
        W::NoKeysFile => "keine Schlüsseldatei".into(),
        W::KeysIntact => "Schlüsseldatei ist intakt".into(),
        W::NotChain => "keine Chain-Republik".into(),
        W::Bounds => "braucht 2 <= m <= n-1".into(),
        W::InitExists => "schon eingerichtet".into(),
        W::InitPending => "Abstimmung läuft".into(),
        W::NoDaemon => "kein Node".into(),
        W::Checking => "Node wird gefragt".into(),
        W::Daemon(_) => Lexicon::de().wl_node_offline.into(),
        W::Birthday => "Starthöhe außerhalb des Bereichs".into(),
        W::Network => "anderes Netzwerk".into(),
        W::UnknownOp => "unbekannte Op".into(),
        W::UseInit => "über Kasse einrichten".into(),
        W::Held(inner) => format!("{} - Zustimmung vorgemerkt", localize_wallet_refusal(lang, inner)),
        W::Cancelled => "Einrichtung abgebrochen".into(),
        W::NoRun => "keine Einrichtung läuft".into(),
        W::RunActive => "Einrichtung läuft".into(),
        W::NotMine => "nicht das Ergebnis dieses Sitzes".into(),
        W::Rng => "kein Zufall".into(),
    }
}

/// One vault refusal in the active language (English = the MCP text,
/// except the bounds, which the UI says in plain words).
pub(crate) fn localize_vault_refusal(lang: i32, r: &molt_core::vault::VaultRefusal) -> String {
    use molt_core::vault::VaultRefusal as R;
    if lang != 1 {
        if matches!(r, R::Bounds) {
            return Lexicon::en().feat_vault_bounds.to_string();
        }
        if matches!(r, R::FewMembers) {
            return Lexicon::en().feat_vault_members.to_string();
        }
        return r.to_string();
    }
    match r {
        R::Bounds => Lexicon::de().feat_vault_bounds.to_string(),
        R::FewMembers => Lexicon::de().feat_vault_members.to_string(),
        R::NeedsNewerRepublic => "braucht eine neuere Republik".to_string(),
        R::NeedsNewerVersion(seat) => format!("braucht eine neuere Version: {seat}"),
        R::NotVerified => "nicht geprüft".to_string(),
        R::PayloadNotHeld => "Inhalt nicht hier".to_string(),
        R::NotTheReader => "nicht der Leser".to_string(),
        R::Frozen => "Auskunft gesperrt".to_string(),
        R::NoVault => "kein Vault".to_string(),
        R::NoVaultKey => "kein Vault-Schlüssel".to_string(),
        R::UseVaultSeal => "vault_seal benutzen".to_string(),
        R::TooLarge => "zu groß".to_string(),
        R::UnknownOp => "unbekannte Operation".to_string(),
        R::Stale => "veraltete Version".to_string(),
    }
}

/// E2 (`i18n_error_codes_plan.md`): render a [`MoltError`] in the ACTIVE
/// language. English stays the engine `Display` verbatim (MCP parity);
/// the German arms are authored here, compact, with engine-diagnostic
/// free-text tails carried through untouched. The match deliberately has
/// NO wildcard — a new variant fails compilation here until it gets a
/// German arm (the plan's coverage rule, in compiler form).
/// The two refusals of the dark Strict Order Mode (the chain lock).
fn strict_order_de(t: &str) -> &str {
    match t {
        "Strict Order Mode is not available in this build" => "Strenge Reihenfolge ist in diesem Build nicht verfügbar",
        "Strict Order Mode needs at least 2 approvals per decision" => {
            "Strenge Reihenfolge braucht mindestens 2 Zustimmungen pro Entscheidung"
        }
        "Strict Order Mode needs fewer approvals per decision than members" => {
            "Strenge Reihenfolge braucht weniger Zustimmungen pro Entscheidung als Mitglieder"
        }
        "Strict Order Mode waits for a pending restore" => "Strenge Reihenfolge wartet auf eine laufende Wiederherstellung",
        "this republic uses Strict Order Mode - needs a newer build" => {
            "diese Republik nutzt die Strenge Reihenfolge - braucht einen neueren Build"
        }
        other => other,
    }
}

/// A refusal reason in German: Strict Order Mode, or a feature gate
/// (`block-v2`, `height-rank`), naming the seat that holds it back.
pub(crate) fn refusal_de(t: &str) -> String {
    match t {
        "a seat runs an older build" => return "ein Sitz läuft mit einer älteren Version".to_string(),
        "needs block-v2" => return "braucht Blockformat v2".to_string(),
        "needs the consulate" => return "braucht das Konsulat".to_string(),
        "bots unavailable" => return "Bots nicht verfügbar".to_string(),
        "needs the Vault" => return "braucht den Vault".to_string(),
        "vault rotation unavailable" => return "dieser Build kann es noch nicht".to_string(),
        "vault rotation proof exceeds relay budget" => return "zu viele Mitglieder für ein Relay".to_string(),
        "a cut is open" => return "ein Checkpoint ist offen".to_string(),
        // a request's thread (engine `consulate/thread.rs`)
        "unknown request" => return "unbekannte Anfrage".to_string(),
        "request deleted" => return "Anfrage gelöscht".to_string(),
        "a restore is open" => return "eine Wiederherstellung ist offen".to_string(),
        _ => {}
    }
    if let Some(seats) = t.strip_suffix(" have not announced") {
        return format!("{seats} haben sich noch nicht gemeldet");
    }
    if let Some(seats) = t.strip_suffix(" run an older build") {
        return format!("{seats} laufen mit einer älteren Version");
    }
    if let Some(seat) = t.strip_suffix(" has not announced") {
        return format!("{seat} hat sich noch nicht gemeldet");
    }
    if let Some(seat) = t.strip_suffix(" runs an older build") {
        return format!("{seat} läuft mit einer älteren Version");
    }
    strict_order_de(t).to_string()
}

/// The engine's refusals of what the window asks of the check.
fn check_refusal_de(t: &str) -> &str {
    match t {
        "not saved, try again" => "nicht gespeichert, noch einmal versuchen",
        "no such text here" => "dieser Text ist hier nicht vorhanden",
        "being saved, try again" => "wird gerade gespeichert, noch einmal versuchen",
        "only a rejected or failed text is released or checked again" => {
            "nur ein abgelehnter oder fehlgeschlagener Text lässt sich freigeben oder erneut prüfen"
        }
        "what was shown has changed, look again" => "das Gezeigte hat sich geändert, bitte noch einmal ansehen",
        "this text waits for no check" => "dieser Text wartet auf keine Prüfung",
        t => t,
    }
}

pub(crate) fn localize_error(lang: i32, e: &molt_core::MoltError) -> String {
    use molt_core::consulate::{reply_refusal, ConsulateRefusal as C};
    use molt_core::MoltError as E;
    if let E::CannotSign(why) = e {
        if let Some(reason) = reply_refusal(why) {
            let mut text = if lang == 1 {
                format!("Stimme nicht signiert: {}", consulate_refusal_de(&reason))
            } else {
                format!("vote not signed: {reason}")
            };
            if reason == C::DraftOutdated {
                let l = Lexicon::of(lang);
                text.push_str(&format!(" ({} › {})", l.bc_title, l.bc_reply));
            }
            return text;
        }
    }
    if lang != 1 {
        if let E::Wallet(r) = e {
            return format!("purse: {}", localize_wallet_refusal(lang, r));
        }
        return e.to_string();
    }
    match e {
        E::UnknownProposal(id) => format!("Unbekannter Vorschlag #{}", id.0),
        E::NotGated(sf) => format!("{} ist ungated - nichts vorzuschlagen", sf.as_str()),
        E::BadPayload(t) => format!("Ungültige Payload: {}", refusal_de(t)),
        E::IndexBuilding { done, total } => {
            format!("Der Wiki-Index wird gebaut ({done} von {total} Dokumenten)")
        }
        E::WikiBasePending { have, size, .. } => {
            format!("Der Wissensstand wird geholt ({have} von {size} Bytes)")
        }
        E::VaultBasePending { have, size, .. } => {
            format!("Der Vault wird geholt ({have} von {size} Bytes)")
        }
        E::Vault(r) => format!("Vault: {}", localize_vault_refusal(lang, r)),
        E::Wallet(r) => format!("Kasse: {}", localize_wallet_refusal(lang, r)),
        E::Consulate(r) => format!("Konsulat: {}", consulate_refusal_de(r)),
        E::Diplomacy(r) => format!("Diplomatie: {}", diplomacy_refusal_de(r)),
        E::Check(t) => format!("Vorprüfung: {}", check_refusal_de(t)),
        E::FeatureDisabled(k) => format!("{k}: nicht aktiviert"),
        E::AgentSearchOff => "Agenten-Suche ist aus: [wiki] agent_search".to_string(),
        E::AlreadyTerminal(id, st) => format!("Vorschlag #{} ist bereits {st:?}", id.0),
        E::NotTheProposer(id) => format!("Vorschlag #{}: nur wer vorschlägt, zieht zurück", id.0),
        E::AlreadyApproved(id) => format!(
            "Vorschlag #{} trägt die Zustimmung dieses Nodes bereits - die übrigen Stimmen müssen von den Mitgliedern selbst kommen",
            id.0
        ),
        E::AlreadyDeclined(id) => format!("Vorschlag #{} trägt die Ablehnung dieses Mitglieds bereits", id.0),
        E::ChainLagging { peers_ahead, peer } => {
            format!("{peer} ist {peers_ahead} Block/Blöcke voraus - diese Stimme zählt nicht")
        }
        E::Branch(t) => format!("Zweig: {}", crate::branches::reason_de(t)),
        E::Settings(t) if t == "consulate.port: taken by mcp.port" => {
            "Einstellungen: consulate.port: von mcp.port belegt".to_string()
        }
        E::Settings(t) => match t.strip_prefix(crate::settings::CHANGED_ELSEWHERE) {
            Some(names) => format!("Einstellungen: nichts gespeichert, inzwischen anderswo geändert: {names}"),
            None => format!("Einstellungen: {t}"),
        },
        E::UnknownWorkspace(w) => format!("Unbekannter Workspace `{w}`"),
        E::OtherWorkspace => "Eine andere Republik ist offen".to_string(),
        E::WorkspaceBusy(t) => format!("Workspace ist belegt: {t}"),
        E::WorkspaceEncrypted(w) => format!("Workspace `{w}` ist versiegelt - erst entsiegeln"),
        E::Storage(t) => format!("Speicher: {t}"),
        E::UnknownView(sf, v) => format!("Surface {sf:?} hat keine Ansicht `{v}`"),
        E::UnknownMessage(id) => format!("Unbekannte Chat-Nachricht {id}"),
        E::UnknownThread(n) => format!("Unbekannter Thread `{n}`"),
        E::CannotSign(why) => format!("Stimme nicht signiert: {}", refusal_de(why)),
        E::ThreadClosed(n) => format!("Thread `{n}` ist geschlossen"),
        E::NoFile(id) => format!("Nachricht {id} trägt keine geteilte Datei"),
        E::FileUnavailable(id) => format!("Die geteilte Datei an {id} ist nicht mehr verfügbar"),
        E::FileExpired(id) => format!("Die geteilte Datei an {id} ist aus dem Aufbewahrungsfenster gealtert"),
        E::FileDeleted(id) => format!("Die geteilte Datei an {id} wurde per Abstimmung gelöscht"),
        E::ShareGone => "Die Datei fehlt hier - Abstimmung ablehnen oder zurückziehen".to_string(),
        E::NotYourFile(_) => "Nur wer die Datei geteilt hat, kann sie entfernen".to_string(),
        E::NotYourMessage(_) => "Nur wer die Nachricht geschrieben hat, kann sie löschen".to_string(),
        E::Restore(t) => format!("Restore: {t}"),
        E::Create(t) => format!("Gründung: {}", handle_err_de(t)),
        E::Join(t) => format!("Beitritt: {}", handle_err_de(t)),
        E::Recover(t) => format!("Recovery: {t}"),
        E::Poke(t) => format!(
            "Anstupsen: {}",
            match *t {
                "not enabled" => "nicht aktiviert",
                "cannot poke yourself" => "nicht dich selbst",
                "unknown member" => "unbekanntes Mitglied",
                other => other,
            }
        ),
        E::WikiExport(t) => format!(
            "Wiki-Export: {}",
            match *t {
                "a target directory is required" => "Zielordner fehlt",
                "an export is already running" => "läuft bereits",
                "the wiki is empty" => "Wiki ist leer",
                // the dialog's checkbox says "Prüfpaket beilegen" — the
                // refusal has to name the same thing the user just ticked
                "proof needs chain governance" => "Prüfpaket braucht Chain-Governance",
                "proof needs the genesis block" => "Prüfpaket braucht den Genesis-Block",
                other => other,
            }
        ),
        E::FilesExport(t) => format!(
            "Datei-Export: {}",
            match *t {
                "a target directory is required" => "Zielordner fehlt",
                "an export is already running" => "läuft bereits",
                "no file is complete on this node" => "keine Datei vollständig auf diesem Gerät",
                other => other,
            }
        ),
        E::OpenProposalsCap(n) => format!("{n} offene Vorschläge - auf eine Besiegelung warten"),
        E::Engine(t) => format!("Engine: {t}"),
        E::SeatEvicted => "Sitz anderswo wiederhergestellt - mit Link neu beitreten".to_string(),
        E::SeatRestoredElsewhere => "Sitz auf anderem Gerät wiederhergestellt".to_string(),
    }
}

/// A create/join refusal: the handle charset rule in German, anything
/// else carried through.
fn handle_err_de(t: &str) -> &str {
    if t == molt_engine::HANDLE_CHARSET_REFUSAL {
        "Name nur aus ASCII und ä ö ü ß"
    } else {
        t
    }
}

/// The one way an engine error becomes toast copy: ⚠ + the localized
/// rendering (E2). Reads the language off the window, so it must run on
/// the UI thread.
pub(crate) fn error_toast(ui: &AppWindow, e: &molt_core::MoltError) -> slint::SharedString {
    if matches!(e, molt_core::MoltError::OtherWorkspace) {
        // the window shows a republic that is not open any more
        ui.global::<crate::WikiState>().invoke_republic_moved();
    }
    format!("⚠ {}", localize_error(ui.get_lang_index(), e)).into()
}

/// The wiki pane's own refusals (E6): GUI-authored one-liners, localized
/// by phrase with the honest-English fallback. Pinned by a source scan
/// over `wiki.rs`, so a new `Err("…")` there goes red until it has an arm.
pub(crate) fn localize_wiki_err(lang: i32, e: &str) -> &str {
    if lang != 1 {
        return e;
    }
    match e {
        "unknown folder" => "unbekannter Ordner",
        "this document's ratified text is not loaded yet" => {
            "der ratifizierte Text dieses Dokuments ist noch nicht geladen"
        }
        "too deep" => "zu tief verschachtelt",
        "empty name" => "leerer Name",
        "no path separators" => "keine Pfadtrenner im Namen",
        "name not allowed" => "Name nicht erlaubt",
        "name already taken" => "Name schon vergeben",
        "unknown file" => "unbekannte Datei",
        "deleted" => "gelöscht",
        "into itself" => "nicht in sich selbst",
        "nothing to undo" => "nichts rückgängig zu machen",
        "folder not empty" => "Ordner nicht leer",
        "a draft has no base" => "ein Entwurf hat keine Basis",
        "the schema keeps its path" => "das Schema behält seinen Pfad",
        other => other,
    }
}

/// The header pill's transport reason (E6): engine-composed parts joined
/// with "; ", each a known phrase around a member name, a count or a
/// free-text error tail — localized part-wise; unknown tails ride verbatim.
pub(crate) fn localize_net_reason(lang: i32, reason: &str) -> String {
    if lang != 1 || reason.is_empty() {
        return reason.to_string();
    }
    let part_de = |part: &str| -> String {
        if let Some((m, r)) = part.strip_prefix("link to ").and_then(|r| r.split_once(": ")) {
            return format!("Verbindung zu {m}: {}", net_phrase_de(r));
        }
        if let Some((m, r)) = part.strip_prefix("sends to ").and_then(|r| r.split_once(": ")) {
            return format!("Zustellung an {m}: {}", net_phrase_de(r));
        }
        if let Some(why) = part.strip_prefix("relays: ") {
            return format!("Relays: {}", net_phrase_de(why));
        }
        if part == "catching up" {
            return "holt Verlauf nach".to_string();
        }
        if let Some(seats) = part.strip_prefix("behind: ") {
            return format!("im Rückstand bei: {seats}");
        }
        if let Some(seats) = part.strip_prefix("resend budget spent, owed: ") {
            return format!("Nachsende-Kontingent verbraucht, offen für: {seats}");
        }
        if let Some(n) = part.strip_suffix(" new messages unreadable") {
            return format!("{n} neue Nachrichten nicht lesbar");
        }
        net_phrase_de(part)
    };
    reason.split("; ").map(part_de).collect::<Vec<_>>().join("; ")
}

/// One inner transport phrase → German. Statics match by prefix (the
/// engine composes them with line continuations); free-text NetError
/// tails fall through verbatim.
fn net_phrase_de(p: &str) -> String {
    if let Some(n) = p
        .strip_prefix("no live relay connection (0 of ")
        .and_then(|r| r.strip_suffix(" up, reconnecting)"))
    {
        return format!("keine lebende Relay-Verbindung (0 von {n} erreichbar, verbinde neu)");
    }
    if p.starts_with("no relay channel") {
        return "kein Relay-Kanal - Relays dieser Republik unter Einstellungen prüfen".into();
    }
    if p.starts_with("offline: no queue credentials") {
        return "offline: keine Queue-Credentials auf der Platte - per Recovery-Link neu \
                beitreten"
            .into();
    }
    if p.starts_with("offline: no MLS group snapshot") {
        return "offline: kein MLS-Gruppen-Snapshot auf der Platte - per Recovery-Link neu \
                beitreten"
            .into();
    }
    if p.starts_with("offline: no mesh links") {
        return "offline: keine Mesh-Links auf der Platte - per Recovery-Link neu beitreten"
            .into();
    }
    if p.starts_with("offline: resuming the persisted mesh") {
        return "offline: das persistierte Mesh ließ sich nicht fortsetzen - nichts \
                erreicht die Peers"
            .into();
    }
    if let Some(tail) = p.strip_prefix("no relay accepted the subscription") {
        return format!("kein Relay nahm die Subscription an{tail}");
    }
    match p {
        "connecting" => "verbinde".into(),
        "inbound subscription ended - resubscribing" => {
            "Eingangs-Subscription endete - erneuere".into()
        }
        "deliveries keep going unacknowledged - still resending" => {
            "Zustellungen bleiben unbestätigt - sende weiter".into()
        }
        "not acknowledging deliveries - still resending" => {
            "bestätigt keine Zustellungen - sende weiter".into()
        }
        "no relay accepted the frame" => "kein Relay nahm den Frame an".into(),
        "no 445 subscription" => "keine 445-Subscription".into(),
        other => other.to_string(),
    }
}

/// The S3 verdicts (E6): "" / "testing" / "listing" / "ok" are machine
/// states the .slint switches on — they pass through untouched; only the
/// "error: {shell}: {tail}" form localizes. Tails ride verbatim.
pub(crate) fn localize_s3_verdict(lang: i32, v: &str) -> String {
    if lang != 1 {
        return v.to_string();
    }
    match v.strip_prefix("error: ") {
        Some(e) => format!("Fehler: {}", s3_error_de(e)),
        None => v.to_string(),
    }
}

/// One `S3Error` rendering → German: the five shells by prefix, per shell
/// the known payload phrases; everything unrecognized rides verbatim.
fn s3_error_de(e: &str) -> String {
    if let Some(t) = e.strip_prefix("endpoint: ") {
        return format!("Endpunkt: {}", s3_endpoint_de(t));
    }
    if let Some(t) = e.strip_prefix("connect: ") {
        return format!("Verbindung: {t}");
    }
    if let Some(t) = e.strip_prefix("tls: ") {
        return format!("TLS: {t}");
    }
    if let Some(t) = e.strip_prefix("protocol: ") {
        return format!("Protokoll: {t}");
    }
    if let Some((status, hint)) = e.strip_prefix("http ").and_then(|r| r.split_once(": ")) {
        return format!("HTTP {status}: {}", s3_hint_de(hint));
    }
    e.to_string()
}

fn s3_endpoint_de(t: &str) -> String {
    if let Some(p) = t.strip_prefix("bad port ") {
        return format!("ungültiger Port {p}");
    }
    if let Some(h) = t.strip_prefix("bad host ") {
        return format!("ungültiger Host {h}");
    }
    match t {
        "no endpoint configured" => "kein Endpunkt konfiguriert".into(),
        "no access key configured" => "kein Access-Key konfiguriert".into(),
        "no secret key configured" => "kein Secret-Key konfiguriert".into(),
        "no bucket configured" => "kein Bucket konfiguriert".into(),
        "no host in endpoint" => "kein Host im Endpunkt".into(),
        "unterminated [IPv6] literal" => "unabgeschlossenes [IPv6]-Literal".into(),
        other => other.to_string(),
    }
}

/// An HTTP-status hint → German. The engine may append " ({S3 code})" —
/// matched by prefix so the code rides along verbatim.
fn s3_hint_de(hint: &str) -> String {
    let map: [(&str, &str); 6] = [
        (
            "the local clock is too far from the server's - fix the system time",
            "die lokale Uhr weicht zu weit von der des Servers ab - Systemzeit korrigieren",
        ),
        (
            "bucket lives at another endpoint/region (redirect)",
            "der Bucket liegt an einem anderen Endpunkt/einer anderen Region (Redirect)",
        ),
        (
            "bad request - often a region mismatch for this endpoint",
            "Bad Request - oft ein Region-Mismatch für diesen Endpunkt",
        ),
        (
            "access denied - check access key and secret",
            "Zugriff verweigert - Access-Key und Secret prüfen",
        ),
        ("unexpected status", "unerwarteter Status"),
        ("bucket `", "Bucket `"),
    ];
    for (en, de) in map {
        if let Some(rest) = hint.strip_prefix(en) {
            let rest = if en == "bucket `" {
                match rest.strip_suffix("` not found") {
                    Some(b) => return format!("Bucket `{b}` nicht gefunden"),
                    None => rest,
                }
            } else {
                rest
            };
            return format!("{de}{rest}");
        }
    }
    hint.to_string()
}

/// The Tor probe's detail sentence (E6): the engine-/probe-authored
/// verdict phrases localize by prefix, the four TargetGap clauses get
/// their own arms, and rung tails (socket errors, hosts) ride verbatim.
pub(crate) fn localize_tor_detail(lang: i32, d: &str) -> String {
    if lang != 1 || d.is_empty() {
        return d.to_string();
    }
    if let Some(g) = d.strip_prefix("no circuit was proven - ") {
        return format!("kein Circuit bewiesen - {}", tor_gap_de(g));
    }
    if let Some(g) = d.strip_prefix("nothing about Tor could be established - ") {
        return format!("nichts über Tor feststellbar - {}", tor_gap_de(g));
    }
    if let Some(net) = d
        .strip_prefix("the configured anonymity network is ")
        .and_then(|r| r.strip_suffix(", not tor - nothing was sent"))
    {
        return format!("das konfigurierte Anonymitätsnetz ist {net}, nicht tor - nichts wurde gesendet");
    }
    if d == "the resolved transport does not route over Tor" {
        return "der aufgelöste Transport routet nicht über Tor".into();
    }
    if d == "Tor is not enabled - nothing was sent" {
        return "Tor ist nicht aktiv - nichts wurde gesendet".into();
    }
    if d.starts_with("nothing was routed through the proxy") {
        return "nichts lief durch den Proxy - kein Relay aus dem Pool war über Tor \
                erreichbar"
            .into();
    }
    if d.starts_with("no SOCKS proxy to probe") {
        return "kein SOCKS-Proxy zu prüfen und kein Relay, das dieser Knoten über \
                Tor wählen darf"
            .into();
    }
    d.to_string()
}

/// The four `TargetGap` clauses → German (pinned distinct, like the
/// English originals).
pub(crate) fn tor_gap_de(g: &str) -> String {
    match g {
        "no relay is configured" => "kein Relay konfiguriert".into(),
        "no relay is confirmed yet" => "noch kein Relay bestätigt".into(),
        "the confirmed relays need non-onion dialing, which is switched off" => {
            "die bestätigten Relays brauchen Nicht-Onion-Dialing, und das ist abgeschaltet".into()
        }
        "only local relays are configured, and those bypass Tor" => {
            "nur lokale Relays konfiguriert, und die umgehen Tor".into()
        }
        other => other.to_string(),
    }
}

/// The rejoiner's recovery status line (E6): three known note phrases and
/// the failure prefixes localize; free-text error tails ride verbatim.
pub(crate) fn localize_recover_note(lang: i32, n: &str) -> String {
    if lang != 1 {
        return n.to_string();
    }
    if let Some((what, rest)) = n.strip_prefix("waiting for ").and_then(|r| r.split_once(" since ")) {
        let what = match what {
            "the coordinator" => "den Koordinator".to_string(),
            "the Welcome" => "das Welcome".to_string(),
            "a relay" => "ein Relay".to_string(),
            "the chain anchor" => "den Chain-Anker".to_string(),
            w => match w.strip_prefix("the chain anchor ") {
                Some(count) => format!("den Chain-Anker {count}"),
                None => w.to_string(),
            },
        };
        return format!("warte auf {what} seit {rest}");
    }
    if let Some(p) = n.strip_prefix("asked again for anchor parts ") {
        return format!("fehlende Anker-Teile erneut angefordert: {p}");
    }
    if let Some(e) = n.strip_prefix("the anchor does not verify yet: ") {
        return format!("der Anker ist noch nicht prüfbar: {e}");
    }
    if let Some(p) = n.strip_prefix("checkpoint part ") {
        return format!("Checkpoint-Teil {p}");
    }
    if let Some(h) = n.strip_prefix("block ").and_then(|r| r.strip_suffix(" received")) {
        return format!("Block {h} empfangen");
    }
    if let Some(r) = n.strip_prefix("⚠ refused, maybe an earlier run: ") {
        return format!("⚠ abgelehnt, evtl. ein früherer Lauf: {r}");
    }
    if let Some(h) = n.strip_prefix("chain verified up to block ") {
        return format!("Kette geprüft bis Block {h}");
    }
    if let Some((range, why)) = n.strip_prefix("blocks ").and_then(|r| r.split_once(" do not verify yet: ")) {
        return format!("Blöcke {range} noch nicht prüfbar: {why}");
    }
    if let Some(v) = n.strip_prefix("coordinator runs ") {
        if v == "0.0.18 or older" {
            return "Koordinator läuft auf 0.0.18 oder älter".into();
        }
        return format!("Koordinator läuft auf {v}");
    }
    match n {
        "checkpoint received" => "Checkpoint empfangen".into(),
        "request sent - waiting for the coordinator" => {
            "Anfrage gesendet - warte auf den Koordinator".into()
        }
        "asked the coordinator again" => "Koordinator erneut gefragt".into(),
        "welcomed back" => "willkommen zurück".into(),
        "welcomed back - fetching the chain anchor" => {
            "willkommen zurück - hole den Chain-Anker".into()
        }
        other => other.to_string(),
    }
}

/// The rejoiner's recovery FAILURE line (E6): the wrapper prefixes
/// localize, the wrapped error rides verbatim.
pub(crate) fn localize_recover_failed(lang: i32, e: &str) -> String {
    // a cancel after the seal (review R2)
    if e.starts_with("already re-admitted") {
        return if lang == 1 {
            "Bereits wieder aufgenommen - neuen Link anfordern.".to_string()
        } else {
            "Already re-admitted - ask for a new link.".to_string()
        };
    }
    // a cancel after Ready, the seal unseen (F2)
    if e.starts_with("cancelled - the seat may already be re-admitted") {
        return if lang == 1 {
            "Abgebrochen - der Sitz ist vielleicht schon wieder aufgenommen.".to_string()
        } else {
            "Cancelled - the seat may already be re-admitted.".to_string()
        };
    }
    if lang != 1 {
        return e.to_string();
    }
    if let Some(t) = e.strip_prefix("recovery request: ") {
        return format!("Recovery-Anfrage: {t}");
    }
    if let Some(t) = e.strip_prefix("mls welcome: ") {
        return format!("MLS-Welcome: {t}");
    }
    e.to_string()
}

/// Match one engine log-shape (`molt_engine::LogShape` semantics: constant
/// parts in order, slots between them) against a line; returns the slot
/// values on a hit. The first part anchors the start, the last the end,
/// middles bind leftmost-in-order.
fn match_shape<'a>(parts: &[&str], line: &'a str) -> Option<Vec<&'a str>> {
    let rest = line.strip_prefix(parts[0])?;
    if parts.len() == 1 {
        return rest.is_empty().then(Vec::new);
    }
    let last = parts[parts.len() - 1];
    if !rest.ends_with(last) {
        return None;
    }
    let mut body = &rest[..rest.len() - last.len()];
    let mut slots = Vec::with_capacity(parts.len() - 1);
    for mid in &parts[1..parts.len() - 1] {
        let at = body.find(mid)?;
        slots.push(&body[..at]);
        body = &body[at + mid.len()..];
    }
    slots.push(body);
    Some(slots)
}

/// One run-log line → German (E5): the engine's shape inventory paired
/// with German constant parts (same slot count — pinned); slots (names,
/// counts, URLs, free-text errors) carry over verbatim, the tone glyph
/// survives, and an unmatched line renders as itself.
pub(crate) fn localize_log_line(lang: i32, line: &str) -> String {
    if lang != 1 {
        return line.to_string();
    }
    for (en, de) in LOG_SHAPES_DE {
        if let Some(slots) = match_shape(en, line) {
            let mut out = String::new();
            for (i, part) in de.iter().enumerate() {
                out.push_str(part);
                if let Some(s) = slots.get(i) {
                    out.push_str(&slot_de(s));
                }
            }
            return out;
        }
    }
    line.to_string()
}

/// Whole engine phrases a slot may carry (a founder's reason relayed to
/// the joiner), in German; the rest of the slot stays verbatim.
fn slot_de(slot: &str) -> String {
    const PHRASES: &[(&str, &str)] = &[(
        "this founding needs a newer build - update and use the link again",
        "Diese Gründung braucht eine neuere Version - aktualisieren und den Link erneut verwenden",
    )];
    PHRASES.iter().fold(slot.to_string(), |s, (en, de)| s.replace(en, de))
}

/// The German renderings, one pair per engine shape (set-equality with
/// `molt_engine::known_log_shapes()` is pinned by test). German arms
/// follow the compact-text rule and write "-" for the em dash.
pub(crate) static LOG_SHAPES_DE: &[(&[&str], &[&str])] = &[
    (
        &["→ restore started · way ", " · ", ""],
        &["→ Restore gestartet · Weg ", " · ", ""],
    ),
    (
        &["✓ chain verified · height ", " · ", "-of-", ""],
        &["✓ Chain verifiziert · Höhe ", " · ", "-von-", ""],
    ),
    (
        &["✓ backup from unix ", " (", " day(s) old) · workspace “", "” materialized"],
        &["✓ Backup von Unix ", " (", " Tag(e) alt) · Workspace “", "” materialisiert"],
    ),
    (
        &["→ the seed does not anchor this seat in the verified roster - knowledge-only restore"],
        &["→ der Seed verankert diesen Sitz nicht im verifizierten Roster - nur Wissen wird wiederhergestellt"],
    ),
    (
        &["→ knowledge restored - the workspace opens detached and reattaches automatically"],
        &["→ Wissen wiederhergestellt - der Workspace öffnet abgekoppelt und verbindet sich automatisch wieder"],
    ),
    (
        &["→ purse keys file damaged - view only"],
        &["→ Schlüsseldatei der Kasse beschädigt - nur Ansicht"],
    ),
    (&["✗ restore failed: ", ""], &["✗ Restore fehlgeschlagen: ", ""]),
    (&["→ fs: read ", ""], &["→ fs: lese ", ""]),
    (&["→ s3: list ", ""], &["→ s3: liste ", ""]),
    (&["→ s3: GET ", ""], &["→ s3: hole ", ""]),
    (&["↓ ", " of ", " bytes"], &["↓ ", " von ", " Bytes"]),
    (
        &["→ decrypting + validating the blob"],
        &["→ entschlüssle + validiere den Blob"],
    ),
    (
        &["→ staged · ", " chain block(s) await verification"],
        &["→ bereitgestellt · ", " Chain-Block/Blöcke warten auf Verifikation"],
    ),
    (
        &["→ ritual opened · ", " (founder) · ", "-of-", " · ", " invite(s) minted"],
        &["→ Ritual eröffnet · ", " (Gründer) · ", "-von-", " · ", " Einladung(en) erzeugt"],
    ),
    (
        &["→ SIMULATION - no real network in this build: this node signs for every member"],
        &["→ SIMULATION - kein echtes Netz in diesem Build: dieser Knoten signiert für jedes Mitglied"],
    ),
    (
        &["→ share each link off-band over a private channel - the ritual waits for the activations"],
        &["→ jeden Link off-band über einen privaten Kanal teilen - das Ritual wartet auf die Aktivierungen"],
    ),
    (
        &["✓ roster sealed by everyone · workspace created"],
        &["✓ Roster von allen versiegelt · Workspace erstellt"],
    ),
    (&["✗ founding failed: ", ""], &["✗ Gründung fehlgeschlagen: ", ""]),
    (&["✓ recovery phrase backed up"], &["✓ Recovery-Phrase gesichert"]),
    (
        &["⚠ the relay pool changed - minted invites still name the old relays; cancel and re-mint"],
        &["⚠ der Relay-Pool hat sich geändert - erzeugte Einladungen nennen noch die alten Relays; abbrechen und neu erzeugen"],
    ),
    (
        &["→ this node has ", " dialable relays; the invite and the Welcome carry the first ", " (pool order = priority - reorder in Settings)"],
        &["→ dieser Knoten hat ", " wählbare Relays; Einladung und Welcome tragen die ersten ", " (Pool-Reihenfolge = Priorität - unter Einstellungen umsortieren)"],
    ),
    (
        &["✗ ", " does not reach ", " of ", " pool relays - ", ""],
        &["✗ ", " erreicht ", " von ", " Pool-Relays nicht - ", ""],
    ),
    (
        &["⚠ ", " landed on ", " of ", " relays - ", ""],
        &["⚠ ", " landete auf ", " von ", " Relays - ", ""],
    ),
    (
        &["✓ direct mesh established · ", " peer(s)"],
        &["✓ direktes Mesh steht · ", " Peer(s)"],
    ),
    (
        &["→ the group is born · welcomes sent to every member"],
        &["→ die Gruppe ist geboren · Welcomes an alle Mitglieder gesendet"],
    ),
    (
        &["✗ invite ", ": a second activation did not verify - ignored"],
        &["✗ Einladung ", ": eine zweite Aktivierung verifizierte nicht - ignoriert"],
    ),
    (
        &["✗ invite ", ": the group already formed around the first activation - cancel and re-mint to let ", " back in"],
        &["✗ Einladung ", ": die Gruppe hat sich um die erste Aktivierung gebildet - abbrechen und neu erzeugen, um ", " wieder hereinzulassen"],
    ),
    (
        &["✗ invite ", " was activated a second time (by ", ") - that link is spent, they need an unused one"],
        &["✗ Einladung ", " wurde ein zweites Mal aktiviert (durch ", ") - dieser Link ist verbraucht, ein unbenutzter ist nötig"],
    ),
    (
        &["· invite ", " activated by ", " - checking"],
        &["· Einladung ", " aktiviert durch ", " - prüfe"],
    ),
    (
        &["✗ invite ", ": the request claims a transport key it did not sign with - refused"],
        &["✗ Einladung ", ": die Anfrage nennt einen Transport-Schlüssel, mit dem sie nicht signiert hat - abgelehnt"],
    ),
    (
        &["✗ invite ", ": the ticket code does not match - refused (wrong, edited or foreign link)"],
        &["✗ Einladung ", ": der Ticket-Code passt nicht - abgelehnt (falscher, veränderter oder fremder Link)"],
    ),
    (
        &["✗ invite ", ": malformed transport key (", ") - refused, the ticket stays usable"],
        &["✗ Einladung ", ": fehlgeformter Transport-Schlüssel (", ") - abgelehnt, das Ticket bleibt nutzbar"],
    ),
    (
        &["✗ invite ", ": the handle may contain only ASCII and ä ö ü ß - refused, the ticket stays usable"],
        &["✗ Einladung ", ": Name nur aus ASCII und ä ö ü ß - abgelehnt, das Ticket bleibt nutzbar"],
    ),
    (
        &["✗ invite ", ": the name ", " is already taken in this founding - refused"],
        &["✗ Einladung ", ": der Name ", " ist in dieser Gründung schon vergeben - abgelehnt"],
    ),
    (
        &["✗ invite ", ": that transport key is already used by another seat - refused"],
        &["✗ Einladung ", ": dieser Transport-Schlüssel wird schon von einem anderen Sitz benutzt - abgelehnt"],
    ),
    (
        &["✗ invite ", ": ", " runs a build without the lock - refused"],
        &["✗ Einladung ", ": ", " nutzt einen Build ohne Kettensperre - abgelehnt"],
    ),
    (
        &["✗ invite ", ": ", "'s device runs an older build"],
        &["✗ Einladung ", ": Das Gerät von ", " läuft mit einer älteren Version"],
    ),
    (
        &["✗ invite ", ": no usable reply address in the request - refused"],
        &["✗ Einladung ", ": keine nutzbare Antwort-Adresse in der Anfrage - abgelehnt"],
    ),
    (
        &["✗ invite ", ": the key package does not match the identity in the request - refused"],
        &["✗ Einladung ", ": das Key-Package passt nicht zur Identität in der Anfrage - abgelehnt"],
    ),
    (
        &["· invite ", " re-activated by ", " - the earlier attempt is replaced"],
        &["· Einladung ", " erneut aktiviert durch ", " - der frühere Versuch ist ersetzt"],
    ),
    (
        &["→ ", " activated invite ", " · key received"],
        &["→ ", " aktivierte Einladung ", " · Schlüssel empfangen"],
    ),
    (
        &["→ every member has joined · propose the social contract to seal"],
        &["→ alle Mitglieder sind beigetreten · zum Versiegeln den Gesellschaftsvertrag vorschlagen"],
    ),
    (
        &["→ social contract proposed · awaiting every member's ratification"],
        &["→ Gesellschaftsvertrag vorgeschlagen · warte auf die Ratifikation aller Mitglieder"],
    ),
    (
        &["✗ a decline for invite ", " came from ", ", who does not hold that seat - ignored"],
        &["✗ eine Ablehnung für Einladung ", " kam von ", ", das diesen Sitz nicht hält - ignoriert"],
    ),
    (
        &["✗ ", " declined the social contract · cancel and re-mint to change it"],
        &["✗ ", " hat den Gesellschaftsvertrag abgelehnt · zum Ändern abbrechen und neu erzeugen"],
    ),
    (
        &["✗ the ritual is over - this republic must be founded anew (close and re-mint)"],
        &["✗ das Ritual ist vorbei - diese Republik muss neu gegründet werden (schließen und neu erzeugen)"],
    ),
    (
        &["→ social contract proposed · sealing the roster for ratification"],
        &["→ Gesellschaftsvertrag vorgeschlagen · versiegle den Roster zur Ratifikation"],
    ),
    (
        &["✓ ", " signed the roster · seat sealed"],
        &["✓ ", " hat den Roster signiert · Sitz versiegelt"],
    ),
    (
        &["✓ ", " secured their key"],
        &["✓ ", " hat den Schlüssel gesichert"],
    ),
    (
        &["✓ the group channel is back"],
        &["✓ der Gruppenkanal ist zurück"],
    ),
    (
        &["⚠ cannot hear the group channel - ", " · still retrying"],
        &["⚠ der Gruppenkanal ist nicht hörbar - ", " · versuche weiter"],
    ),
    (
        &["⧗ waiting for the genesis · ", ""],
        &["⧗ warte auf die Genesis · ", ""],
    ),
    (
        &["✓ recovery phrase backed up · waiting for the others"],
        &["✓ Recovery-Phrase gesichert · warte auf die anderen"],
    ),
    (
        &["✓ sealed by everyone · enter the republic"],
        &["✓ von allen versiegelt · Republik betreten"],
    ),
    (&["✗ join failed: ", ""], &["✗ Beitritt fehlgeschlagen: ", ""]),
    (
        &["✓ the founder accepted your join · waiting for the deliberation"],
        &["✓ der Gründer hat den Beitritt angenommen · warte auf die Beratung"],
    ),
    (
        &["→ social contract proposed: “", "” · review and confirm to join"],
        &["→ Gesellschaftsvertrag vorgeschlagen: “", "” · prüfen und bestätigen zum Beitritt"],
    ),
    (
        &["✓ you ratified the social contract · sealing your signature"],
        &["✓ Gesellschaftsvertrag ratifiziert · versiegle die Signatur"],
    ),
    (
        &["→ save your recovery phrase - re-type it to confirm"],
        &["→ Recovery-Phrase sichern - zur Bestätigung erneut eintippen"],
    ),
    (&["✗ you declined the social contract"], &["✗ Gesellschaftsvertrag abgelehnt"]),
    (
        &["✗ the ritual is over - this republic must be founded anew"],
        &["✗ das Ritual ist vorbei - diese Republik muss neu gegründet werden"],
    ),
    (&["→ dialable here: ", ""], &["→ hier wählbar: ", ""]),
    (&["→ ", "  dialable"], &["→ ", "  wählbar"]),
    (&["→ ", "  not in relay pool"], &["→ ", "  nicht im Relay-Pool"]),
    (&["→ ", "  not confirmed"], &["→ ", "  nicht bestätigt"]),
    (
        &["→ ", "  clearnet/local dialing off"],
        &["→ ", "  Clearnet/Lokal-Dialing aus"],
    ),
];

/// The agent skill in the UI language, placeholders unfilled
/// ([`molt_mcp::fill_wake_skill`]); English is the text MCP serves.
pub(crate) fn wake_skill(lang: i32) -> &'static str {
    if lang == 1 {
        include_str!("wake_skill_de.md")
    } else {
        molt_mcp::WAKE_SKILL
    }
}

/// Declare the whole localized string table in ONE place: the macro
/// generates the `Lexicon` struct, its English and German tables, and
/// `apply_strings` (which pushes every entry into the Slint `Strings`
/// global). Adding a string = one line here + its declaration in
/// `theme.slint` — the four-places-per-string era is over.
macro_rules! lexicon {
    ($( $field:ident: $en:expr, $de:expr; )+) => {
        /// The full localized string table for one language.
        pub(crate) struct Lexicon {
            $( pub(crate) $field: &'static str, )+
        }

        impl Lexicon {
            pub(crate) fn en() -> Self {
                Lexicon { $( $field: $en, )+ }
            }

            pub(crate) fn de() -> Self {
                Lexicon { $( $field: $de, )+ }
            }

            /// The table for `lang` (0 = English, 1 = German).
            pub(crate) fn of(lang: i32) -> Self {
                if lang == 1 { Self::de() } else { Self::en() }
            }

            /// Whether `text` is one of the fixed texts, in either language.
            pub(crate) fn has(text: &str) -> bool {
                [Self::en(), Self::de()].iter().any(|l| false $( || l.$field == text )+)
            }
        }

        /// Push the localized string table for `lang` (0 = English,
        /// 1 = German) into the Slint `Strings` global.
        pub(crate) fn apply_strings(ui: &AppWindow, lang: i32) {
            let l = Lexicon::of(lang);
            let s = ui.global::<Strings>();
            paste::paste! {
                $( s.[<set_ $field>](l.$field.into()); )+
            }
        }
    };
}

lexicon! {
    choice_title: "Welcome", "Willkommen";
    // card titles split as hotkey letter + rest: the letter renders
    // underlined and typing it activates the card
    choice_create_key: "C", "G";
    choice_create_rest: "reate", "ründen";
    choice_create_sub: "A new workspace", "Workspace erstellen";
    choice_open_key: "O", "Ö";
    choice_open_rest: "pen", "ffnen";
    choice_open_sub: "Open a local workspace", "Lokalen Workspace öffnen";
    choice_backup_lead: "Restore from ", "";
    choice_backup_key: "b", "B";
    choice_backup_rest: "ackup", "ackup wiederherstellen";
    choice_restore_lead: "(", "(";
    choice_restore_key: "R", "R";
    choice_restore_rest: "e)Join / Recovery", "e)Join / Recovery";
    choice_restore_sub: "Join with an invite, or come back to a seat you hold", "Mit einer Einladung beitreten, oder auf deinen Sitz zurück";
    nav_back: "Back", "Zurück";
    wiz_step_setup: "Setup", "Einrichtung";
    wiz_history_found: "Founding History", "Gründungsverlauf";
    wiz_history_join: "Join History", "Beitrittsverlauf";
    wiz_step_invites: "Invites", "Einladungen";
    wiz_step_charter: "Social contract & features", "Gesellschaftsvertrag & Features";
    wiz_step_enter: "Enter", "Eintreten";
    wiz_sealed_note: "Sealed by all members", "Von allen Mitgliedern besiegelt";
    wiz_step_invite: "Invite", "Einladung";
    wiz_step_joining: "Joining", "Beitritt";
    wiz_step_way: "Way in", "Zugang";
    wiz_step_phrase: "Phrase", "Phrase";
    wiz_step_restore: "Restore", "Wiederherstellung";
    field_network: "Anonymity network", "Anonymitäts-Netzwerk";
    not_implemented_yet: "not yet", "noch nicht";
    field_tor_mode: "Tor mode", "Tor-Modus";
    field_tor_port: "Tor SOCKS port", "Tor-SOCKS-Port";
    smp_testing: "testing…", "teste…";
    field_threshold: "Threshold", "Schwelle";
    field_members: "Members", "Mitglieder";
    field_language: "Language", "Sprache";
    field_theme: "Theme", "Erscheinungsbild";
    field_font_app: "App font size", "Schriftgröße App";
    field_font_nav: "Navigator font size", "Schriftgröße Navigator";
    field_font_editor: "Editor font size", "Schriftgröße Editor";
    field_workspace_dir: "Workspace directory", "Workspace-Verzeichnis";
    field_mcp_port: "MCP port", "MCP-Port";
    field_mcp_allow: "Allowed client IPs", "Erlaubte Client-IPs";
    field_consulate_door: "Consulate for external clients", "Konsulat für externe Clients";
    consulate_door_rest: "Over REST", "Über REST";
    consulate_door_mcp: "Over MCP", "Über MCP";
    field_consulate_port: "Consulate port", "Konsulat-Port";
    field_consulate_bind: "Consulate address", "Konsulat-Adresse";
    field_mcp_token: "API token", "API-Token";
    field_mcp_read_token: "Read-only token", "Nur-Lese-Token";
    set_rotate: "Rotate", "Rotieren";
    set_issue: "Issue", "Erzeugen";
    set_revoke: "Revoke", "Entziehen";
    set_token_note: "Sent by clients as the token (Bearer or initialize). A rotation applies at once.", "Von Clients als Token gesendet (Bearer oder initialize). Eine Rotation gilt sofort.";
    set_read_token_note: "Reads only the wiki and the shared files. Empty = off.", "Liest nur das Wiki und die geteilten Dateien. Leer = aus.";
    field_mcp_check_token: "Checker key", "Prüfer-Schlüssel";
    set_check_token_note: "For the program that checks texts from outside: it fetches a text and answers OK or REJECTED, nothing else. Never give it to the agent. Empty = off.", "Für das Programm, das Texte von außen prüft: Es holt einen Text und antwortet OK oder REJECTED, sonst nichts. Nie dem Agenten geben. Leer = aus.";
    ml_title: "MCP log", "MCP-Log";
    ml_all: "All", "Alle";
    ml_read: "read-only", "nur lesen";
    ml_seat: "seat", "Sitz";
    ml_checker: "checker", "Prüfer";
    ml_filter: "Filter by tool", "Nach Tool filtern";
    ml_ok: "ok", "ok";
    ml_error: "error", "Fehler";
    ml_refused: "refused", "abgelehnt";
    ml_outcome: "outcome", "Ergebnis";
    ml_size: "size", "Größe";
    ml_no_answer: "(answer not kept)", "(Antwort nicht behalten)";
    ml_format: "Format", "Formatieren";
    ml_raw: "Raw", "Roh";
    ml_copy: "Copy", "Kopieren";
    ml_empty: "No MCP calls yet.", "Noch keine MCP-Aufrufe.";
    ml_pick: "Click a line for its details.", "Zeile anklicken für Details.";
    ml_newer: "Newer lines", "Neuere Zeilen";
    ml_older: "Older lines", "Ältere Zeilen";
    set_agent_search: "Wiki search for agents", "Wiki-Suche für Agenten";
    set_agent_search_note: "Search options and section reads for both keys. This seat only.", "Suchoptionen und Abschnitte lesen für beide Schlüssel. Nur dieser Sitz.";
    set_wiki_index: "Index", "Index";
    set_wiki_index_ready: "ready - {p} pages - {mb} MB", "bereit - {p} Seiten - {mb} MB";
    set_wiki_index_building: "building", "wird gebaut";
    set_wiki_index_off: "not built yet", "noch nicht gebaut";
    set_wiki_meaning: "Meaning", "Bedeutung";
    set_wiki_what: "What is this?", "Was ist das?";
    set_wiki_hide: "Hide", "Ausblenden";
    set_meaning_none: "off - no model", "aus - kein Modell";
    set_meaning_checking: "checking", "wird geprüft";
    set_meaning_loading: "loading", "wird geladen";
    set_meaning_ready: "ready - {name}", "bereit - {name}";
    set_meaning_wrong: "not a supported model: {file} {hash12}", "kein passendes Modell: {file} {hash12}";
    set_meaning_missing: "{file} missing", "{file} fehlt";
    set_meaning_unreadable: "cannot read the folder", "Ordner nicht lesbar";
    set_meaning_load_failed: "cannot load the model", "Modell nicht ladbar";
    set_model_line1: "A model is a file that lets the search understand meaning.", "Ein Modell ist eine Datei, mit der die Suche Bedeutung versteht.";
    set_model_line2: "An English question then finds a German page.", "Eine englische Frage findet dann auch eine deutsche Seite.";
    set_model_line3: "It stays on this computer; nobody else is affected.", "Es bleibt auf diesem Rechner; niemand sonst ist betroffen.";
    set_model_line4: "The app never downloads it. You get it yourself.", "Die App lädt es nie herunter. Du besorgst es selbst.";
    set_models_work: "Models that work", "Passende Modelle";
    set_model_langs: "languages", "Sprachen";
    set_model_recommended: "(recommended)", "(empfohlen)";
    set_model_step1: "1. Get model.safetensors and tokenizer.json.", "1. Besorge model.safetensors und tokenizer.json.";
    set_model_step2: "2. Put both in one folder.", "2. Lege beide in einen Ordner.";
    set_model_step3: "3. Choose the folder.", "3. Wähle den Ordner.";
    set_model_step4: "4. Wait for \"ready\", then switch Meaning on.", "4. Warte auf \"bereit\", dann schalte Bedeutung ein.";
    set_model_cost: "Uses about {mb} MB of disk; in RAM about half that, briefly twice that while loading.", "Braucht etwa {mb} MB Platte; im RAM etwa die Hälfte, beim Laden kurz das Doppelte.";
    set_copy_address: "Copy address", "Adresse kopieren";
    set_copy_hash: "Copy hash", "Hash kopieren";
    set_choose_folder: "Choose folder", "Ordner wählen";
    set_model_dir_title: "Model folder", "Modellordner";
    set_model_dir_body: "The folder with model.safetensors and tokenizer.json.", "Der Ordner mit model.safetensors und tokenizer.json.";
    peek_show: "Reveal", "Anzeigen";
    peek_hide: "Hide", "Verbergen";
    field_headless: "Headless (MCP only, no GUI)", "Headless (nur MCP, keine GUI)";
    cw_title: "Found a new Republic", "Neue Republik gründen";
    cw_grp_republic: "Workspace", "Workspace";
    ph_ws_name: "My new republic", "Meine neue Republik";
    ph_member: "my name", "mein Name";
    ph_seed: "word1 word2 word3 …", "wort1 wort2 wort3 …";
    field_member_name: "My user name", "Mein Benutzername";
    cw_grp_rule: "Approval Rules", "Zustimmungsregeln";
    cw_rule_hint: "Gated changes apply only once enough members approve.", "Geschützte Änderungen gelten erst, wenn genug Mitglieder zustimmen.";
    cw_rule_warn: "not recommended", "nicht empfohlen";
    cw_rule_majority: "more than half must agree", "mehr als die Hälfte muss zustimmen";
    cw_rule_a: "Every gated change needs", "Jede geschützte Änderung braucht";
    cw_rule_b: "of", "von";
    cw_rule_c: "approvals.", "Stimmen.";
    // Relays do not federate: two members hear each other only if they both
    // dial a relay in common. Stated at CREATE time because that is the last
    // moment the choice is cheap (§10.15, user-ratified 2026-08-02).
    cw_grp_relays: "Relays", "Relays";
    cw_relays_hint: "The group needs ONE relay every member can reach. A self-hosted relay must be in every member's pool before they join.", "Die Gruppe braucht EIN Relay, das jedes Mitglied erreicht. Ein eigenes Relay muss vor dem Beitritt im Pool jedes Mitglieds stehen.";
    cw_relays_none: "No relay this node can dial - add one in Settings.", "Kein erreichbarer Relay - in den Einstellungen einen hinzufügen.";
    cw_relays_toggle: "Use for this republic", "Für diese Republik verwenden";
    cw_grp_transport: "Anonymization Layer", "Anonymisierungsschicht";
    cw_transport_hint: "How this node reaches the other members - one global setting for every republic.", "Wie dieser Node die anderen Mitglieder erreicht - eine globale Einstellung für jede Republik.";
    // this panel is about the ANONYMITY layer only (tor/none) — never the
    // relay pool, which is its own settings tab. Both the label and the
    // deep-link hint name that tab exactly, so "Netzwerk" can no longer be
    // read as "Nostr-Relays".
    cw_net_label: "Anonymity network", "Anonymitäts-Netzwerk";
    cw_net_ok_tor: "Anonymized via Tor circuits.", "Anonymisiert via Tor-Circuits.";
    cw_net_warn: "Not anonymized - peers see your IP.", "Nicht anonymisiert - Peers sehen deine IP.";
    cw_net_hint_settings: "Global setting - change it under Settings → Anonymity network.", "Globale Einstellung - ändern unter Einstellungen → Anonymitäts-Netzwerk.";
    cw_found: "Begin ritual", "Ritual beginnen";
    cw_members_title: "Members", "Mitglieder";
    fold_relays: "relays", "Relays";
    cw_sealed_word: "sealed", "versiegelt";
    cw_sim_badge: "SIMULATION", "SIMULATION";
    cw_ritual_hint: "Share each link once, over a private channel. The republic is created once every member has activated their link and signed the roster.", "Teile jeden Link einmal, über einen privaten Kanal. Die Republik entsteht, sobald jedes Mitglied seinen Link aktiviert und die Mitgliederliste signiert hat.";
    cw_provisioning: "Preparing the invite link…", "Invite-Link wird vorbereitet…";
    cw_failed_title: "The founding cannot continue", "Die Gründung kann nicht fortgesetzt werden";
    cw_failed_hint: "Close and found anew once it is resolved.", "Schließen und neu gründen, sobald es behoben ist.";
    // the button jumps to the anonymity tab (set-tab = 4) — it must not
    // promise the relay settings that now live one tab further
    cw_open_net_settings: "Open anonymity settings", "Anonymitäts-Einstellungen öffnen";
    cw_open_relay_settings: "Relay settings", "Relay-Einstellungen";
    cw_ritual_hint_sim: "No real network yet: this node simulates the other members - it auto-activates and signs for them. Nothing is shared with anyone. Real members arrive with the Nostr transport (N4).", "Noch kein echtes Netzwerk: dieser Knoten simuliert die anderen Mitglieder - er aktiviert und signiert selbst für sie. Es wird nichts mit jemandem geteilt. Echte Mitglieder kommen mit dem Nostr-Transport (N4).";
    cw_log_title: "Ritual log", "Ritual-Protokoll";
    cw_charter_step: "All members joined", "Alle Mitglieder sind beigetreten";
    cw_seed_confirm_title: "Save your recovery phrase", "Sichere deine Wiederherstellungs-Phrase";
    cw_backup_confirm: "Confirm backup", "Backup bestätigen";
    cw_backup_wait: "Backup confirmed - waiting for every member's confirmation", "Backup bestätigt - warte auf die Bestätigung aller Mitglieder";
    cw_seed_confirm_hint: "It is the only way back to this seat. Re-type it to continue.", "Sie ist der einzige Weg zurück zu deinem Sitz. Gib sie zur Bestätigung erneut ein.";
    cw_seed_confirm_ph: "Re-type the phrase - Ctrl+Enter continues", "Phrase erneut eingeben - Strg+Enter bestätigt";
    cw_ratify_wait: "The social contract is with the members - waiting for their signatures…", "Der Gesellschaftsvertrag liegt bei den Mitgliedern - warte auf ihre Unterschriften…";
    cw_charter_agenda_ph: "Social contract - what this republic is for", "Gesellschaftsvertrag - wofür diese Republik steht";
    cw_charter_hint: "Write the republic's social contract - every member must sign it.", "Schreib den Gesellschaftsvertrag der Republik - alle Mitglieder müssen ihn unterzeichnen.";
    cw_abort_title: "Abort the founding ritual?", "Gründungsritual abbrechen?";
    cw_abort_body: "Every distributed invite link becomes invalid and the ritual ends for all participants. You can start a fresh founding afterwards.", "Alle verteilten Einladungslinks werden ungültig und das Ritual endet für alle Beteiligten. Danach kann eine neue Gründung gestartet werden.";
    cw_abort_confirm: "Abort ritual", "Ritual abbrechen";
    run_keep: "Run in background", "Im Hintergrund weiterlaufen";
    jw_leave_title: "Cancel the join?", "Beitritt abbrechen?";
    jw_leave_confirm: "Cancel join", "Beitritt abbrechen";
    cw_declined_title: "The founding is over", "Die Gründung ist beendet";
    cw_declined_hint: "A member declined the social contract - close and found anew.", "Ein Mitglied hat den Gesellschaftsvertrag abgelehnt - schließen und neu gründen.";
    cw_propose: "Propose & seal", "Vorschlagen & versiegeln";
    cw_features: "Features", "Features";
    feat_chat: "Chat", "Chat";
    feat_files: "File Sharing", "Dateien teilen";
    feat_col_name: "Feature", "Feature";
    feat_col_status: "Status", "Status";
    feat_col_about: "Description", "Beschreibung";
    feat_st_active: "active", "aktiv";
    feat_st_wip: "work in progress", "in Arbeit";
    feat_st_off: "off", "aus";
    feat_st_vote: "in a vote", "in Abstimmung";
    feat_st_no: "not possible", "nicht möglich";
    feat_st_update: "update available", "Update verfügbar";
    feat_st_needs_vault: "needs the Vault", "braucht den Vault";
    feat_st_needs_consulate: "needs the Consulate", "braucht das Konsulat";
    feat_to_vote: "To the vote", "Zur Abstimmung";
    feat_later: "after the founding, by vote", "nach der Gründung, per Abstimmung";
    feat_with_vault: "The Vault is in the same vote", "Der Vault steht in derselben Abstimmung";
    feat_without_vault: "without the Vault", "ohne den Vault";
    feat_vault_addable: "runs without the Vault - it can be added", "läuft ohne den Vault - er lässt sich ergänzen";
    feat_d_rotation: "Update: protected deposits with rotating keys", "Update: geschützte Einlagen mit wechselnden Schlüsseln";
    feat_d_always: "always on", "immer an";
    feat_d_memory: "shared wiki", "gemeinsames Wiki";
    feat_d_quests: "tasks on voted boards", "Aufgaben auf abgestimmten Boards";
    feat_d_vault: "majority escrow with an elected reader", "Mehrheits-Treuhand mit gewähltem Leser";
    feat_d_wallet: "shared Monero purse, receive and watch only", "gemeinsame Monero-Kasse, nur empfangen und beobachten";
    feat_memory: "Shared Memory", "Shared Memory";
    // the key `quests` is the frozen feature/wire key
    feat_quests: "Robo-Scrum", "Robo-Scrum";
    feat_vault: "Vault", "Vault";
    feat_vault_rotation: "Vault key rotation", "Vault-Schlüsselrotation";
    feat_vault_recovery: "Recovery needs m surviving shares. Backups and phrases alone cannot restore new protected deposits.", "Die Wiederherstellung erfordert m erhaltene Anteile. Backups und Seed-Phrasen allein reichen für neu geschützte Einlagen nicht aus.";
    feat_wallet: "Wallet", "Wallet";
    feat_vault_bounds: "needs a threshold of 2 or more and 2 more members than that", "braucht Schwelle ab 2 und 2 Mitglieder mehr als die Schwelle";
    feat_vault_low: "needs a threshold of 2 or more", "braucht Schwelle ab 2";
    feat_vault_high: "needs 2 more members than the threshold", "braucht 2 Mitglieder mehr als die Schwelle";
    feat_vault_members: "needs 5 or more members", "braucht 5 oder mehr Mitglieder";
    vault_newer_republic: "needs a newer republic", "braucht eine neuere Republik";
    jw_back_to_start: "Back to start", "Zurück zum Start";
    jw_ratify_title: "Ratify the social contract", "Gesellschaftsvertrag ratifizieren";
    jw_ratify_confirm: "Confirm & join", "Bestätigen & beitreten";
    jw_ratify_decline: "Decline", "Ablehnen";
    jw_ratify_agenda_empty: "(no social contract written)", "(kein Gesellschaftsvertrag geschrieben)";
    const_charter_title: "Social contract", "Gesellschaftsvertrag";
    const_no_agenda: "(founded without a written social contract)", "(ohne schriftlichen Gesellschaftsvertrag gegründet)";
    enter_republic: "Enter republic", "Republik betreten";
    org_reachable: "reachable", "erreichbar";
    org_approvals: "Approvals", "Approvals";
    os_seats: "Seats", "Sitze";
    os_col_member: "Member", "Mitglied";
    os_col_seen: "Seen", "Gesehen";
    os_col_height: "Chain", "Chain";
    os_col_height_tip: "Highest block height the seat reported; a quiet seat may be further", "Höchste Blockhöhe, die der Sitz gemeldet hat; ein stiller Sitz kann weiter sein";
    os_col_signed: "Signed", "Signiert";
    os_col_files: "Files held", "Dateien gehalten";
    os_col_build: "Build", "Build";
    os_col_notes: "Notes", "Hinweise";
    os_build_unknown_tip: "Older than 0.1.2 or not heard yet", "Älter als 0.1.2 oder noch nicht gehört";
    os_builds_mixed: "Seats run different versions", "Sitze laufen mit unterschiedlichen Versionen";
    feat_block_v2: "One block per decision (v2)", "Ein Block pro Entscheidung (v2)";
    feat_d_block_v2: "The same decision is one block, whoever signed", "Dieselbe Entscheidung ist ein Block, egal wer unterschrieb";
    os_bv2_label: "Block format", "Blockformat";
    os_bv2_switch: "Switch to block format v2", "Zu Blockformat v2 wechseln";
    os_bv2_title: "Block format v2", "Blockformat v2";
    os_bv2_t_changes: "What changes", "Was sich ändert";
    os_bv2_changes: "The same decision sealed by different members is one block. Every signature names the block before it.", "Dieselbe Entscheidung, von verschiedenen Mitgliedern besiegelt, ist ein Block. Jede Unterschrift nennt den Block davor.";
    os_bv2_t_notice: "What you notice", "Was du merkst";
    os_bv2_notice: "Fewer false \"other branch\" marks. Identical decisions no longer fork.", "Weniger falsche \"anderer Zweig\"-Hinweise. Gleiche Entscheidungen verzweigen nicht mehr.";
    os_bv2_t_price: "The price", "Der Preis";
    os_bv2_price: "Every seat needs 0.1.3 or newer. Afterwards older versions cannot open this republic. There is no way back.", "Jeder Sitz braucht 0.1.3 oder neuer. Danach können ältere Versionen diese Republik nicht mehr öffnen. Es gibt keinen Weg zurück.";
    os_bv2_t_who: "Who decides", "Wer entscheidet";
    os_bv2_who: "A vote with the usual approvals.", "Eine Abstimmung mit den üblichen Zustimmungen.";
    os_bv2_card: "Turn on block format v2: blocks sealed by different members count as one, and every signature names the block before it.", "Blockformat v2 einschalten: von verschiedenen Mitgliedern besiegelte Blöcke zählen als einer, und jede Unterschrift nennt den Block davor.";
    ob_title: "Branches", "Zweige";
    ob_details: "Details", "Details";
    ob_export: "Export evidence…", "Beweise exportieren…";
    ob_import: "Import evidence…", "Beweise importieren…";
    ob_later: "Repair by vote comes in a later version", "Reparatur per Abstimmung kommt in einer späteren Version";
    ob_export_title: "Export evidence", "Beweise exportieren";
    ob_import_title: "Import evidence", "Beweise importieren";
    ob_pass: "Passphrase (10+ characters)", "Passphrase (10+ Zeichen)";
    close_busy: "Closing - sending the last messages", "Wird geschlossen - die letzten Nachrichten gehen raus";
    os_other_branch_at: "other branch at", "anderer Zweig bei";
    os_other_branch: "other branch", "anderer Zweig";
    os_dropped: "many repeats from this seat - fetch its history again if messages are missing", "viele Wiederholungen von diesem Sitz - Verlauf neu holen, wenn Nachrichten fehlen";
    os_resync: "Fetch history again", "Verlauf neu holen";
    os_resync_ask_pre: "Re-fetch ", "Den gespeicherten Verlauf von ";
    os_resync_ask_post: "'s retained history? Their live messages wait until it is through.", " neu holen? Seine Live-Nachrichten warten, bis er durch ist.";
    os_skip: "Resume at next message", "Bei nächster Nachricht weiter";
    os_skip_ask_pre: "Resume ", "Soll dieser Knoten ";
    os_skip_ask_post: " at its next message? What this node lacks before it is lost.", " ab der nächsten Nachricht wieder hören? Was ihm davor fehlt, geht verloren.";
    os_held: "messages held here", "Nachrichten hier zurückgehalten";
    // {f} of {k}: the seat's stream this node holds so far
    os_catching_up: "catching up {f}/{k}", "holt nach {f}/{k}";
    os_catching_up_here: "catching up on this node", "holt bei diesem Knoten nach";
    vote_held: "held here", "hier zurückgehalten";
    os_fetching: "fetching history", "Verlauf wird geholt";
    os_give_up: "Stop waiting", "Nicht länger warten";
    os_give_up_ask_pre: "Stop waiting for ", "Nicht länger auf den Verlauf von ";
    os_give_up_ask_post: "'s history? Messages not fetched yet stay missing.", " warten? Noch nicht geholte Nachrichten bleiben verloren.";
    os_restore_unfinished: "restore unfinished - create a new link", "Wiederherstellung unvollständig - neuen Link erstellen";
    os_behind: "behind", "liegt zurück";
    os_not_acking: "not acknowledging", "bestätigt nicht";
    // the effect gate's waiting line: {n} effects, {c} the seats
    os_effects_wait_for: "{n} effects wait for {c}", "{n} Aktionen warten auf {c}";
    os_effect_waits_for: "{n} effect waits for {c}", "{n} Aktion wartet auf {c}";
    os_release: "Release now", "Jetzt freigeben";
    // the open cut's waiting line: {c} the seats, each with its reason
    os_final_kept: "Final block {h} kept - {s} is on another branch", "Finaler Block {h} bleibt - {s} ist auf einem anderen Zweig";
    os_cut_waits_for: "Checkpoint waits for {c}", "Checkpoint wartet auf {c}";
    os_cut_base_loading: "base loading", "Basis lädt";
    os_cut_too_large: "too large", "zu groß";
    os_cut_offline: "offline", "offline";
    os_cut_state_differs: "state differs", "Zustand weicht ab";
    os_cut_this_seat: "this seat", "diesen Sitz";
    os_release_title: "Release waiting effects?", "Wartende Aktionen freigeben?";
    os_release_body: "They run now, at this seat's risk - a fork cannot undo them.", "Sie laufen jetzt, auf Risiko dieses Sitzes - eine Gabelung macht sie nicht rückgängig.";
    pc_moot: "moot here - decline or withdraw", "hier gegenstandslos - ablehnen oder zurückziehen";
    pc_moot_gone: "the shared file is gone here", "die geteilte Datei ist hier weg";
    pc_moot_expired: "the share expired here", "die Freigabe ist hier abgelaufen";
    pc_moot_deleted: "the share was deleted by a vote", "die Freigabe wurde per Abstimmung gelöscht";
    pc_moot_persistent: "already persistent here", "hier schon dauerhaft";
    // gap 6: why this seat holds a restore card, and its own override
    pc_held: "held: ", "angehalten: ";
    pc_hold_active: "seat still active", "Sitz noch aktiv";
    pc_hold_diverged: "chain diverged", "Kette gespalten";
    pc_override_hold: "The running device will be removed", "Das laufende Gerät wird entfernt";
    pc_override_title: "Remove the running device?", "Laufendes Gerät entfernen?";
    pc_heard: "last heard", "zuletzt gehört";
    pc_moot_no_vault: "this republic cannot hold a vault", "diese Republik kann keinen Vault haben";
    os_dropped_tip: "Likely a restore this node missed", "Vermutlich eine verpasste Wiederherstellung";
    oa_col_surface: "Surface", "Bereich";
    oa_pending: "Pending", "Offen";
    oa_denied: "Denied", "Abgelehnt";
    oa_list_pending: "List pending", "Offene zeigen";
    org_edit: "Edit", "Bearbeiten";
    ol_title: "Republic image", "Bild der Republik";
    ol_body: "Pick a new image via the file dialog, or remove the current one. Either way the change is a gated proposal the members approve by threshold. The image itself (about 64 KiB) travels inside the proposal, so every member sees exactly what they approve - once applied, it shows on every device.", "Wähle über den Datei-Dialog ein neues Bild oder entferne das aktuelle. Beides ist eine geschützte Änderung, der die Mitglieder per Schwelle zustimmen. Das Bild selbst (rund 64 KiB) reist im Vorschlag mit - jedes Mitglied sieht genau, worüber es abstimmt; nach dem Anwenden erscheint es auf jedem Gerät.";
    ol_remove: "Remove image", "Bild entfernen";
    ol_current: "Current image", "Aktuelles Bild";
    ol_none: "No image set.", "Kein Bild gesetzt.";
    ol_pick: "Choose…", "Auswählen…";
    oc_title: "Edit social contract", "Gesellschaftsvertrag bearbeiten";
    oc_body: "The social contract was ratified by everyone at the founding - an edit is a gated change: the draft becomes a proposal the members approve by threshold. Once applied, every view shows the new version; the founding version stays immutable in block 0.", "Der Gesellschaftsvertrag wurde bei der Gründung von allen ratifiziert - eine Bearbeitung ist eine geschützte Änderung: der Entwurf wird ein Vorschlag, dem die Mitglieder per Schwelle zustimmen. Nach dem Anwenden zeigt jede Ansicht die neue Fassung; die Gründungsfassung bleibt unveränderlich in Block 0.";
    oc_propose: "Propose change", "Änderung vorschlagen";
    oc_changed: "Changed since editing. Check the current version.", "Inzwischen geändert. Aktuellen Stand prüfen.";
    oc_reviewed: "Reviewed", "Geprüft";
    toast_proposed: "Proposed - awaiting approvals", "Vorgeschlagen - wartet auf Zustimmungen";
    toast_proposed_bad_header: "Proposed - a header is unreadable, its properties will be missing", "Vorgeschlagen - ein Kopfblock ist unlesbar, seine Eigenschaften fehlen";
    toast_proposed_schema: "Proposed - schema violations", "Vorgeschlagen - Schemaverstöße";
    om_col_id: "ID", "ID";
    om_col_pk: "Public key", "Public Key";
    om_col_last: "Last seen", "Zuletzt gesehen";
    om_col_uploads: "Uploads", "Uploads";
    om_me: "(that's me)", "(das bin ich)";
    om_col_recovery: "Recovery link", "Recovery-Link";
    mp_col_desc: "Description", "Beschreibung";
    mp_img_edit: "Edit picture", "Bild bearbeiten";
    mp_desc_edit: "Edit description", "Beschreibung bearbeiten";
    mp_img_title: "Your picture", "Dein Bild";
    mp_img_body: "The members approve it.", "Die Mitglieder stimmen zu.";
    mp_desc_title: "Your description", "Deine Beschreibung";
    mp_desc_body: "The members approve it.", "Die Mitglieder stimmen zu.";
    mp_desc_ph: "One line about you", "Eine Zeile über dich";
    mp_img_too_big: "Picture too large for this republic", "Bild zu groß für diese Republik";
    ou_col_user: "User", "Nutzer";
    ou_col_date: "Date", "Datum";
    ou_col_file: "Filename", "Dateiname";
    ou_col_type: "Type", "Typ";
    ou_col_size: "Size", "Größe";
    ou_col_checksum: "Checksum", "Checksum";
    ou_col_download: "Download", "Download";
    ou_col_status: "Status", "Status";
    ou_col_expires: "Expires in", "Läuft ab in";
    ou_col_persist: "Persist", "Dauerhaft";
    ou_col_unpersist: "Unpersist", "Befristen";
    ou_persist: "persist", "dauerhaft";
    ou_unpersist: "unpersist", "befristen";
    ou_col_delete: "Delete", "Löschen";
    ou_delete: "delete", "löschen";
    ou_empty_persistent: "No persistent uploads yet.", "Noch keine dauerhaften Uploads.";
    ou_note_persistent: "A vote pinned these shares: no expiry, listed for good - the bytes stay with the sharer. Unpersist restarts the clock.", "Eine Abstimmung hat diese Shares fixiert: kein Ablauf, dauerhaft gelistet - die Bytes bleiben beim Teilenden. Befristen startet die Frist neu.";
    ou_col_mirrors: "Mirrored by", "Gespiegelt von";
    ou_only_on: "only on {s}", "nur auf {s}";
    // a restore card: {n} persisted shares only seat {s} holds
    pc_sole_files: "{n} persistent files only on {s}", "{n} dauerhafte Dateien nur auf {s}";
    pc_sole_file: "{n} persistent file only on {s}", "{n} dauerhafte Datei nur auf {s}";
    ou_mirror_switch: "Mirror persistent files", "Dauerhafte Dateien spiegeln";
    ou_mirror_quota: "Quota (GB)", "Quota (GB)";
    ou_mirror_apply: "Apply", "Übernehmen";
    ou_mirror_browse: "Folder...", "Ordner...";
    ou_mirror_of: "of", "von";
    ou_copy: "Copy", "Kopieren";
    ou_gone: "gone", "weg";
    ou_changed: "file replaced", "Datei ersetzt";
    ou_download: "Download", "Download";
    ou_retry: "Retry", "Erneut";
    ou_cancel: "Cancel download", "Download abbrechen";
    ou_offline: "user offline", "Nutzer offline";
    ou_empty: "No files shared yet.", "Noch keine Dateien geteilt.";
    ou_filter_ph: "Filter: user, filename or checksum", "Filter: Nutzer, Dateiname oder Checksum";
    // the paged lists' "Page x of y" label, split around the two numbers
    pg_page: "Page", "Seite";
    pg_of: "of", "von";
    ou_no_match: "No uploads match the filter.", "Keine Uploads passen zum Filter.";
    orn_title: "Rename republic", "Republik umbenennen";
    orn_body: "The name was ratified at the founding - renaming is a gated change: the draft becomes a proposal the members approve by threshold. Once applied, the republic shows its new name everywhere; its identity (the republic id) never changes.", "Der Name wurde bei der Gründung ratifiziert - eine Umbenennung ist eine geschützte Änderung: der Entwurf wird ein Vorschlag, dem die Mitglieder per Schwelle zustimmen. Nach dem Anwenden trägt die Republik überall den neuen Namen; ihre Identität (die Republik-ID) ändert sich nie.";
    pc_current: "Current", "Ist-Stand";
    pc_proposed: "Proposed", "Soll-Stand";
    pc_discuss: "Discussion", "Diskussion";
    pc_proposal: "Proposal:", "Vorschlag:";
    pc_img_hint: "Click to view the proposed image", "Klicken zum Anzeigen des vorgeschlagenen Bilds";
    pc_img_missing: "The proposed image could not be decoded.", "Das vorgeschlagene Bild konnte nicht dekodiert werden.";
    pc_img_save: "Save image to disk", "Bild auf der Platte speichern";
    os_founded: "Founded", "Gegründet";
    os_utc: "UTC time", "UTC-Zeit";
    os_consensus: "Consensus", "Konsens";
    os_below_majority: "half or fewer decide - a split cannot be repaired by vote", "die Hälfte oder weniger entscheidet - eine Spaltung ist per Abstimmung nicht reparierbar";
    cv_shrink: "Shrink", "Verkleinern";
    ocs_title: "Settings", "Einstellungen";
    ocs_chat_retention: "Delete chat after", "Chat löschen nach";
    ocs_thread_retention: "End threads after", "Threads beenden nach";
    ocs_relays: "Relays", "Relays";
    ocs_days: "days", "Tage";
    ocr2_title: "Change relay pool", "Relay-Pool ändern";
    ocr2_body: "Every member must reach at least one of these. The change becomes a threshold vote.", "Jedes Mitglied muss mindestens eines davon erreichen. Die Änderung wird eine Schwellen-Abstimmung.";
    ocr2_add: "Add relay", "Relay hinzufügen";
    ocr2_remove: "Remove", "Entfernen";
    om_coarse: "Presence over relays is coarse: last seen at the last message, not pinged live.", "Präsenz über Relays ist grob: zuletzt gesehen bei der letzten Nachricht, kein Live-Ping.";
    ocr_title: "Change chat deletion period", "Chat-Löschfrist ändern";
    ocr_body: "Chat is ephemeral: messages older than this are deleted on every member.", "Chat ist flüchtig: ältere Nachrichten werden bei allen Mitgliedern gelöscht.";
    ocr_thread_title: "Change thread period", "Thread-Frist ändern";
    ocr_thread_body: "A thread silent this long ends as a whole, on every member.", "Ein Thread, der so lange still ist, endet als Ganzes, bei allen Mitgliedern.";
    ou_note: "Only metadata is shared - the bytes move user-to-user over an encrypted transfer when a member downloads, as long as the sharer keeps the file. The share expires with the chat retention window.", "Geteilt werden nur Metadaten - die Bytes wandern user-to-user über eine verschlüsselte Übertragung, wenn ein Mitglied lädt, solange der Teilende die Datei behält. Der Share läuft mit dem Chat-Aufbewahrungsfenster ab.";
    ow_title: "Open local workspace", "Lokalen Workspace öffnen";
    ow_empty: "No local workspaces found.", "Keine lokalen Workspaces gefunden.";
    ow_change_folder: "Change folder", "Ordner wechseln";
    ow_col_name: "Name", "Name";
    ow_col_sync: "Last sync", "Letzter Sync";
    ow_col_backup: "Backup", "Backup";
    ow_col_status: "Status", "Status";
    ow_enc: "encrypted", "verschlüsselt";
    ow_unenc: "unencrypted", "entschlüsselt";
    ow_encrypt: "Encrypt", "Verschlüsseln";
    ow_decrypt: "Decrypt", "Entschlüsseln";
    dw_title: "Decrypt workspace", "Workspace entschlüsseln";
    dw_body: "Enter the recovery phrase to decrypt this workspace on disk: it is verified against the workspace, the keys are restored, and the workspace can be opened again. A wrong phrase changes nothing.", "Gib die Wiederherstellungs-Phrase ein, um diesen Workspace auf der Platte zu entschlüsseln: sie wird gegen den Workspace geprüft, die Schlüssel werden wiederhergestellt, und der Workspace lässt sich wieder öffnen. Eine falsche Phrase ändert nichts.";
    ew_title: "Encrypt workspace", "Workspace verschlüsseln";
    ew_body: "Enter the recovery phrase to seal this workspace on disk: it is verified first, then the device-stored keys are removed - afterwards only the phrase opens this workspace again.", "Gib die Wiederherstellungs-Phrase ein, um diesen Workspace auf der Platte zu versiegeln: sie wird zuerst geprüft, dann werden die gerätegespeicherten Schlüssel entfernt - danach öffnet nur noch die Phrase diesen Workspace.";
    ow_open: "Open", "Öffnen";
    ow_delete: "Delete", "Löschen";
    ow_select_hint: "Select a republic to see its status.", "Wähle eine Republik, um ihren Status zu sehen.";
    ow_s3_on: "S3 active", "S3 aktiv";
    ow_s3_off: "No S3", "Kein S3";
    ow_grp_backup: "Backup", "Backup";
    ow_grp_seed: "Seed", "Seed";
    ow_seed_missing: "No seed is stored on this device - only your written-down phrase can restore this workspace.", "Auf diesem Gerät ist kein Seed gespeichert - nur deine notierte Phrase kann diesen Workspace wiederherstellen.";
    ow_members: "Members", "Mitglieder";
    ow_backup_cfg: "Settings", "Einstellungen";
    ow_export: "Manual backup", "Manuelles Backup";
    ow_export_note: "Exported:", "Exportiert:";
    ow_export_running: "Exporting…", "Exportiere…";
    ow_export_failed: "Export failed:", "Export fehlgeschlagen:";
    ow_export_skipped: "not included:", "nicht enthalten:";
    ow_seed_show: "Reveal seed", "Seed zeigen";
    ow_seed_hide: "Hide seed", "Seed verbergen";
    ow_seed_note: "Every secret key of this workspace is derived deterministically from this seed. Never share it.", "Alle geheimen Schlüssel dieses Workspace werden deterministisch aus diesem Seed abgeleitet. Niemals weitergeben.";
    ow_copy: "Copy", "Kopieren";
    ow_hold_tip: "Hold to reveal", "Halten zum Anzeigen";
    toast_republic_changed: "Republic changed", "Republik gewechselt";
    toast_copied: "Copied to clipboard", "In die Zwischenablage kopiert";
    del_ws_title: "Delete workspace?", "Workspace löschen?";
    del_ws_body: "This moves the republic's folder into the trash on this device - recoverable for 30 days, then purged. Type its name to confirm.", "Dies verschiebt den Ordner der Republik in den Papierkorb dieses Geräts - 30 Tage wiederherstellbar, danach entfernt. Tippe zur Bestätigung ihren Namen aus.";
    del_ws_confirm: "Delete permanently", "Endgültig löschen";
    bk_title: "Manual backup", "Manuelles Backup";
    bk_body: "The whole workspace is written to this location as one encrypted file - history, chain, and (when stored here) the recovery seed. Live group/transport state is never included: restoring reads everything, rejoining runs the recovery ritual. Caution: this backup + its passphrase can restore your seat like the recovery phrase - guard both.", "Der gesamte Workspace wird als eine verschlüsselte Datei an diesen Ort geschrieben - Historie, Chain und (wenn hier gespeichert) der Recovery-Seed. Live-Gruppen-/Transport-Zustand ist nie enthalten: Wiederherstellen macht alles lesbar, der Wiederbeitritt läuft über das Recovery-Ritual. Achtung: dieses Backup + seine Passphrase kann deinen Sitz wiederherstellen wie die Recovery-Phrase - beides gut verwahren.";
    bk_pass: "Export passphrase (min. 10 characters)", "Export-Passphrase (mind. 10 Zeichen)";
    bk_confirm: "Save backup", "Backup speichern";
    field_s3_backup: "Automatic S3 backup", "Automatisches S3-Backup";
    field_s3_endpoint: "S3 endpoint", "S3-Endpunkt";
    jw_title: "Join by invite", "Per Einladung beitreten";
    jw_invited_by: "invited by", "eingeladen von";
    jw_busy_title: "Joining the republic", "Beitritt zur Republik";
    jw_busy_cancel: "Cancel", "Abbrechen";
    jw_ph1: "Contacting the inviter…", "Kontaktiere den Einlader…";
    jw_ph2: "Synchronizing ritual, please wait…", "Synchronisiere Ritual, bitte warten…";
    jw_ph_founder: "Waiting for the founder to propose the social contract…", "Warte, bis der Gründer den Gesellschaftsvertrag vorschlägt…";
    jw_ph3: "Syncing surfaces…", "Synchronisiere Surfaces…";
    // no cause here: the headline above carries it, and "invite rejected" was
    // wrong for the commonest refusal of all — the relay gate, which turns the
    // join away before anything is sent
    jw_failed: "Failed", "Fehlgeschlagen";
    om_recover_link: "Recovery link", "Recovery-Link";
    rlk_title: "Recovery link", "Recovery-Link";
    rlk_body: "Restores only this seat. Every returning member needs a link of their own.", "Stellt nur diesen Sitz wieder her. Jedes zurückkehrende Mitglied braucht einen eigenen Link.";
    rlk_caution: "Caution: share this link only over a secret channel. It is single-use and becomes invalid again when this application restarts.", "Achtung, dieser Link sollte nur über einen geheimen Kanal geteilt werden. Er ist einmalig nutzbar und wird nach Neustart dieser Anwendung wieder ungültig.";
    rlk_pending: "Creating the link…", "Link wird erstellt…";
    rlk_pending_hint: "The returning member does not need to be online - a recovery link is made for someone who is unreachable.", "Das zurückkehrende Mitglied muss dafür nicht online sein - ein Recovery-Link ist ja gerade für ein unerreichbares Mitglied gedacht.";
    rlk_failed_mesh: "The link could not be created: this device is not on the republic's mesh. Reopen the republic, then try again.", "Der Link konnte nicht erstellt werden: Dieses Gerät ist nicht im Mesh der Republik. Republik neu öffnen, dann erneut versuchen.";
    rlk_failed_prefix: "The link could not be created: ", "Der Link konnte nicht erstellt werden: ";
    rv_running_note: "Waiting for the survivors.", "Warte auf die verbliebenen Mitglieder.";
    rv_cancel: "Abort", "Abbrechen";
    cu_title: "Catching up: block {h} of {t}", "Holt auf: Block {h} von {t}";
    cu_left: "{n} to go", "noch {n}";
    cu_rate: "{r} blocks/min", "{r} Blöcke/min";
    cu_asking: "asking peers", "fragt Peers an";
    cu_forks: "{n} block(s) of another branch", "{n} Block/Blöcke eines anderen Zweigs";
    sy_recovering: "recovering: {h} of {n} approvals", "Wiederherstellung: {h} von {n} Zustimmungen";
    sy_readmitted: "re-admitted, fetching the chain", "wieder aufgenommen, holt die Kette";
    sy_behind: "catching up: block {h} of {t}", "holt auf: Block {h} von {t}";
    rv_approvals: "Approvals", "Zustimmungen";
    rv_auto_note: "members approve automatically when online", "Mitglieder stimmen automatisch zu, sobald sie online sind";
    rv_failed_hint: "Recovery links are single-use - ask any surviving member for a fresh one and try again.", "Recovery-Links sind einmalig - bitte ein verbliebenes Mitglied um einen neuen und versuch es erneut.";
    set_token_failed: "Could not mint a token - the old one still applies.", "Konnte kein Token erzeugen - das alte gilt weiter.";
    rw_title: "(Re)Join / Recovery", "(Re)Join / Recovery";
    rw_title_s3: "Restore from backup", "Backup wiederherstellen";
    rw_seed: "Recovery phrase", "Wiederherstellungs-Phrase";
    rw_paste: "Paste", "Einfügen";
    rw_seed_hint: "The phrase of the seat you are coming back to.", "Die Phrase des Sitzes, auf den du zurückkommst.";
    rw_seed_hint_s3: "The phrase the backup was sealed with.", "Die Phrase, mit der das Backup versiegelt wurde.";
    rw_back: "Back", "Zurück";
    rw_continue: "Continue", "Weiter";
    rw_link_title: "The invite or recovery link you were given", "Der Einladungs- oder Recovery-Link, den du bekommen hast";
    rw_link_ph: "Paste your molt:// link here", "molt://-Link hier einfügen";
    rw_join_running: "A join is already running.", "Ein Beitritt läuft bereits.";
    rw_founding_running: "A founding is already running.", "Eine Gründung läuft bereits.";
    rw_recovery_running: "A recovery is already running.", "Eine Wiederherstellung läuft bereits.";
    rw_join_awaits: "A join is waiting for your confirmation.", "Ein Beitritt wartet auf deine Bestätigung.";
    rw_join_goto: "Show", "Anzeigen";
    rw_link_join: "Invite to", "Einladung zu";
    rw_link_recover: "Seat of", "Sitz von";
    rv_replaces: "Replaces local copy", "Ersetzt lokale Kopie";
    rv_new_here: "New on this device", "Neu auf diesem Gerät";
    rv_wrong_seat: "The phrase does not fit the seat of {who}.", "Die Phrase passt nicht zum Sitz von {who}.";
    rv_link_spent: "Link outdated (made before the last re-admission) - ask for a new link.", "Link veraltet (vor der letzten Wiederaufnahme erzeugt) - neuen Link anfordern.";
    rv_link_stale: "Link too old - ask for a new link.", "Link zu alt - neuen Link anfordern.";
    rv_link_outdated: "Link outdated - ask for a new link.", "Link veraltet - neuen Link anfordern.";
    rw_link_unknown: "Not a usable molt:// link.", "Kein brauchbarer molt://-Link.";
    rw_rl_not_in_pool: "not in your pool", "nicht in deinem Pool";
    rw_rl_unconfirmed: "not confirmed", "nicht bestätigt";
    rw_rl_clearnet_off: "clearnet relays off", "Clearnet-Relays aus";
    rw_rl_adopt: "Add to your relays", "Zu deinen Relays hinzufügen";
    rw_rl_adopt_all: "Add all", "Alle hinzufügen";
    rp_missing_title: "Republic relays you don't use", "Relays der Republik, die du nicht nutzt";
    rw_rl_none: "no relay picked", "kein Relay gewählt";
    rw_link_name_ph: "Your name…", "Dein Name…";
    rw_via_s3: "Online-restore via S3", "Online-Restore via S3";
    rw_s3_hint: "Pulls the encrypted backup from the S3 bucket in the storage settings; the chain is verified before anything materializes.", "Holt das verschlüsselte Backup aus dem S3-Bucket der Speicher-Einstellungen; die Chain wird vor dem Anlegen verifiziert.";
    rw_s3_none: "No S3 endpoint configured.", "Kein S3-Endpunkt konfiguriert.";
    rw_s3_ok: "reachable", "erreichbar";
    // honest endpoint status: "reachable" is only claimed after a REAL
    // probe (session.s3_test == "ok"); before that the state is untested
    rw_s3_untested: "not tested - use Test under Settings → S3 config", "ungetestet - Test unter Einstellungen → S3-Config";
    rw_s3_target_ph: "workspace id from the backup table · or molt/<id>/<ts>.molt.enc", "Workspace-ID aus der Backup-Tabelle · oder molt/<id>/<ts>.molt.enc";
    rw_via_file: "Manual restore", "Manuelles Restore";
    rw_file_pick: "Select", "Auswählen";
    rw_log_title: "Live details", "Live-Details";
    rw_finish: "Finish", "Fertigstellen";
    rw_failed: "Failed - see the live details", "Fehlgeschlagen - siehe Live-Details";
    // the honest §4.4 boundary: knowledge vs membership
    // origin-neutral on purpose: the engine derives "detached" from the
    // directory's state (no group key, no mesh), not from HOW it got there
    toast_detached: "Workspace is detached - rejoin via a recovery link.", "Workspace ist detached - Wiederbeitritt über Recovery-Link.";
    toast_seat_evicted: "Seat restored elsewhere - rejoin with a link.", "Sitz anderswo wiederhergestellt - mit Link neu beitreten.";
    toast_seat_locked_out: "Locked out of the group - rejoin with a link.", "Aus der Gruppe ausgesperrt - mit Link neu beitreten.";
    toast_backup_failed: "Backup failed:", "Backup fehlgeschlagen:";
    toast_backup_prune: "Backup stored, pruning old copies failed:", "Backup gespeichert, Aufräumen alter Kopien fehlgeschlagen:";
    // mesh self-heal Phase 4 — connection-health banner (net_health tone 1/2)
    banner_reconnecting: "Reconnecting…", "Verbinde erneut…";
    banner_disconnected: "Disconnected - you're not sending or receiving.", "Getrennt - du sendest und empfängst nichts.";
    banner_repair: "Repair connection", "Verbindung reparieren";
    banner_repair_tip: "Rejoin via a recovery link from a member who's online.", "Wiederbeitritt über einen Recovery-Link eines Mitglieds, das online ist.";
    banner_gap_note: "Messages sent while you were disconnected won't appear.", "Während der Trennung gesendete Nachrichten erscheinen nicht.";
    rw_ph1: "Connecting…", "Verbinde…";
    rw_ph2: "Fetching encrypted data…", "Lade verschlüsselte Daten…";
    rw_ph3: "Decrypting & verifying…", "Entschlüssele & prüfe…";
    set_title: "Settings", "Einstellungen";
    set_tab_general: "General", "Allgemein";
    set_tab_workspace: "Workspace", "Workspace";
    set_tab_backup: "Backup", "Backup";
    // the bucket's address and credentials — a separate errand from WHEN
    // and WHICH workspace is backed up, hence a separate tab
    set_tab_s3: "S3 config", "S3-Config";
    // the former single "Network" tab is split in two: the anonymity layer
    // (tor/none) and the Nostr relay pool — related, hence adjacent
    set_tab_anon: "Anonymity network", "Anonymitäts-Netzwerk";
    set_tab_relays: "Nostr relays", "Nostr-Relays";
    set_tab_mcp: "MCP", "MCP";
    set_tab_node: "Node", "Node";
    set_tab_chain: "Workspace chain history", "Workspace-Chain-History";
    set_tab_agent: "Agent", "Agent";
    set_tab_log: "Error log", "Fehlerlog";
    log_filter_error: "Errors", "Fehler";
    log_filter_warn: "Warnings", "Warnungen";
    log_filter_info: "Info", "Info";
    log_filter_all: "All", "Alles";
    log_search: "Filter", "Filtern";
    log_refresh: "Refresh", "Aktualisieren";
    log_copy: "Copy", "Kopieren";
    log_empty: "No entries", "Keine Einträge";
    log_off: "No log file", "Keine Logdatei";
    log_dump: "Support dump", "Support-Dump";
    log_dump_no_log: "no log", "ohne Log";
    log_dump_share: "Share dump", "Dump teilen";
    log_dump_shared: "shared", "geteilt";
    log_dump_not_shared: "not shared", "nicht geteilt";
    chain_col_height: "Block", "Block";
    chain_col_what: "Change", "Änderung";
    chain_col_signers: "Signed by", "Signiert von";
    chain_empty: "No chain - this workspace is not chain-governed.", "Keine Chain - dieser Workspace ist nicht chain-regiert.";
    set_ws_choose: "Choose folder…", "Ordner auswählen…";
    set_ws_dir_title: "Choose workspace folder", "Workspace-Ordner auswählen";
    set_ws_dir_body: "Path of the folder that holds your workspaces - browse via the file dialog or type it directly.", "Pfad des Ordners, der deine Workspaces enthält - per Datei-Dialog auswählen oder direkt eintippen.";
    set_ws_dir_browse: "Browse…", "Durchsuchen…";
    set_ws_found_one: "workspace found in this folder", "Workspace in diesem Ordner gefunden";
    set_ws_found_many: "workspaces found in this folder", "Workspaces in diesem Ordner gefunden";
    field_s3_access: "Access key", "Access-Key";
    field_s3_secret: "Secret key", "Secret-Key";
    field_s3_bucket: "Bucket", "Bucket";
    set_s3_test: "Test connection", "Verbindung testen";
    set_s3_active: "active", "aktiv";
    field_read_receipts: "Read receipts", "Lesebestätigungen";
    set_read_receipts: "Send read receipts", "Lesebestätigungen senden";
    set_s3_every: "every", "alle";
    set_s3_unit_min: "min", "Minuten";
    set_s3_keep: "save up to", "behalte bis zu";
    set_s3_unit_copies: "copies", "Kopien";
    s3_test_tip: "Sends a signed probe to the bucket over the configured transport - Tor when it is enabled.", "Sendet eine signierte Testanfrage an den Bucket über den konfigurierten Transport - via Tor, wenn aktiviert.";
    // one S3 account, several buckets (docs_archive/storage/s3_buckets.md)
    set_s3_grp_account: "Endpoint & credentials", "Endpunkt & Zugangsdaten";
    set_s3_grp_backup: "Workspace backups", "Workspace-Backups";
    field_s3_max: "Limit (MiB)", "Limit (MiB)";
    set_s3_max_hint: "0 = no limit. Oldest copies go first, never a republic's last.", "0 = kein Limit. Älteste Kopien zuerst, nie die letzte einer Republik.";
    // plaintext http:// to a clearnet S3 host: acknowledged once per endpoint
    s3_pt_title: "Use S3 over plain http?", "S3 über reines http benutzen?";
    s3_pt_warn: "Plaintext to a clearnet host: anyone on the path sees the requests and can alter them.", "Klartext zu einem Clearnet-Host: Jeder auf dem Weg sieht die Anfragen und kann sie verändern.";
    s3_pt_ack: "I understand this and want to use the endpoint.", "Ich habe das verstanden und will den Endpunkt benutzen.";
    s3_pt_confirm: "Confirm endpoint", "Endpunkt bestätigen";
    toast_backup_quota: "Backup stored, bucket quota:", "Backup gespeichert, Bucket-Limit:";
    s3_ok: "bucket reachable - credentials accepted ✓", "Bucket erreichbar - Zugangsdaten akzeptiert ✓";
    bk_col_local: "Local workspace", "Lokaler Workspace";
    bk_col_remote: "Backup in bucket", "Backup im Bucket";
    bk_col_auto: "Auto", "Auto";
    bk_col_size: "Size", "Größe";
    bk_col_last: "Last backup", "Letztes Backup";
    bk_refresh: "Refresh bucket", "Bucket aktualisieren";
    bk_refresh_tip: "Lists the saved bucket's backup objects over the configured transport - Tor when it is enabled. Backups without a local workspace appear as bucket-only rows.", "Listet die Backup-Objekte des gespeicherten Buckets über den konfigurierten Transport - via Tor, wenn aktiviert. Backups ohne lokalen Workspace erscheinen als Nur-Bucket-Zeilen.";
    bk_listing: "listing the bucket…", "Bucket wird gelesen…";
    // backup tab, when no bucket is configured yet: one line, one jump
    bk_needs_s3: "No S3 endpoint configured.", "Kein S3-Endpunkt konfiguriert.";
    bk_restore: "Restore", "Wiederherstellen";
    bkr_body: "The backup is downloaded, chain-verified and decrypted with this phrase; the workspace then opens on this device.", "Das Backup wird geladen, die Chain verifiziert und mit dieser Phrase entschlüsselt; der Workspace öffnet danach auf diesem Gerät.";
    bk_fetched_note: "Restored (still sealed) - open it with its recovery phrase", "Wiederhergestellt (noch versiegelt) - mit der Recovery-Phrase öffnen";
    bk_goto_open: "To the workspace list", "Zur Workspace-Liste";
    bk_list_ok: "bucket listed ✓", "Bucket gelesen ✓";
    set_save: "Save", "Speichern";
    set_save_note: "Saved to config.toml.", "In config.toml gespeichert.";
    set_close: "Close", "Schließen";
    set_path_label: "Config is written to", "Config wird geschrieben nach";
    set_reloaded_note: "config.toml changed on disk - settings reloaded.", "config.toml wurde auf der Platte geändert - Einstellungen neu geladen.";
    set_conflict_note: "config.toml on disk is invalid - the running settings stay. Fix the file or run --repair-config.", "config.toml auf der Platte ist ungültig - die laufenden Einstellungen bleiben. Datei korrigieren oder --repair-config ausführen.";
    set_restart_note: "Takes effect after a restart:", "Wirkt erst nach einem Neustart:";
    set_panel_appearance: "Language & appearance", "Sprache & Erscheinungsbild";
    set_panel_sounds: "Sound alerts", "Benachrichtigungstöne";
    field_sound_message: "New message", "Neue Nachricht";
    field_sound_vote: "New vote", "Neue Abstimmung";
    field_sound_poke: "Poke", "Anstupsen";
    sound_off: "off", "aus";
    field_poking: "Poking", "Anstupsen";
    set_poke_enabled: "Enable poking", "Anstupsen aktivieren";
    field_wake: "Agent wake", "Agenten wecken";
    wake_hint: "Runs when something waits for this seat. Empty = off.", "Läuft, wenn etwas auf diesen Sitz wartet. Leer = aus.";
    field_poke_wake: "Wake command", "Weck-Kommando";
    field_wake_on: "Wake on", "Wecken bei";
    wake_on_poked: "Poke", "Anstupsen";
    wake_on_vote: "Pending vote", "Offene Abstimmung";
    wake_on_board: "Board change", "Board-Änderung";
    wake_on_wait: "Time conditional due", "Zeitbedingung fällig";
    wake_on_external: "Request from outside", "Anfrage von außen";
    field_wake_external_rest: "Rest between requests from outside, seconds", "Pause zwischen Anfragen von außen, Sekunden";
    field_wake_external_daily: "Wakes per day by requests from outside", "Weckrufe pro Tag durch Anfragen von außen";
    field_wake_rest: "Minimum rest between wakes, seconds", "Mindestpause zwischen Weckrufen, Sekunden";
    wake_skill_btn: "Show agent skill...", "Agent-Skill zeigen...";
    wake_test_btn: "Test wake", "Weckruf testen";
    wake_test_last: "Last test", "Letzter Test";
    field_check: "Check of texts from outside", "Vorprüfung von Texten von außen";
    check_hint: "Agents see nothing of a text from outside until the check says OK. The checker is a separate program with its own key and no tools, never the agent itself. It is a filter, no guarantee.", "Agenten sehen von einem Text von außen nichts, bis die Prüfung OK sagt. Der Prüfer ist ein eigenes Programm mit eigenem Schlüssel und ohne Werkzeuge, nie der Agent selbst. Er ist ein Filter, keine Garantie.";
    check_covers: "Covers requests, partners' messages, the files of both, names and descriptions, the discussion of votes on them, on a partner or on an API key, and the files shared there. Not covered: quotes elsewhere. Switched off, agents read all of it, rejected texts and files too.", "Erfasst Anfragen und Nachrichten von Partnern samt Dateien, Namen und Beschreibungen von Partnern, die Diskussion der Abstimmungen über sie, über einen Partner oder einen API-Schlüssel und dort geteilte Dateien. Nicht erfasst: Zitate an anderer Stelle. Ausgeschaltet lesen Agenten alles davon, auch abgelehnte Texte und Dateien.";
    check_on: "Check texts and files from outside before agents see them", "Texte und Dateien von außen prüfen, bevor Agenten sie sehen";
    field_check_command: "Check command", "Prüfbefehl";
    check_test_btn: "Test check", "Prüfung testen";
    check_not_set_up: "Not set up: agents see no text from outside. Missing: checker key (MCP) or command", "Nicht eingerichtet: Agenten sehen keine Texte von außen. Es fehlt der Prüfer-Schlüssel (MCP) oder der Befehl";
    check_no_port: "The MCP port is not open: the checker cannot connect", "Der MCP-Port ist nicht offen: Der Prüfer erreicht den Node nicht";
    check_daily_cap: "Today's checks are used up, more from 00:00 UTC", "Die Prüfungen für heute sind verbraucht, weiter ab 00:00 UTC";
    check_count_unreadable: "Today's count is unreadable, checks go on from 00:00 UTC", "Der heutige Zähler ist nicht lesbar, weiter ab 00:00 UTC";
    check_count_unsaved: "Today's count cannot be saved, no checks until it can", "Der heutige Zähler lässt sich nicht speichern, bis dahin keine Prüfungen";
    check_silent: "The check command asks for no text: test it", "Der Prüfbefehl holt keinen Text ab: bitte testen";
    wake_last: "Last wake", "Letzter Weckruf";
    field_wake_timeout: "Timeout, seconds", "Zeitgrenze, Sekunden";
    wake_chat_lines: "Show poke and test wakes in the chat", "Anstupser und Test-Weckrufe im Chat zeigen";
    wake_line_hide: "Do not show again", "Nicht mehr zeigen";
    skill_title: "Agent skill", "Agent-Skill";
    skill_line: "Give this to an agent: it builds your wake script step by step.", "Gib das einem Agenten: Er baut dein Weckskript Schritt für Schritt.";
    skill_save: "Save as file...", "Als Datei speichern...";
    skill_saved: "Saved", "Gespeichert";
    mem_poke: "Poke member", "Mitglied anstupsen";
    toast_poked: "poked you", "hat dich angestupst";
    toast_poke_sent: "Poked:", "Angestupst:";
    toast_talk_on: "on", "zu";
    op_agent: "AI", "KI";
    op_agent_tip: "An AI agent of this seat wrote it (unchecked label)", "Ein KI-Agent dieses Sitzes schrieb das (ungeprüftes Label)";
    op_human_tip: "A human at this seat wrote it (unchecked label)", "Ein Mensch an diesem Sitz schrieb das (ungeprüftes Label)";
    set_tor_embedded_missing: "\"embedded\" needs a build with --features embedded-tor - use a local Tor daemon instead.", "\"embedded\" braucht einen Build mit --features embedded-tor - nutze stattdessen einen lokalen Tor-Daemon.";
    // settings → Anonymity network: the Tor connectivity probe. The ladder's
    // rungs are worded so that NONE of them can be mistaken for a working Tor
    // except the last one — a listening SOCKS port proves a socket, not a
    // circuit (molt_core::TorTestState).
    set_tor_test: "Test Tor connection", "Tor-Verbindung testen";
    // kept short on purpose: HoverTip does not wrap, and the verdict line
    // under the button carries the full story anyway
    tor_test_tip: "Probes the draft above: the Tor SOCKS address, then a relay from your own pool through it.", "Prüft den Entwurf oben: die Tor-SOCKS-Adresse, dann ein Relay aus deinem eigenen Pool hindurch.";
    // the embedded client's reset: the body is the cost, in one line
    set_tor_reset: "Reset embedded Tor", "Eingebettetes Tor zurücksetzen";
    tor_reset_body: "Picks new entry guards and reloads the directory.", "Wählt neue Eingangsknoten und lädt das Verzeichnis neu.";
    tor_reset_confirm: "Reset", "Zurücksetzen";
    tor_reset_done: "Embedded Tor reset", "Eingebettetes Tor zurückgesetzt";
    tor_v_idle: "Tor has not been tested yet.", "Tor wurde noch nicht getestet.";
    tor_v_testing: "testing Tor…", "teste Tor…";
    tor_v_off: "Nothing was sent - the anonymity network is not set to Tor.", "Es wurde nichts gesendet - das Anonymitäts-Netzwerk steht nicht auf Tor.";
    tor_v_misconfigured: "Nothing was probed: this Tor configuration was refused before a single packet. Fix it and test again.", "Es wurde nichts geprüft: Diese Tor-Konfiguration wurde abgelehnt, bevor ein einziges Paket lief. Korrigieren und erneut testen.";
    tor_v_no_proxy: "No Tor daemon: nothing is listening at this SOCKS address.", "Kein Tor-Daemon: An dieser SOCKS-Adresse lauscht nichts.";
    tor_v_proxy_only: "A Tor SOCKS port answers - but nothing was routed through it, so no circuit is proven. Add and confirm a relay to test a real circuit.", "Ein Tor-SOCKS-Port antwortet - aber es wurde nichts hindurchgeleitet, ein Circuit ist damit nicht bewiesen. Für einen echten Circuit-Test ein Relay hinzufügen und bestätigen.";
    tor_v_no_target: "Nothing could be established: this Tor mode has no SOCKS address to probe, and there was no relay to dial through it.", "Es konnte nichts festgestellt werden: Dieser Tor-Modus hat keine SOCKS-Adresse zum Prüfen, und es gab kein Relay, das hindurch gewählt werden konnte.";
    tor_v_circuit_failed: "No connection to the relay through Tor. Either Tor is not working, or that relay is unreachable - the line below says which step failed.", "Keine Verbindung zum Relay durch Tor. Entweder funktioniert Tor nicht, oder das Relay ist nicht erreichbar - die Zeile darunter sagt, welcher Schritt scheiterte.";
    tor_v_timeout: "No answer within the time limit. A first embedded-Tor start can take minutes - try again once it has bootstrapped.", "Keine Antwort innerhalb des Zeitlimits. Ein erster embedded-Tor-Start kann Minuten dauern - nach dem Bootstrap erneut versuchen.";
    tor_v_proxy_only_locked: "A Tor SOCKS port answers - but nothing was routed through it, so no circuit is proven. Your confirmed relays are not dialed: clearnet and local relays are switched off.", "Ein Tor-SOCKS-Port antwortet - aber es wurde nichts hindurchgeleitet, ein Circuit ist damit nicht bewiesen. Deine bestätigten Relays werden nicht angewählt: Clearnet- und lokale Relays sind ausgeschaltet.";
    tor_v_circuit: "Tor works: a relay from your own pool was reached end to end through Tor ✓", "Tor funktioniert: Ein Relay aus deinem eigenen Pool wurde Ende-zu-Ende durch Tor erreicht ✓";
    // settings → Nostr relays: the relay pool (docs_archive/transport/relay_pool.md §6).
    // The copy never promises a connection the policy does not make: an
    // added relay is idle, an onion relay connects by itself, a clearnet one
    // needs the warning AND the (persisted) non-onion dialing switch.
    rp_title: "Relay Pool", "Relay-Pool";
    rp_in_use: "Relays in use:", "Relays in Benutzung:";
    rp_none_dialable: "No relay is in use - this node is not connected.", "Kein Relay ist in Benutzung - dieser Knoten ist nicht verbunden.";
    rp_empty_title: "No relay configured yet", "Noch kein Relay eingerichtet";
    rp_empty_body: "This node is connected to nothing. Add a relay you trust and confirm it - .onion addresses are the private choice and connect on their own.", "Dieser Knoten ist mit nichts verbunden. Trag ein Relay ein, dem du vertraust, und bestätige es - .onion-Adressen sind die private Wahl und verbinden sich von selbst.";
    rp_badge_onion: "ONION", "ONION";
    rp_badge_clearnet: "CLEARNET", "CLEARNET";
    rp_badge_local: "LOCAL", "LOKAL";
    rp_st_auto: "connects automatically", "verbindet automatisch";
    rp_st_unconfirmed: "not in use - confirm to enable", "nicht in Benutzung - zum Aktivieren bestätigen";
    rp_st_locked: "confirmed - but clearnet/local dialing is switched off", "bestätigt - aber Clearnet-/Lokal-Verbindungen sind ausgeschaltet";
    rp_st_active: "in use", "in Benutzung";
    rp_st_busy: "busy", "ausgelastet";
    rp_st_busy_hour: "in the last hour", "in der letzten Stunde";
    rp_st_missed: "large frames refused", "große Frames abgelehnt";
    rp_st_cap: "takes up to", "nimmt bis";
    rp_confirm: "Confirm", "Bestätigen";
    rp_revoke: "Withdraw", "Zurückziehen";
    rp_revoke_tip: "Withdraw the confirmation - the relay stays in the list but is no longer used", "Bestätigung zurückziehen - das Relay bleibt in der Liste, wird aber nicht mehr benutzt";
    rp_copy: "Copy the address", "Adresse kopieren";
    rp_up: "Higher priority", "Höhere Priorität";
    rp_down: "Lower priority", "Niedrigere Priorität";
    rp_remove: "Remove from the list", "Aus der Liste entfernen";
    rp_add: "Add", "Hinzufügen";
    rp_add_hint: "Adding never connects: a new relay starts unconfirmed.", "Hinzufügen verbindet nicht: Ein neues Relay ist zunächst unbestätigt.";
    rp_err_scheme: "A relay address starts with wss:// (or ws:// for .onion and local addresses).", "Eine Relay-Adresse beginnt mit wss:// (oder ws:// bei .onion- und lokalen Adressen).";
    rp_err_host: "This address has no usable host.", "Diese Adresse hat keinen nutzbaren Host.";
    rp_err_plain: "ws:// is unencrypted - allowed for .onion and local addresses only, use wss:// here.", "ws:// ist unverschlüsselt - nur bei .onion- und lokalen Adressen erlaubt, hier brauchst du wss://.";
    rp_err_junk: "This address contains spaces or control characters.", "Diese Adresse enthält Leerzeichen oder Steuerzeichen.";
    rp_err_onion: "This is not a valid .onion address - a v3 onion has 56 characters (a–z, 2–7) before .onion.", "Das ist keine gültige .onion-Adresse - eine v3-Onion hat 56 Zeichen (a–z, 2–7) vor .onion.";
    rp_err_userinfo: "Credentials do not belong in a relay address.", "Zugangsdaten gehören nicht in eine Relay-Adresse.";
    rp_err_fragment: "A relay address cannot carry a #fragment.", "Eine Relay-Adresse kann kein #Fragment tragen.";
    rp_err_toolong: "This address is too long (max. 512 characters).", "Diese Adresse ist zu lang (max. 512 Zeichen).";
    rp_err_noncanon: "Write the address plainly - host, IP and port in their canonical form.", "Schreib die Adresse schlicht - Host, IP und Port in ihrer kanonischen Form.";
    rp_err_dup: "This relay is already in the list.", "Dieses Relay steht schon in der Liste.";
    rp_cn_title: "Use a clearnet relay?", "Ein Clearnet-Relay benutzen?";
    rp_cn_title_local: "Use a local relay?", "Ein lokales Relay benutzen?";
    rp_cn_body_tor: "Not a .onion service: its operator sees what this node subscribes to and when it is online. Tor hides your IP address - the endpoint stays in someone else's hands.", "Kein .onion-Dienst: Sein Betreiber sieht, was dieser Knoten abonniert und wann er online ist. Tor verbirgt deine IP-Adresse - der Endpunkt bleibt in fremder Hand.";
    rp_cn_body_plain: "Not a .onion service: its operator sees your IP address, what this node subscribes to and when it is online. Tor is off, so nothing hides where you connect from.", "Kein .onion-Dienst: Sein Betreiber sieht deine IP-Adresse, was dieser Knoten abonniert und wann er online ist. Tor ist aus, nichts verbirgt, von wo du dich verbindest.";
    rp_cn_body_local: "This relay is on your machine or local network - reached directly, Tor is not involved. Whoever runs it still sees what this node subscribes to and when it is online, and a ws:// address is readable along the local path.", "Dieses Relay liegt auf deinem Rechner oder lokalen Netz - es wird direkt erreicht, ohne Tor. Wer es betreibt, sieht trotzdem, was dieser Knoten abonniert und wann er online ist, und eine ws://-Adresse ist auf dem lokalen Weg mitlesbar.";
    rp_cn_ack: "I understand this and want to use the relay.", "Ich habe das verstanden und will das Relay benutzen.";
    rp_cn_title_many: "Use these relays outside Tor?", "Diese Relays außerhalb von Tor benutzen?";
    rp_cn_ack_many: "I understand this and want to use these relays.", "Ich habe das verstanden und will diese Relays benutzen.";
    rp_cn_confirm_many: "Confirm relays", "Relays bestätigen";
    rp_cn_confirm: "Confirm relay", "Relay bestätigen";
    rp_cn_note: "Confirming also puts clearnet and local relays in use. You can stop that below at any time.", "Das Bestätigen nimmt Clearnet- und lokale Relays zugleich in Benutzung. Das kannst du unten jederzeit beenden.";
    rp_cn_session_title: "Clearnet and local relays", "Clearnet- und lokale Relays";
    rp_cn_session_off: "Not in use: this node connects to no clearnet or local relay.", "Nicht benutzt: Dieser Node verbindet sich mit keinem Clearnet- oder lokalen Relay.";
    rp_cn_session_on: "In use - clearnet relays through Tor, local ones directly.", "In Benutzung - Clearnet-Relays über Tor, lokale direkt.";
    rp_cn_session_on_direct: "In use, reached directly - the relay sees your IP address.", "In Benutzung, direkt erreicht - das Relay sieht deine IP-Adresse.";
    rp_cn_activate: "Use clearnet relays", "Clearnet-Relays benutzen";
    rp_cn_deactivate: "Stop using clearnet relays", "Clearnet-Relays nicht mehr benutzen";
    unsaved_title: "Unsaved changes", "Ungespeicherte Änderungen";
    unsaved_body: "You changed settings without saving them. Save them to config.toml, or discard the edits?", "Du hast Einstellungen geändert, aber nicht gespeichert. In die config.toml speichern oder die Änderungen verwerfen?";
    unsaved_save: "Save & continue", "Speichern & weiter";
    unsaved_discard: "Discard & continue", "Verwerfen & weiter";
    unsaved_cancel: "Cancel", "Abbruch";
    mv_send: "Send", "Senden";
    mv_propose: "Propose", "Vorschlagen";
    mv_approve: "Approve", "Zustimmen";
    mv_decline: "Decline", "Ablehnen";
    mv_pending: "Pending decisions", "Offene Entscheidungen";
    mv_declined: "Declined proposals", "Abgelehnte Vorschläge";
    mv_empty_declined: "No declined proposals right now - this view empties on the chat retention rhythm.", "Gerade keine abgelehnten Vorschläge - diese Ansicht leert sich im Chat-Aufbewahrungsrhythmus.";
    pc_declined_by: "Declined by", "Abgelehnt von";
    pc_by: "by", "von";
    mv_applied: "Applied", "Angewandt";
    mv_accepted: "Accepted changes", "Angenommene Änderungen";
    // the decided-votes table (Accepted/Declined overviews)
    dt_col_decision: "Decision", "Entscheidung";
    dt_col_value: "Value", "Wert";
    dt_col_votes: "Votes", "Stimmen";
    dt_col_when: "When", "Wann";
    // error-toast prefixes (i18n audit 2026-08-09)
    toast_file_unreadable: "Cannot read:", "Nicht lesbar:";
    toast_relay_refused: "Relay refused:", "Relay abgelehnt:";
    toast_relay_unverified: "Relay not verifiable right now:", "Relay derzeit nicht prüfbar:";
    toast_checkpoint_sealed: "Checkpoint sealed", "Checkpoint besiegelt";
    mv_chat_ph: "Write a message…", "Nachricht schreiben…";
    mv_propose_ph: "Describe a proposal…", "Vorschlag beschreiben…";
    mv_empty_chat: "No messages yet.", "Noch keine Nachrichten.";
    mv_empty_pending: "Nothing awaiting approval.", "Nichts wartet auf Zustimmung.";
    mv_empty_applied: "Nothing applied yet.", "Noch nichts angewandt.";
    mv_deleted_by: "deleted by", "gelöscht durch";
    ch_discussions: "Discussions", "Diskussionen";
    ch_group: "General", "Allgemein";
    ch_new: "new", "neu";
    ch_grp_wiki: "Wiki patches", "Wiki-Patches";
    ch_new_topic: "New topic", "Neues Thema";
    ch_topic_ph: "Topic name…", "Themenname…";
    ch_topic_open: "Open topic", "Thema öffnen";
    ch_to_vote: "To the vote", "Zur Abstimmung";
    th_close: "Close", "Schließen";
    th_reopen: "Reopen", "Wieder öffnen";
    th_forget: "Forget", "Vergessen";
    th_closed: "closed", "geschlossen";
    th_forget_title: "Forget thread?", "Thread vergessen?";
    th_forget_body: "It disappears on this device only. The others keep it.", "Er verschwindet nur auf diesem Gerät. Die anderen behalten ihn.";
    mv_file_gone: "File no longer available - its owner deleted it.", "Datei nicht mehr verfügbar - der Besitzer hat sie gelöscht.";
    toast_dl_done: "Saved:", "Gespeichert:";
    toast_dl_failed: "Download failed:", "Download fehlgeschlagen:";
    toast_file_removed: "Local file deleted - the share is no longer available.", "Lokale Datei gelöscht - die Freigabe ist nicht mehr verfügbar.";
    dm_title: "Delete message?", "Nachricht löschen?";
    dm_body: "The text disappears for everyone and only a deletion notice remains - a replicated tombstone addressed by message id, kept in the event log.", "Der Text verschwindet für alle, nur ein Lösch-Hinweis bleibt - ein replizierter Tombstone, per Nachrichten-ID adressiert und im Event-Log gehalten.";
    dm_confirm: "Delete", "Löschen";
    grip: "Divider", "Trennlinie";
    nav_fold: "Sidebar", "Seitenleiste";
    mv_close_ws: "Close workspace", "Workspace schließen";
    close_ws_title: "Close workspace?", "Workspace schließen?";
    close_ws_body: "You'll return to the start screen. Closing cleanly persists the group and transport state, so reopening resumes the live mesh where you left off.", "Du kehrst zum Startbildschirm zurück. Ein sauberes Schließen sichert den Gruppen- und Transport-Zustand, sodass das erneute Öffnen das Live-Mesh dort fortsetzt, wo du aufgehört hast.";
    close_ws_confirm: "Close workspace", "Workspace schließen";
    close_ws_cancel: "Cancel", "Abbrechen";
    tip_theme: "Theme", "Theme";
    tip_language: "Language", "Sprache";
    tip_settings: "Settings", "Einstellungen";
    quit_title: "Quit MoltRepublic?", "MoltRepublic beenden?";
    quit_body: "A workspace is open. Quitting shuts the node down; the GUI and its MCP endpoint stop.", "Ein Workspace ist offen. Beenden fährt den Node herunter; GUI und MCP-Endpoint stoppen.";
    quit_confirm: "Quit", "Beenden";
    // surface design mocks (Memory / Vault / Wallet panes): badged
    // UX drafts — the sample data stays .slint-side, only chrome localizes
    mock_badge: "DESIGN MOCK", "DESIGN-MOCK";
    mock_tip: "A design draft with sample data - nothing here is stored, sent, or real.", "Ein Design-Entwurf mit Beispieldaten - nichts hier wird gespeichert, gesendet oder ist echt.";
    mem_title_brain: "Multisig-Wiki", "Multisig-Wiki";
    mem_tb_new_file: "New file", "Neue Datei";
    mem_tb_new_folder: "New folder", "Neuer Ordner";
    mem_tb_delete: "Delete", "Löschen";
    mem_tb_collapse: "Collapse all", "Alles einklappen";
    mem_tb_open_all: "Expand all", "Alles ausklappen";
    mem_tb_edit: "Edit as Markdown (Tab)", "Als Markdown bearbeiten (Tab)";
    mem_tb_preview: "Preview (Tab)", "Vorschau (Tab)";
    mem_tb_link: "Copy path", "Pfad kopieren";
    mem_tb_locate: "Reveal in navigator", "Im Navigator zeigen";
    mem_tb_prev: "Previous tab", "Vorheriger Tab";
    mem_tb_next: "Next tab", "Nächster Tab";
    mem_toast_link: "Path copied", "Pfad kopiert";
    mem_menu_open: "Open", "Öffnen";
    mem_menu_rename: "Rename", "Umbenennen";
    mem_menu_delete: "Delete", "Löschen";
    mem_menu_move_root: "Move to root", "In die oberste Ebene";
    pc_withdrawn: "pulled back", "zurückgezogen";
    mem_menu_close_all: "Close all", "Alle schließen";
    mem_menu_close_right: "Close all to the right", "Alle rechts schließen";
    mem_menu_close_left: "Close all to the left", "Alle links schließen";
    mem_empty: "Nothing here yet - create a new file.", "Noch nichts hier - lege eine neue Datei an.";
    mem_linked: "Linked", "Verknüpft";
    mem_backlinks: "Linked from", "Verlinkt von";
    mem_tag_add: "Tag", "Tag";
    mem_base_pending: "Shared memory arriving", "Wissensstand wird geholt";
    mem_prop_hint: "What this document is about - the wiki indexes it", "Worum es in diesem Dokument geht - das Wiki wertet es aus";
    // the + Tag modal
    mem_tag_title: "Tags", "Tags";
    mem_tag_ph: "one tag", "ein Tag";
    mem_tag_used: "Already in use", "Schon in Gebrauch";
    // the semantic-link modal
    mem_tb_relate: "Semantic link", "Semantischer Link";
    mem_menu_relate: "Create semantic link", "Semantischen Link anlegen";
    mem_link_ph_name: "Display name", "Anzeigename";
    mem_link_ph_filter: "Filter targets", "Ziele filtern";
    mem_link_rel: "Relations", "Beziehungen";
    mem_link_own: "Own relation", "Eigene Beziehung";
    mem_link_ph_own: "lives_in", "lives_in";
    mem_link_save: "Link", "Verknüpfen";
    // where the write lands: the prose by default, the header for the
    // qualified form (wiki_semantic_gaps.md §6)
    mem_link_in_text: "In the text", "Im Text";
    mem_link_in_header: "In the header", "Im Kopf";
    mem_link_at_cursor: "Lands at the cursor", "Landet an der Schreibmarke";
    mem_link_at_end: "Lands at the end of the text", "Landet am Ende des Textes";
    mem_link_at_header: "Lands in the front matter", "Landet im Kopfblock";
    mem_link_ph_qual: "since: 2019, role: CTO", "since: 2019, role: CTO";
    // the refusals (wiki::LINK_ERR_*), rendered here so the model stays
    // language-free
    mem_link_err_header: "Cannot write this header", "Kopfblock nicht schreibbar";
    mem_link_err_qual: "This relation already holds a plain value", "Diese Beziehung hat schon einen einfachen Wert";
    mem_link_err_qsyntax: "Details read as key: value", "Angaben lauten schlüssel: wert";
    mem_link_err_body: "The link would sit in a code block", "Der Link läge in einem Code-Block";
    // file references in a page (wiki_files_and_images.md §3.4)
    mem_file_unknown: "unknown file", "unbekannte Datei";
    mem_file_ambiguous: "ambiguous reference", "mehrdeutige Referenz";
    mem_file_temporary: "not persistent yet", "noch nicht dauerhaft";
    mem_file_failed: "unreadable", "nicht lesbar";
    mem_file_decoding: "reading", "wird gelesen";
    mem_file_loading: "loading", "lädt";
    mem_file_mirroring: "mirroring", "spiegelt";
    mem_file_fetch: "Download", "Herunterladen";
    mem_file_retry: "Reload", "Erneut laden";
    mem_file_show: "Show in Shared Files", "In Shared Files zeigen";
    mem_file_by: "by", "von";
    // the + Datei picker (wiki_files_and_images.md §3.6)
    mem_tb_file: "File", "Datei";
    mem_file_title: "Files", "Dateien";
    mem_file_ph: "Filter files", "Dateien filtern";
    mem_file_none: "No file is kept permanently yet", "Noch keine Datei dauerhaft abgelegt";
    mem_file_jump: "Shared Files", "Geteilte Dateien";
    mem_file_close: "Close", "Schließen";
    mem_file_err_body: "The reference would sit in a code block", "Der Verweis läge in einem Code-Block";
    mem_search_ph: "Search the wiki", "Wiki durchsuchen";
    mem_search_none: "No hit", "Kein Treffer";
    // the schema strip (ontology.yaml); {n} the violations
    mem_schema_missing: "No ontology.yaml", "Keine ontology.yaml";
    mem_schema_propose: "Propose schema", "Schema vorschlagen";
    mem_schema_bad: "ontology.yaml unreadable", "ontology.yaml unlesbar";
    mem_schema_version: "ontology.yaml: unknown version", "ontology.yaml: unbekannte Version";
    mem_schema_no_flags: "ontology.yaml: no relation flags", "ontology.yaml: keine Relations-Flags";
    mem_schema_violations: "{n} schema violations", "{n} Schemaverstöße";
    mem_schema_kind_undeclared_type: "undeclared type", "Typ nicht deklariert";
    mem_schema_kind_undeclared_predicate: "undeclared relation", "Relation nicht deklariert";
    mem_schema_kind_undeclared_key: "undeclared key", "Schlüssel nicht deklariert";
    mem_schema_kind_missing_required: "required key missing", "Pflichtschlüssel fehlt";
    mem_schema_kind_invalid_enum: "value not allowed", "Wert nicht erlaubt";
    mem_schema_kind_endpoint_type: "wrong type at edge end", "falscher Typ am Kantenende";
    mem_search_ph_meaning: "Search the wiki by words and meaning", "Wiki nach Wörtern und Bedeutung durchsuchen";
    mem_search_by_meaning: "by meaning", "nach Bedeutung";
    mem_search_building: "Reading the wiki - search answers in a moment", "Wiki wird gelesen - die Suche antwortet gleich";
    mem_cs_title: "Changeset", "Changeset";
    mem_cs_new: "new", "neu";
    mem_cs_deleted: "deleted", "gelöscht";
    mem_cs_moved: "moved", "verschoben";
    mem_cs_lines: "lines", "Zeilen";
    mem_cs_undo: "Undo", "Rückgängig";
    mem_cs_changes: "Changes", "Änderungen";
    mem_cs_details: "Patch details", "Patch-Details";
    mem_cs_revert: "Discard all", "Alles verwerfen";
    mem_cs_vote: "Start vote", "Vote starten";
    mem_cs_confirm_title: "Discard all changes?", "Alle Änderungen verwerfen?";
    mem_cs_confirm_body: "Every local change is lost - this cannot be undone.", "Alle lokalen Änderungen gehen verloren - nicht rückgängig zu machen.";
    mem_toast_net_empty: "Changes cancel out - changeset cleared", "Änderungen heben sich auf - Changeset geleert";
    mem_toast_folder_only: "An empty folder is not a change - put a document in it", "Ein leerer Ordner ist keine Änderung - leg ein Dokument hinein";
    mem_toast_vote_queued: "Reading the ratified text - the vote follows", "Der ratifizierte Text wird gelesen - der Vote folgt";
    mem_toast_content_failed: "Ratified text unreadable - vote not started", "Ratifizierter Text nicht lesbar - Vote nicht gestartet";
    mem_menu_revert: "Discard changes", "Änderungen verwerfen";
    mem_menu_copy_link: "Copy link", "Link kopieren";
    mem_toast_link_md: "Link markup copied", "Link-Markup kopiert";
    mem_changed_hint: "changed", "geändert";
    mem_tb_revert_doc: "Discard this file's changes", "Änderungen dieser Datei verwerfen";
    mem_tb_export: "Export wiki", "Wiki exportieren";
    mem_ex_title: "Export wiki", "Wiki exportieren";
    mem_ex_body: "The approved wiki, as plain files.", "Das freigegebene Wiki, als einfache Dateien.";
    mem_ex_confirm: "Export", "Exportieren";
    mem_ex_proof: "Include verification bundle", "Prüfpaket beilegen";
    mem_ex_reveals: "Reveals member names, keys, transport anchors, relays, the social contract and each patch's signers.", "Zeigt Mitgliedsnamen, Schlüssel, Transport-Anker, Relays, den Gesellschaftsvertrag und die Unterzeichner jedes Patches.";
    mem_ex_left_out: "left out (name)", "ausgelassen (Name)";
    mem_ex_drafts: "local changes stay local", "lokale Änderungen bleiben lokal";
    mem_ex_done: "wiki exported:", "Wiki exportiert:";
    mem_ex_file: "file", "Datei";
    mem_ex_files: "files", "Dateien";
    mem_ex_failed: "wiki export failed:", "Wiki-Export fehlgeschlagen:";
    fx_button: "Export all", "Alle exportieren";
    fx_title: "Export files", "Dateien exportieren";
    fx_body: "Every file complete on this node, into one folder. Partial ones are skipped.", "Alle auf diesem Gerät vollständigen Dateien in einen Ordner. Unvollständige werden übersprungen.";
    fx_done: "files exported:", "Dateien exportiert:";
    fx_failed: "files export failed:", "Datei-Export fehlgeschlagen:";
    fx_failed_n: "failed", "fehlgeschlagen";
    ed_copy: "Copy", "Kopieren";
    ed_cut: "Cut", "Ausschneiden";
    ed_paste: "Paste", "Einfügen";
    pc_show_patch: "Raw patch", "Roher Patch";
    pc_withdraw: "Pull back", "Zurückziehen";
    pc_superseded: "superseded - base moved", "überholt - Basis hat sich bewegt";
    mem_rescue: "Rescue into working set", "Ins Working Set retten";
    mem_toast_rescued: "rescued", "gerettet";
    pv_title: "Wiki patch", "Wiki-Patch";
    pv_copy: "Copy patch", "Patch kopieren";
    pv_copied: "Patch copied", "Patch kopiert";
    bd_priority: "Priority", "Priorität";
    bd_dependencies: "Dependencies", "Abhängigkeiten";
    bd_no_match: "No matching tasks", "Keine passenden Aufgaben";
    bd_changes: "Board changes · vote required", "Board-Änderungen · Abstimmung nötig";
    bd_personal: "My mark · temporary", "Meine Markierung · temporär";
    bd_planning: "Planning", "Planung";
    bd_execution: "Execution", "Ausführung";
    bd_finished: "Finished", "Abgeschlossen";
    bd_in_progress: "in progress", "in Arbeit";
    bd_waiting: "waiting", "wartet";
    bd_done: "done", "erledigt";
    bd_discarded: "discarded", "verworfen";
    bd_problem: "problem", "hakt";
    bd_waits_for: "waits for: {list}", "wartet auf: {list}";
    bd_tasks: "tasks", "Aufgaben";
    bd_human: "human", "Mensch";
    bd_no_board: "No board yet.", "Noch kein Board.";
    bd_empty: "No tasks yet.", "Noch keine Aufgaben.";
    bd_task_chat: "Task chat", "Aufgaben-Chat";
    bd_void: "void", "nichtig";
    bd_would_void: "would be void: {reason}", "wäre nichtig: {reason}";
    bd_edit: "Edit", "Bearbeiten";
    bd_draft: "Draft", "Entwurf";
    bd_undo: "Undo", "Rückgängig";
    bd_discard: "Discard", "Verwerfen";
    bd_propose: "Propose", "Vorschlagen";
    bd_discard_title: "Discard the draft?", "Entwurf verwerfen?";
    bd_discard_body: "Every staged change is lost.", "Alle vorgemerkten Änderungen gehen verloren.";
    bd_new_board: "New board", "Neues Board";
    bd_new_task: "New task", "Neue Aufgabe";
    bd_new_cond: "New time conditional", "Neue Zeitbedingung";
    bd_add: "Add", "Hinzufügen";
    bd_act_done: "Close as done", "Als erledigt schließen";
    bd_act_discard: "Close as discarded", "Als verworfen schließen";
    bd_act_remove: "Remove", "Entfernen";
    bd_move_to: "Move to", "Verschieben nach";
    bd_more: "More", "Mehr";
    bd_refused: "cannot propose: {reason}", "nicht vorschlagbar: {reason}";
    bd_edit_board: "Edit board", "Board bearbeiten";
    bd_edit_task: "Edit task", "Aufgabe bearbeiten";
    bd_edit_cond: "Edit time conditional", "Zeitbedingung bearbeiten";
    bd_f_details: "Details", "Details";
    field_required: "required", "erforderlich";
    bd_menu: "Menu", "Menü";
    bd_f_acceptance: "Acceptance criteria", "Akzeptanzkriterien";
    bd_f_out_of_scope: "Out of scope", "Nicht Teil davon";
    bd_f_preconditions: "Preconditions", "Voraussetzungen";
    bd_f_more: "Criteria and scope", "Kriterien und Abgrenzung";
    bd_f_human: "Needs a human", "Braucht einen Menschen";
    bd_f_waits: "Waits for", "Wartet auf";
    bd_f_at: "Not before (UTC, YYYY-MM-DD HH:MM)", "Nicht vor (UTC, JJJJ-MM-TT HH:MM)";
    bd_save: "Save", "Speichern";
    bd_act_edit: "Edit", "Bearbeiten";
    bd_remove_board: "Remove board", "Board entfernen";
    bd_plan_tasks: "Plan tasks", "Aufgaben planen";
    bd_on_board: "On the board", "Auf dem Board";
    bd_proposal: "Proposal #{id}", "Vorschlag #{id}";
    bd_replaces: "replaces #{id}", "ersetzt #{id}";
    bd_take_over: "Take over and continue", "Übernehmen und weiterführen";
    bd_take_over_title: "Replace your draft?", "Deinen Entwurf ersetzen?";
    bd_take_over_body: "Your staged changes are lost.", "Deine vorgemerkten Änderungen gehen verloren.";
    bd_close: "Close", "Schließen";
    bd_filter: "Filter", "Filter";
    bd_show_everything: "Everything", "Alles";
    bd_show_mine: "My marks", "Meine Markierungen";
    bd_show_problem: "Problem", "Problem";
    bd_show_human: "Needs a human", "Braucht einen Menschen";
    bd_clear_filter: "Clear filter", "Filter löschen";
    bd_manage: "Manage boards", "Boards verwalten";
    bd_mark_working: "I am on it", "Ich bin dran";
    bd_mark_done: "Done", "Erledigt";
    bd_mark_problem: "Problem", "Problem";
    bd_mark_none: "No mark", "Keine Markierung";
    bd_all_of: "all of", "alle";
    bd_join_title: "Waits for all of", "Wartet auf alle";
    bd_f_title: "Title", "Titel";
    bd_now: "Now", "Jetzt";
    bd_state_to: "State:", "Zustand:";
    bd_wait_add: "+ Add", "+ Hinzufügen";
    bd_view_task: "Task", "Aufgabe";
    bd_view_cond: "Time conditional", "Zeitbedingung";
    bd_connect: "Waits for", "Wartet auf";
    bd_connect_hint: "Waits for: click a task to add or lift. Esc ends.", "Wartet auf: Aufgabe anklicken zum Setzen oder Lösen. Esc beendet.";
    ch_topic_reserved: "Reserved for task chats", "Für Aufgaben-Chats reserviert";
    nt_vote: "Vote waiting", "Abstimmung wartet";
    nt_board: "Board changed", "Board geändert";
    vt_title_secrets: "Sealed secrets", "Versiegelte Geheimnisse";
    vt_hint_secrets: "Encrypted deposits - every other seat holds one key share.", "Verschlüsselte Einlagen - jeder andere Sitz hält einen Schlüssel-Anteil.";
    vt_seal_new: "Seal a secret", "Geheimnis versiegeln";
    vt_verified_word: "verified", "geprüft";
    vt_title_requests: "Grants", "Freigaben";
    vt_hint_requests: "A vote elects one reader. Everyone else sees only that it happened.", "Ein Vote wählt einen Leser. Alle anderen sehen nur, dass es geschah.";
    vt_signed_word: "signed", "signiert";
    vt_title_unsealed: "Unsealed", "Entsiegelt";
    vt_hint_unsealed: "Read in this session only. Never stored.", "Nur in dieser Sitzung gelesen. Nie gespeichert.";
    vt_seal_confirm: "Seal", "Versiegeln";
    vt_f_name: "Name", "Name";
    vt_f_name_ph: "server login", "Server-Login";
    vt_f_kind: "Kind", "Art";
    vt_f_secret_ph: "the text that gets sealed", "der Text, der versiegelt wird";
    // the deposit warning (spec §1), m between the halves
    vt_warn_pre: "Any", "Je";
    vt_warn_post: "members can open this at any time - by vote for one of them, or among themselves. There is no way back.", "Mitglieder können das jederzeit öffnen - per Vote für eines von ihnen oder untereinander. Es gibt keinen Weg zurück.";
    // the replace warning (spec §4), the name between the halves
    vt_replaces: "Replaces", "Ersetzt";
    vt_replaces_tail: "Old copies stay readable until the next cut and in backups.", "Alte Kopien bleiben bis zum nächsten Schnitt und in Backups lesbar.";
    vt_too_large: "too large", "zu groß";
    vt_reseal: "Re-seal", "Neu versiegeln";
    vt_grant: "Grant", "Freigeben";
    vt_read: "Read", "Lesen";
    vt_copy: "Copy", "Kopieren";
    vt_needs_vault: "needs a vault republic", "braucht eine Vault-Republik";
    vt_rot_waiting: "Key rotation waiting for members", "Schlüsselrotation wartet auf Mitglieder";
    vt_rot_online: "Key rotation - confirmation pending", "Schlüsselrotation - Bestätigung ausstehend";
    vt_rot_epoch: "Key generation", "Schlüsselgeneration";
    vt_rot_affected: "Affected deposits", "Betroffene Einlagen";
    vt_rot_due: "Due", "Fällig";
    vt_rot_overdue: "Days overdue", "Tage überfällig";
    vt_rot_critical: "Critical", "Kritisch";
    vt_rot_degraded: "Degraded", "Beeinträchtigt";
    vt_rot_shares: "Fewer than m shares available", "Weniger als m Anteile verfügbar";
    vt_rot_checkpoint: "Waiting for checkpoint", "Checkpoint ausstehend";
    vt_rot_cleanup: "Cleanup pending", "Bereinigung ausstehend";
    vt_rot_abort: "Disputed - abort signatures", "Konflikt - Abbruchsignaturen";
    vt_freeze: "Pause and propose freeze", "Pausieren und Sperre beantragen";
    vt_thaw: "Propose lifting freeze", "Entsperrung beantragen";
    vt_frozen: "Grant replies frozen", "Auskunft gesperrt";
    vt_paused: "Replies paused locally", "Auskunft lokal pausiert";
    vt_rot_join: "Devices registered", "Geräte angemeldet";
    vt_rot_ready: "Ready", "Bereit";
    vt_rot_agree: "Transcript verified", "Protokoll geprüft";
    vt_rot_storage: "Storage receipts", "Speicherbelege";
    vt_rot_confirm: "Confirmed", "Bestätigt";
    vt_rot_keep: "Current keys remain active. Rotation resumes automatically.", "Bisherige Schlüssel bleiben aktiv. Die Rotation geht automatisch weiter.";
    vt_rot_wait: "Hours waiting", "Wartezeit in Stunden";
    vt_rot_now: "Rotate keys", "Schlüssel rotieren";
    vt_rot_soon: "Rotation due soon", "Rotation bald fällig";
    vt_rot_legacy: "Deposits without key rotation", "Einlagen ohne Schlüsselrotation";
    vt_rot_down: "Rotation status unavailable - offline", "Rotationsstatus unbekannt - offline";
    vt_rot_absent: "Key rotation unavailable - unreachable", "Schlüsselrotation nicht möglich - unerreichbar";
    vt_rot_unknown: "Presence unknown", "Anwesenheit unbekannt";
    vt_rot_seen: "Last contact", "Letzter Kontakt";
    vt_loading: "loading vault", "lade Vault";
    vt_grant_title: "Grant a reader", "Leser freigeben";
    vt_grant_body: "Permanent once it commits.", "Endgültig, sobald es eingetragen ist.";
    vt_f_reader: "Reader", "Leser";
    vt_empty_secrets: "No deposits yet", "Noch keine Einlagen";
    vt_empty_grants: "No grants yet", "Noch keine Freigaben";
    vt_empty_unsealed: "Nothing read yet", "Noch nichts gelesen";
    vt_by: "by", "von";
    // deposit card states (spec §7)
    vt_st_pending: "pending", "offen";
    vt_st_committed: "committed", "eingetragen";
    vt_st_sealed: "sealed", "versiegelt";
    vt_st_hardened: "hardened", "gehärtet";
    // complaint lines (spec §7 table), the seat after each
    vt_c_open: "complaint open", "Beschwerde offen";
    vt_c_bad_share: "bad share from", "schlechter Anteil von";
    vt_c_false: "false complaint by", "falsche Beschwerde von";
    vt_c_lie: "bad reveal from", "falsche Offenlegung von";
    vt_readable_by: "readable by", "lesbar ab";
    vt_instead_of: "instead of", "statt";
    vt_g_pending: "pending", "offen";
    vt_g_granted: "granted", "erteilt";
    vt_g_void: "void", "ungültig";
    vt_g_displaced: "released, then displaced", "freigegeben, dann verdrängt";
    vt_waiting: "waiting for answers", "warte auf Antworten";
    vt_answers_wait: "answers wait for", "Antworten warten auf";
    vt_bad_answer: "bad answer from", "fehlerhafte Antwort von";
    // proposal titles (D8)
    vt_t_deposit: "deposit", "Einlage";
    vt_t_replace: "replace", "Ersetzen";
    vt_t_grant: "grant", "Freigabe";
    vt_t_to: "to", "an";
    wl_bounds_low: "needs a threshold of 2 or more", "braucht Schwelle ab 2";
    wl_bounds_high: "needs a threshold below the member count", "braucht Schwelle unter der Mitgliederzahl";
    wl_bounds: "needs a threshold from 2 to one below the member count", "braucht Schwelle von 2 bis eins unter der Mitgliederzahl";
    wl_not_chain: "needs a chain republic", "braucht eine Chain-Republik";
    wl_note_sees: "Every member sees the purse's balance.", "Jedes Mitglied sieht den Kassenstand.";
    wl_note_lost: "A key part lost without a backup is gone.", "Ein Schlüsselteil ohne Backup ist bei Verlust weg.";
    wl_note_spend: "Spending does not work yet.", "Ausgeben geht noch nicht.";
    wl_warning: "Spending does not work yet. Money sent here is gone.", "Ausgeben geht noch nicht. Hierher gesendetes Geld ist verloren.";
    wl_watch: "Receive and watch only", "Nur empfangen und beobachten";
    wl_local_view: "This device has no key part", "Dieses Gerät hat keinen Schlüsselteil";
    wl_last: "Last known balance", "Letzter bekannter Kassenstand";
    wl_current: "Caught up with node", "Mit Node abgeglichen";
    wl_scanning: "Catching up", "Abgleich läuft";
    wl_connecting: "Connecting ...", "Verbindung wird hergestellt ...";
    wl_hidden_history: "History not visible yet", "Verlauf noch nicht sichtbar";
    wl_view_history: "View history", "Verlauf anzeigen";
    wl_vote: "Review vote", "Abstimmung prüfen";
    wl_voted: "View vote", "Abstimmung anzeigen";
    wl_votes_wait: "Waiting for approvals", "Warte auf Zustimmungen";
    wl_votes: "{n} of {m} approvals", "{n} von {m} Zustimmungen";
    wl_all: "All {n} members must be online for setup.", "Zur Einrichtung müssen alle {n} Mitglieder online sein.";
    wl_submitting: "Submitting proposal", "Vorschlag wird eingereicht";
    wl_suggested: "Suggested by a member", "Von einem Mitglied vorgeschlagen";
    wl_scope: "One node for all republics on this device.", "Ein Node für alle Republiken auf diesem Gerät.";
    wl_open_setup: "View setup", "Einrichtung anzeigen";
    wl_details: "Technical details", "Technische Details";
    wl_qr: "Monero deposit address as QR code", "Monero-Empfangsadresse als QR-Code";
    wl_confirming_tx: "Pending", "Ausstehend";
    wl_confirmed_tx: "Confirmed", "Bestätigt";
    wl_locked_tx: "Waiting for unlock", "Warte auf Freigabe";
    wl_unknown_tx: "Status unknown", "Status unbekannt";
    wl_excluded: "Excluded from balance", "Nicht im Kassenstand enthalten";
    wl_title_balance: "Balance", "Kassenstand";
    wl_pending: "pending", "ausstehend";
    wl_set_up: "Propose setup", "Einrichtung vorschlagen";
    wl_seal_title: "Seal the purse", "Kasse besiegeln";
    wl_not_visible: "Balance not visible yet", "Kassenstand noch nicht sichtbar";
    wl_title_receive: "Receive", "Empfangen";
    wl_copy: "Copy address", "Adresse kopieren";
    wl_no_address: "No purse yet", "Noch keine Kasse";
    wl_title_history: "History", "Verlauf";
    wl_copy_txid: "Copy transaction ID", "Transaktions-ID kopieren";
    wl_empty_history: "Nothing received yet", "Noch nichts empfangen";
    wl_dust_one: "Dust: {n} tiny payment ({xmr}) - often sent to track a wallet, shown together", "Staub: {n} Kleinstzahlung ({xmr}) - oft gesendet, um eine Kasse zu verfolgen, zusammen gezeigt";
    wl_dust: "Dust: {n} tiny payments ({xmr}) - often sent to track a wallet, shown together", "Staub: {n} Kleinstzahlungen ({xmr}) - oft gesendet, um eine Kasse zu verfolgen, zusammen gezeigt";
    wl_title_send: "Send (unavailable)", "Senden (gesperrt)";
    wl_send_locked: "Spending is not available yet.", "Ausgeben ist noch nicht verfügbar.";
    wl_title_details: "Votes & details", "Abstimmungen & Details";
    wl_node: "Node", "Node";
    wl_height: "Height", "Höhe";
    wl_network: "Network", "Netzwerk";
    wl_parts_held: "Key parts held", "Schlüsselteile gehalten";
    wl_part_held: "key part", "Schlüsselteil";
    wl_part_view: "view only", "nur ansehen";
    wl_part_unknown: "unknown", "unbekannt";
    wl_paused_update: "Scanning paused: update needed", "Abgleich pausiert: Update nötig";
    wl_node_fault: "Node fault", "Node-Fehler";
    wl_node_offline: "Node not reachable", "Node nicht erreichbar";
    wl_no_node: "none", "keiner";
    wl_title_settings: "Node", "Node";
    wl_choose_node: "Choose a node", "Node wählen";
    wl_use: "Use", "Verwenden";
    wl_waiting: "Waiting for members", "Warte auf Mitglieder";
    wl_missing: "Missing:", "Es fehlen:";
    wl_creating: "Creating the purse", "Kasse wird erstellt";
    wl_confirming: "Confirming", "Bestätigung";
    wl_sealing: "Sealing", "Besiegeln";
    wl_ready: "The purse is ready", "Die Kasse steht";
    wl_address_pending: "Address pending - waits for all members", "Adresse ausstehend - wartet auf alle Mitglieder";
    wl_try_again: "Try again", "Erneut versuchen";
    wl_not_running: "Set-up not running", "Einrichtung läuft nicht";
    wl_online: "Everyone must be online.", "Alle müssen online sein.";
    wl_agree: "Agree", "Zustimmen";
    wl_decline: "Decline", "Ablehnen";
    wl_stage_title: "Purse", "Kasse";
    wl_r_offline_one: "is not ready", "ist nicht bereit";
    wl_r_offline_many: "are not ready", "sind nicht bereit";
    wl_r_declined: "declined", "hat abgelehnt";
    wl_r_restart: "A member restarted", "Ein Mitglied hat neu gestartet";
    wl_r_invalid: "A member sent bad data", "Ein Mitglied hat fehlerhafte Daten gesendet";
    wl_r_mismatch: "Members saw different data", "Mitglieder sahen verschiedene Daten";
    wl_r_storage: "Could not save the key part", "Schlüsselteil nicht gespeichert";
    wl_r_stopped: "Set-up stopped", "Einrichtung abgebrochen";
    wl_bad_url: "not a node address", "keine Node-Adresse";
    wl_cn_title: "Use a clearnet node?", "Einen Clearnet-Node benutzen?";
    wl_cn_title_local: "Use a local node?", "Einen lokalen Node benutzen?";
    wl_cn_body_tor: "Not a .onion service: its operator sees which blocks this node reads and when it is online. Tor hides your IP address - the endpoint stays in someone else's hands.", "Kein .onion-Dienst: Sein Betreiber sieht, welche Blöcke dieser Knoten liest und wann er online ist. Tor verbirgt deine IP-Adresse - der Endpunkt bleibt in fremder Hand.";
    wl_cn_body_plain: "Not a .onion service: its operator sees your IP address, which blocks this node reads and when it is online. Tor is off, so nothing hides where you connect from.", "Kein .onion-Dienst: Sein Betreiber sieht deine IP-Adresse, welche Blöcke dieser Knoten liest und wann er online ist. Tor ist aus, nichts verbirgt, von wo du dich verbindest.";
    wl_cn_body_local: "This node is on your machine or local network - reached directly, Tor is not involved. Whoever runs it still sees which blocks this node reads and when it is online.", "Dieser Node liegt auf deinem Rechner oder lokalen Netz - er wird direkt erreicht, ohne Tor. Wer ihn betreibt, sieht trotzdem, welche Blöcke dieser Knoten liest und wann er online ist.";
    wl_cn_plaintext: "Plain http://: anyone on the path sees the traffic and can alter it.", "Reines http://: Jeder auf dem Weg sieht den Verkehr und kann ihn verändern.";
    wl_cn_ack: "I understand this and want to use the node.", "Ich habe das verstanden und will den Node benutzen.";
    wl_cn_confirm: "Confirm node", "Node bestätigen";
    wl_loss_title: "Key part damaged", "Schlüsselteil beschädigt";
    wl_loss_body: "The key part file is unreadable. Set it aside to continue; older backups keep their copy.", "Die Schlüsselteil-Datei ist unlesbar. Beiseitelegen, um weiterzumachen; ältere Backups behalten ihre Kopie.";
    wl_loss_confirm: "Set aside", "Beiseitelegen";
    // the Consulate
    feat_consulate: "Consulate", "Konsulat";
    feat_d_consulate: "requests of outside clients, answered by the DAO", "Anfragen von außen, die die DAO beantwortet";
    feat_bots: "Bots", "Bots";
    feat_d_bots: "customers write over a messenger, the DAO votes on each reply", "Kunden schreiben über einen Messenger, die DAO stimmt über jede Antwort ab";
    cs_title_requests: "Requests", "Anfragen";
    cs_title_keys: "API keys", "API-Schlüssel";
    cs_waiting: "Waiting", "Wartend";
    cs_discussion: "Discussion / vote", "Diskussion / Abstimmung";
    cs_done: "Done", "Erledigt";
    cs_discarded: "Discarded", "Verworfen";
    cs_ended: "Withdrawn or ended", "Zurückgezogen oder beendet";
    cs_search: "Search", "Suchen";
    cs_all_states: "All states", "Alle Zustände";
    cs_all_keys: "All keys", "Alle Schlüssel";
    cs_both_ways: "Both directions", "Beide Richtungen";
    cs_incoming: "Incoming", "Eingehend";
    cs_outgoing: "Outgoing", "Ausgehend";
    cs_my_vote: "My vote missing", "Meine Stimme fehlt";
    cs_new_message: "Propose message", "Nachricht vorschlagen";
    cs_col_received: "Received", "Eingang";
    cs_col_text: "Request", "Anfrage";
    cs_col_key: "Key", "Schlüssel";
    cs_col_state: "Status", "Status";
    cs_col_active: "Activity", "Aktivität";
    cs_empty: "Nothing here", "Nichts hier";
    cs_range: "{a}-{b} of {n}", "{a}-{b} von {n}";
    cs_st_discussion: "Discussion", "Diskussion";
    cs_st_vote: "Vote", "Abstimmung";
    cs_st_decided: "Decided", "Entschieden";
    cs_st_answered: "Answered", "Beantwortet";
    cs_st_sent: "Sent", "Gesendet";
    cs_st_fetched: "Fetched", "Abgeholt";
    cs_st_withdrawn: "Withdrawn", "Zurückgezogen";
    cs_st_revoked: "Key revoked", "Schlüssel gesperrt";
    cs_st_dropped: "Not sent", "Nicht gesendet";
    cs_st_open: "Open", "Offen";
    cs_withdrawal: "Withdrawal requested", "Rückzug angefragt";
    cs_unseen: "Hidden from agents", "Für Agenten verborgen";
    cs_unseen_note: "agents do not see it", "Agenten sehen ihn nicht";
    xf_logo: "Logo", "Logo";
    xf_files: "Files", "Dateien";
    xf_awaited: "Files still under way", "Dateien noch unterwegs";
    xf_preview: "Preview…", "Vorschau…";
    xf_save: "Save as…", "Speichern unter…";
    xf_release: "Release file…", "Datei freigeben…";
    xf_show: "Show", "Zeigen";
    xf_remove: "Remove", "Entfernen";
    xf_attach: "Attach files…", "Dateien anhängen…";
    xf_coming: "Taking the files in…", "Dateien werden übernommen…";
    xf_partner_old: "This partner cannot take files yet", "Dieser Partner kann noch keine Dateien empfangen";
    xf_no_preview: "No preview: not a readable PNG, JPEG, WebP or text", "Keine Vorschau: kein lesbares PNG, JPEG, WebP oder Text";
    xf_marks: "Hidden characters are shown as [U+…]", "Unsichtbare Zeichen stehen als [U+…] da";
    xf_own_logo: "Partners see our logo", "Partner sehen unser Logo";
    xf_logo_waits: "Logo not shown yet, older build: {}", "Logo noch nicht sichtbar, älterer Build: {}";
    xf_logo_unfit: "Logo not shown: over 200 KB or no PNG, JPEG or WebP", "Logo nicht sichtbar: über 200 KB oder kein PNG, JPEG oder WebP";
    xf_room: "Space for files from outside (GB)", "Platz für Dateien von außen (GB)";
    xf_bytes_hint: "Counts text, JSON and files together. With files, 5000000 (5 MB) is a good start.", "Zählt Text, JSON und Dateien zusammen. Mit Dateien sind 5000000 (5 MB) ein guter Anfang.";
    xf_no_room: "No room on this seat", "Kein Platz auf diesem Sitz";
    xf_under_way: "Under way: {a} of {b}", "Unterwegs: {a} von {b}";
    xf_about_min: "about {} min", "etwa {} Min.";
    xf_about_h: "about {} h", "etwa {} Std.";
    xf_not_checkable: "Check: cannot read this file - release it by hand", "Prüfung: kann diese Datei nicht lesen - von Hand freigeben";
    xf_expired: "Upload expired - attach again", "Upload abgelaufen - neu anhängen";
    xf_of: "{a} of {b}", "{a} von {b}";
    xf_sum: "{n} of {m} files, {s}", "{n} von {m} Dateien, {s}";
    xf_ask_body: "From outside. {}", "Von außen. {}";
    xf_release_body: "Agents of this seat may then read it. It holds for this seat only.", "Agenten dieses Sitzes dürfen sie dann lesen. Das gilt nur für diesen Sitz.";
    xf_saved: "File saved", "Datei gespeichert";
    xf_failed: "That did not work with this file", "Mit dieser Datei ging das nicht";
    xf_exists: "There is a file of that name - choose another", "Eine Datei dieses Namens gibt es schon - wähle einen anderen";
    cs_check_again: "Check again", "Erneut prüfen";
    cs_release_btn: "Release for my agent", "Für meinen Agenten freigeben";
    cs_release_title: "Release this text for my agent?", "Diesen Text für meinen Agenten freigeben?";
    cs_release_body: "It holds for this seat's agent only. The check did not let the text pass.", "Das gilt nur für den Agenten dieses Sitzes. Die Prüfung hat den Text nicht durchgelassen.";
    cs_seen_note: "agents see it", "Agenten sehen ihn";
    cs_ck_off: "Check is off", "Prüfung ist aus";
    cs_ck_waiting: "Check pending", "Prüfung steht aus";
    cs_ck_ok: "Automatic check passed", "Automatische Prüfung bestanden";
    cs_ck_rejected: "Check: rejected", "Prüfung: abgelehnt";
    cs_ck_failed: "Check: failed", "Prüfung: fehlgeschlagen";
    cs_ck_stopped: "Check: failed three times, no more tries", "Prüfung: dreimal fehlgeschlagen, kein weiterer Versuch";
    cs_ck_unchecked: "Not checked", "Nicht geprüft";
    cs_ck_not_set_up: "Check: not set up", "Prüfung: nicht eingerichtet";
    cs_ck_released: "Released for this seat's agent", "Für den Agenten dieses Sitzes freigegeben";
    cs_released: "Released for this seat's agent", "Für den Agenten dieses Sitzes freigegeben";
    cs_asked_again: "Will be checked again", "Wird erneut geprüft";
    cs_revised: "Answer taken back", "Antwort zurückgenommen";
    cs_unsynced: "Not synchronised - voting paused", "Nicht synchron - Abstimmung ruht";
    cs_paused: "Paused", "Pausiert";
    cs_paused_note: "Paused - no new requests, nothing leaves", "Pausiert - keine neuen Anfragen, nichts geht hinaus";
    cs_loading: "Content still loading", "Inhalt lädt noch";
    cs_expired: "Expired", "Abgelaufen";
    cs_left: "No longer in this filter: {}", "Nicht mehr im Filter: {}";
    cs_outside: "External content", "Externer Inhalt";
    cs_via: "came in through", "eingegangen über";
    cs_request: "Request", "Anfrage";
    cs_message: "Message", "Nachricht";
    cs_answer: "Answer", "Antwort";
    cs_approach: "Approach", "Vorgehen";
    cs_version: "{kind} {a} of {b}", "{kind} {a} von {b}";
    cs_no_version: "No answer yet", "Noch keine Antwort";
    cs_preview: "External preview", "Außenansicht";
    cs_sees: "The client sees", "Der Client sieht";
    cs_propose_answer: "Propose answer", "Antwort vorschlagen";
    cs_propose_approach: "Propose approach", "Vorgehen vorschlagen";
    cs_discard: "Propose discarding", "Verwerfen vorschlagen";
    cs_follow_up: "Propose follow-up", "Nachtrag vorschlagen";
    cs_text: "Text", "Text";
    cs_json: "JSON (optional)", "JSON (optional)";
    cs_about: "Refers to {}", "Bezug: {}";
    cs_about_missing: "not here", "nicht hier";
    cs_release: "Released at the latest in {} min", "Freigabe spätestens in {} min";
    cs_held: "Release waits: {}", "Freigabe wartet: {}";
    cs_forgotten: "Never released: no longer on record", "Nie freigegeben: nicht mehr verzeichnet";
    cs_not_synced: "Not synchronised", "Nicht synchron";
    cs_h_paused: "paused", "pausiert";
    cs_h_off: "switched off", "ausgeschaltet";
    cs_h_chain: "chain not settled", "Kette nicht geklärt";
    cs_back: "Back to list", "Zurück zur Liste";
    cs_pick: "Choose an entry", "Eintrag wählen";
    cs_choose: "Choose a request or message", "Anfrage oder Nachricht auswählen";
    cs_all: "All", "Alle";
    cs_mine: "For me", "Für mich";
    cs_closed: "Closed", "Abgeschlossen";
    cs_to_check: "Check needed", "Prüfung nötig";
    cs_unanswered: "No answer proposed", "Ohne Antwortvorschlag";
    cs_owed: "Your vote is missing: {}", "Deine Stimme fehlt: {}";
    cs_show: "Show", "Anzeigen";
    cs_online: "{a} seats online, {b} needed", "{a} Sitze online, {b} benötigt";
    cs_p_received: "Received", "Eingang";
    cs_p_decision: "Decision", "Beschluss";
    cs_p_release: "Release", "Freigabe";
    cs_p_pickup: "Pickup", "Abholung";
    cs_v_rejected: "Not accepted", "Nicht angenommen";
    cs_v_no_vote: "No vote", "Keine Abstimmung";
    cs_compare: "Compare", "Vergleichen";
    cs_compare_end: "End comparison", "Vergleich beenden";
    cs_same: "No difference", "Kein Unterschied";
    cs_cut: "Too long to compare in full", "Zu lang für einen vollständigen Vergleich";
    cs_differ_json: "JSON", "JSON";
    cs_more: "More actions", "Weitere Aktionen";
    cs_requests_of: "Show requests", "Anfragen anzeigen";
    cs_jump_back: "Previous view", "Vorherige Ansicht";
    cs_valid: "Valid", "Gültig";
    cs_way: "Direction", "Richtung";
    cs_not_found: "Not in the current results: {}", "Nicht in den aktuellen Treffern: {}";
    cs_ck_unknown: "Check not known - counts as hidden from agents", "Prüfung nicht bekannt - gilt als für Agenten verborgen";
    cs_secret_waits: "A new API key waits in the republic it belongs to", "Ein neuer API-Key wartet in seiner Republik";
    cs_changed: "Changed meanwhile - nothing was sent", "Inzwischen geändert - nichts gesendet";
    cs_none_mine: "Nothing needs you right now", "Aktuell ist keine Aktion von dir nötig";
    cs_none_closed: "Nothing is closed yet", "Noch nichts abgeschlossen";
    cs_none_key: "No usable API key - no client can write", "Kein nutzbarer API-Schlüssel - kein Client kann schreiben";
    cs_none_yet: "No requests have come in yet", "Noch keine Anfragen eingegangen";
    cs_manage_keys: "Manage API keys", "API-Schlüssel verwalten";
    cs_no_send_key: "No usable API key", "Kein nutzbarer API-Schlüssel";
    // the bots' customers
    bc_title: "Customers", "Kunden";
    bc_all_bots: "All bots", "Alle Bots";
    bc_none: "No customers yet", "Noch keine Kunden";
    bc_pick: "Choose a customer", "Einen Kunden wählen";
    bc_gone: "Not here any more", "Nicht mehr vorhanden";
    bc_no_talk: "Nothing written yet", "Noch nichts geschrieben";
    bc_notes: "Notes of the members", "Notizen der Mitglieder";
    bc_open_n: "{} open", "{} offen";
    bc_blocked: "Blocked", "Gesperrt";
    bc_ended: "Ended", "Beendet";
    bc_left: "Left the bot", "Hat den Bot verlassen";
    bc_held_until: "Held until {}", "Angehalten bis {}";
    bc_pending: "Being admitted", "Wird aufgenommen";
    bc_left_out: "{} not brought along", "{} nicht übernommen";
    bc_deleted: "Deleted by the customer", "Vom Kunden gelöscht";
    bc_why_large: "too large", "zu groß";
    bc_why_gone: "no longer there", "nicht mehr vorhanden";
    bc_why_refused: "refused", "abgelehnt";
    bc_om_video: "Video", "Video";
    bc_om_audio: "Audio", "Audio";
    bc_om_document: "File", "Datei";
    bc_om_photo: "Picture", "Bild";
    bc_om_sticker: "Sticker", "Sticker";
    bc_om_location: "Location", "Standort";
    bc_om_contact: "Contact", "Kontakt";
    bc_om_poll: "Poll", "Umfrage";
    bc_om_card: "Card", "Karte";
    bc_om_other: "Content", "Inhalt";
    bc_edited: "Edited message", "Bearbeitete Nachricht";
    bc_conflict: "Two versions of this message came in", "Diese Nachricht kam in zwei Fassungen an";
    bc_version_n: "Version {}", "Fassung {}";
    bc_ev_open: "Open", "Offen";
    bc_ev_answered: "Answered", "Beantwortet";
    bc_ev_closed: "Closed", "Geschlossen";
    bc_rp_vote: "Up for a vote", "In Abstimmung";
    bc_rp_dropped: "Not accepted", "Nicht angenommen";
    bc_rp_decided: "Decided, not sent yet", "Beschlossen, noch nicht gesendet";
    bc_rp_parts: "{a} of {b} parts sent", "{a} von {b} Teilen gesendet";
    bc_rp_doubt: "Unclear whether it arrived", "Unklar, ob es ankam";
    bc_rp_done: "Sent", "Gesendet";
    bc_rp_cancelled: "Cancelled", "Abgebrochen";
    bc_rp_expired: "Expired", "Abgelaufen";
    bc_rp_left: "The customer left", "Kunde hat den Bot verlassen";
    bc_stop_waits: "Waits for the block to be final", "Wartet, bis der Block endgültig ist";
    bc_stop_displaced: "Pushed out by newer replies", "Von neueren Antworten verdrängt";
    bc_stop_paused: "The bot is paused", "Der Bot ist pausiert";
    bc_stop_over: "Written before the customer was let in anew", "Vor der erneuten Aufnahme geschrieben";
    bc_stop_earlier: "An earlier reply goes first", "Eine frühere Antwort geht vor";
    bc_stop_doubt: "Somebody has to look whether it arrived", "Jemand muss nachsehen, ob es ankam";
    bc_stop_seats: "Known to {a} of {b} members needed", "{a} von {b} nötigen Mitgliedern wissen davon";
    bc_stop_contradicts: "The bridge told two different things", "Die Bridge meldete Widersprüchliches";
    bc_closes: "Messages answered: {}", "Beantwortete Nachrichten: {}";
    bc_part_refused: "Part {} refused", "Teil {} abgelehnt";
    bc_part_doubt: "Part {} unclear", "Teil {} unklar";
    bc_open_line: "Customers: {} open", "Kunden: {} offen";
    bc_quotes: "It may quote a text that did not pass the check", "Kann einen Text zitieren, der nicht durch die Prüfung kam";
    bc_reply: "Reply", "Antworten";
    bc_reply_n: "Reply to {}", "{} beantworten";
    bc_others: "Other messages to this customer: {}", "Andere Nachrichten an diesen Kunden: {}";
    bc_ot_open: "{} open", "{} offen";
    bc_ot_way: "{} under way", "{} unterwegs";
    bc_ot_sent: "{a} sent, the last one written {b}", "{a} gesendet, die letzte geschrieben {b}";
    bc_reply_none: "Answers no message", "Beantwortet keine Nachricht";
    bc_days: "Valid for how many days", "Wie viele Tage gültig";
    bc_tick: "Answer this", "Beantworten";
    bc_note: "My note", "Meine Notiz";
    bc_note_hint: "All members read it. Empty: it goes.", "Alle Mitglieder lesen sie. Leer: sie verschwindet.";
    bc_save: "Save", "Speichern";
    bc_saved: "Saved", "Gespeichert";
    bc_hold: "Hold", "Anhalten";
    bc_hold_body: "At once, without a vote: nothing comes in and no reply begins. Only once until their record changes.", "Sofort, ohne Abstimmung: Nichts kommt herein, keine Antwort beginnt. Nur einmal, bis sich der Eintrag ändert.";
    bc_hold_hours: "For how many hours (up to 72)", "Wie viele Stunden (bis 72)";
    bc_hold_off: "End my hold", "Mein Anhalten beenden";
    bc_held: "Held", "Angehalten";
    bc_hold_over: "Your hold has ended", "Dein Anhalten ist beendet";
    bc_block: "Block", "Sperren";
    bc_block_body: "Their open messages close and nothing more is sent to them.", "Offene Nachrichten werden geschlossen, nichts wird mehr gesendet.";
    bc_back: "Let back in", "Wieder zulassen";
    bc_end: "End", "Beenden";
    bc_end_body: "They are forgotten here. Only a new invitation lets them in again.", "Der Kunde wird hier vergessen. Nur eine neue Einladung lässt ihn wieder herein.";
    bc_limits: "Limits", "Grenzen";
    bo_t_new: "New bot: {}", "Neuer Bot: {}";
    bo_t_change: "Change bot: {}", "Bot ändern: {}";
    bo_t_pause: "Pause bot: {}", "Bot pausieren: {}";
    bo_t_end: "End bot: {}", "Bot beenden: {}";
    bo_t_invite: "Invite a customer", "Kunden einladen";
    bo_t_invite_end: "End invitation {}", "Einladung {} beenden";
    bo_t_admit: "Let in customer {}", "Kunden {} zulassen";
    bo_t_customer: "Change customer {}", "Kunden {} ändern";
    bo_t_block: "Block customer {}", "Kunden {} sperren";
    bo_t_leave: "End customer {}", "Kunden {} beenden";
    bo_t_import: "Let in {} customers", "{} Kunden aufnehmen";
    bo_t_reply: "Reply to customer {}", "Antwort an Kunden {}";
    bo_n_machine: "Bridge: {}", "Bridge: {}";
    bo_n_until: "Valid until {}", "Gültig bis {}";
    bo_n_second: "Letting them in takes a vote of its own", "Die Aufnahme braucht eine eigene Abstimmung";
    bc_rp_mailed: "Handed to the mail server", "An den Mailserver übergeben";
    bo_title: "Bots", "Bots";
    bo_none: "No bots yet", "Noch keine Bots";
    bo_on: "Running", "In Betrieb";
    bo_paused: "Paused", "Pausiert";
    bo_rests: "The Consulate rests", "Das Konsulat ruht";
    bo_no_bridge: "No bridge yet", "Noch keine Bridge";
    bo_no_secret: "The bot's secret has not reached this seat yet", "Das Geheimnis des Bots ist noch nicht bei diesem Sitz";
    bo_customers: "customers: {}", "Kunden: {}";
    bo_contact: "Last contact: {}", "Letzter Kontakt: {}";
    bo_contact_other: "Last data from the bridge: {}", "Letzte Daten von der Bridge: {}";
    bo_no_contact: "No contact yet", "Noch kein Kontakt";
    bo_files: "A message with its files: up to {}", "Eine Nachricht mit Dateien: bis {}";
    bo_files_small: "Files hardly fit: only {} per message", "Dateien passen kaum: nur {} je Nachricht";
    bo_raise: "Raise the limit", "Grenze anheben";
    bo_new: "New bot", "Neuer Bot";
    bo_new_key: "API key for a bridge", "API-Schlüssel für eine Bridge";
    bo_key_desc: "Bot bridge", "Bot-Bridge";
    bo_name: "Name", "Name";
    bo_messenger: "Messenger", "Messenger";
    bo_account: "Account there, never a token", "Konto dort, nie ein Token";
    bo_tenant: "Tenant ID of the organisation", "Mandanten-ID der Organisation";
    bo_app: "Application ID of the bot, never its secret", "Anwendungs-ID des Bots, nie sein Geheimnis";
    bo_key: "API key of the bridge", "API-Schlüssel der Bridge";
    bo_later: "Later", "Später";
    bo_no_key: "There is no API key yet.", "Es gibt noch keinen API-Schlüssel.";
    bo_pk: "Machine key of the bridge", "Maschinenschlüssel der Bridge";
    bo_bridge: "Bridge", "Bridge";
    bo_bridge_body: "Another machine needs a new API key. Revoke the old one as well.", "Eine andere Maschine braucht einen neuen API-Schlüssel. Den alten auch widerrufen.";
    bo_rename: "Rename", "Umbenennen";
    bo_pause: "Pause", "Pausieren";
    bo_pause_body: "Nothing is taken in and no reply begins.", "Nichts wird angenommen, keine Antwort beginnt.";
    bo_resume: "Resume", "Fortsetzen";
    bo_end: "End", "Beenden";
    bo_end_body: "For good: its customers and invitations end with it.", "Endgültig: Kunden und Einladungen enden mit ihm.";
    bo_invites: "Open invitations", "Offene Einladungen";
    bo_invite: "Invite", "Einladen";
    bo_invite_body: "For one customer. After the vote you can show the code once.", "Für einen Kunden. Nach der Abstimmung kannst du den Code einmal anzeigen.";
    bo_invite_end: "End invitation", "Einladung beenden";
    bo_add: "Add by address", "Mailkontakte";
    bo_add_body: "Only people who asked for mail. A typing mistake goes to a stranger.", "Nur wer Mails haben will. Ein Tippfehler geht an Fremde.";
    bo_addresses: "Addresses, one per line, at most 64", "Adressen, eine je Zeile, höchstens 64";
    bo_people: "Add colleagues", "Aufnehmen";
    bo_people_body: "Of the bot's own organisation only. The bot can only answer: they write first.", "Nur aus der Organisation des Bots. Der Bot kann nur antworten: Sie schreiben zuerst.";
    bo_people_rows: "User object ID and name, one person per line, at most 1024", "Benutzerobjekt-ID und Name, eine Person je Zeile, höchstens 1024";
    bo_too_old: "Too old to read the list, no vote from: {}", "Zu alt für die Liste, keine Stimme von: {}";
    bo_import: "Take over customers", "Kunden übernehmen";
    bo_import_body: "From the file that molt-bridge export wrote for the same account.", "Aus der Datei, die molt-bridge export für dasselbe Konto geschrieben hat.";
    bo_import_path: "File on this machine", "Datei auf diesem Rechner";
    bo_lists: "Lists of customers", "Kundenlisten";
    bo_im_to: "To the bot {}", "Zum Bot {}";
    bo_im_names: "The names are the list's own, no proof", "Die Namen stammen aus der Liste, kein Nachweis";
    bo_im_voting: "vote open", "Abstimmung offen";
    bo_im_open: "being let in", "werden aufgenommen";
    bo_im_stuck: "nobody more can come in, propose a new list without the known ones", "niemand kommt mehr hinzu, neue Liste ohne die bekannten vorschlagen";
    bo_im_away: "The list is not on this seat yet", "Die Liste ist noch nicht bei diesem Sitz";
    bo_im_known: "{} (known already)", "{} (schon bekannt)";
    bo_im_blocked: "{} (comes in blocked)", "{} (kommt gesperrt hinzu)";
    bo_im_known_blocked: "{} (known already, comes in blocked)", "{} (schon bekannt, kommt gesperrt hinzu)";
    bo_im_blocked_n: "come in blocked: {}", "kommen gesperrt hinzu: {}";
    bo_im_known_n: "known already: {}", "schon bekannt: {}";
    bo_by_seats: "The seats sign by themselves", "Die Sitze signieren von selbst";
    bo_second: "Vote on letting them in too", "Auch über die Aufnahme abstimmen";
    bo_second_short: "second vote", "zweite Abstimmung";
    bo_reveal: "Show code", "Code anzeigen";
    bo_code: "Invitation code", "Einladungscode";
    bo_code_link: "Link: https://t.me/<username of the bot>?start=<code>. For this one customer only.", "Link: https://t.me/<Benutzername des Bots>?start=<Code>. Nur für diesen einen Kunden.";
    bo_code_note: "The customer sends it to the bot. For this one customer only.", "Der Kunde schickt ihn an den Bot. Nur für diesen einen Kunden.";
    // both features (communication.slint)
    cm_loading: "Loading", "Wird geladen";
    cm_failed: "Could not be read", "Abruf fehlgeschlagen";
    cm_stale: "Not up to date - reading failed", "Nicht aktuell - Abruf fehlgeschlagen";
    cm_retry: "Try again", "Erneut versuchen";
    cm_behind: "Still catching up - entries can be missing", "Wird noch abgeglichen - Einträge können fehlen";
    cm_no_hits: "No matches", "Keine Treffer";
    cm_reset: "Reset filters", "Filter zurücksetzen";
    cm_step_done: "done", "erledigt";
    cm_step_now: "now", "jetzt";
    cm_step_next: "to come", "steht aus";
    cm_step_ended: "ended", "beendet";
    cm_more_hints: "more", "weitere";
    cm_less_hints: "Fewer", "Weniger";
    cm_propose: "Propose to the DAO", "Der DAO vorschlagen";
    cs_open_request: "Open request", "Anfrage öffnen";
    cs_open_of: "{a} of {b} open", "{a} von {b} offen";
    cs_new_key: "New key", "Neuer Schlüssel";
    cs_desc: "Description", "Beschreibung";
    cs_l_open: "Open requests", "Offene Anfragen";
    cs_l_bytes: "Bytes per request", "Bytes je Anfrage";
    cs_l_min: "Requests per minute", "Anfragen je Minute";
    cs_l_hour: "Requests per hour", "Anfragen je Stunde";
    cs_l_polls: "Polls per minute", "Abfragen je Minute";
    cs_limits_line: "{o} open, {b} each · {m} per minute, {h} per hour · {p} polls per minute", "{o} offen, je {b} · {m} pro Minute, {h} pro Stunde · {p} Abfragen pro Minute";
    cs_keep_line: "closed requests stay {} h", "geschlossene Anfragen bleiben {} h";
    cs_dao_default: "Default", "Standard";
    cs_own: "own value", "eigener Wert";
    cs_stopped: "Revocation up for a vote - stopped on this seat", "Sperrung in Abstimmung - auf diesem Sitz schon gesperrt";
    cs_overlap: "Old key works until {}", "Alter Schlüssel gilt bis {}";
    cs_reveal: "Show key", "Schlüssel anzeigen";
    cs_once: "Shown once - copy it now", "Nur einmal sichtbar - jetzt kopieren";
    cs_close: "Close", "Schließen";
    cs_edit: "Edit", "Bearbeiten";
    cs_renew_short: "Renew", "Erneuern";
    cs_renew: "Renew key", "Schlüssel erneuern";
    cs_renew_hours: "Old key still works (hours)", "Alter Schlüssel gilt weiter (Stunden)";
    cs_revoke_short: "Revoke", "Sperren";
    cs_revoke: "Revoke key - open requests close", "Schlüssel sperren - offene Anfragen schließen";
    cs_limits: "Limits", "Grenzen";
    cs_keep_hours: "Keep closed requests (hours)", "Geschlossene Anfragen behalten (Stunden)";
    cs_bad_number: "Not a valid number", "Keine gültige Zahl";
    cs_col_name: "Name", "Name";
    cs_col_short: "Short", "Kurz";
    cs_col_open: "Open requests", "Offen";
    cs_col_limits: "Limits", "Grenzen";
    cs_col_changed: "Last change", "Geändert";
    cs_key_waits: "new secret to show", "neuer Schlüssel wartet";
    cs_key_stopped: "revocation in a vote", "Sperrung in Abstimmung";
    cs_key_overlap: "renewed, the old one still works", "erneuert, der alte gilt noch";
    cs_keys_of: "{a} of {b} keys", "{a} von {b} Schlüsseln";
    cs_keys_full: "All {} keys are in use - revoke one first", "Alle {} Schlüssel sind vergeben - erst einen sperren";
    cs_vault_entry: "Vault entry with this name: by {s}", "Vault-Eintrag mit diesem Namen: von {s}";
    cs_vault_open: "vote open", "Abstimmung offen";
    cs_vault_old: "before the last renewal", "vor der letzten Erneuerung";
    cs_vault_put: "Put into the Vault", "In den Vault legen";
    cs_vault_note: "A vote of its own. Whoever reads it can act as this client.", "Eine eigene Abstimmung. Wer ihn liest, kann als dieser Client auftreten.";
    cs_vault_named: "Name in the Vault", "Name im Vault";
    cs_vault_proposed: "Up for a vote in the Vault", "Im Vault zur Abstimmung";
    cs_vault_inside: "In the Vault", "Liegt im Vault";
    cs_vault_failed: "The vote ended without a deposit", "Die Abstimmung endete ohne Ablage";
    cs_secret_old: "Out of date - the key was renewed or revoked", "Veraltet - der Schlüssel wurde erneuert oder gesperrt";
    cs_sort: "Sort by", "Sortieren nach";
    cs_no_keys: "No API keys yet", "Noch keine API-Schlüssel";
    cs_revoked_n: "Revoked for good: {}", "Endgültig gesperrt: {}";
    cs_pause: "Propose pause", "Pause vorschlagen";
    cs_resume: "Propose resuming", "Fortsetzen vorschlagen";
    cs_off_short: "Switch off", "Abschalten";
    cs_off: "Switch off - discards open requests", "Abschalten - verwirft offene Anfragen";
    cs_switch_on: "Switch on", "Einschalten";
    cs_since: "Discussion before {} is not on this seat", "Diskussion vor {} liegt hier nicht vor";
    cs_t_key_new: "New API key: {}", "Neuer API-Schlüssel: {}";
    cs_t_key: "API key: {}", "API-Schlüssel: {}";
    cs_t_revoke: "Revoke API key: {}", "API-Schlüssel sperren: {}";
    cs_t_limits: "API key limits", "Grenzen der API-Schlüssel";
    cs_t_on: "Consulate: switch on", "Konsulat: einschalten";
    cs_t_paused: "Consulate: pause", "Konsulat: pausieren";
    cs_t_off: "Consulate: switch off", "Konsulat: abschalten";
    cs_t_answer: "Answer to {}", "Antwort auf {}";
    cs_t_approach: "Approach for {}", "Vorgehen für {}";
    cs_t_discard: "Discard request {}", "Anfrage verwerfen: {}";
    cs_t_message: "Message {}", "Nachricht {}";
    cs_n_secret: "New secret - the old one works for {} h", "Neues Geheimnis - das alte gilt noch {} h";
    // Diplomacy
    feat_diplomacy: "Diplomacy", "Diplomatie";
    feat_d_diplomacy: "messages with partner DAOs", "Nachrichten mit Partner-DAOs";
    dp_new_message: "Propose message", "Nachricht vorschlagen";
    dp_reply: "Propose reply", "Antwort vorschlagen";
    dp_hidden_chars: "Contains invisible characters not shown here", "Enthält unsichtbare Zeichen, die hier fehlen";
    dp_other_reply: "Another reply is already approved", "Eine andere Antwort ist schon angenommen";
    dp_all_partners: "All partners", "Alle Partner";
    dp_newest: "Newest first", "Neueste zuerst";
    dp_oldest: "Oldest first", "Älteste zuerst";
    dp_col_when: "Date", "Datum";
    dp_col_partner: "Partner", "Partner";
    dp_col_message: "Message", "Nachricht";
    dp_unread: "Unread", "Ungelesen";
    dp_unread_n: "{} unread", "{} ungelesen";
    dp_unread_1: "1 unread", "1 ungelesen";
    dp_ours: "Ours", "Von uns";
    dp_st_received: "Received", "Empfangen";
    dp_st_settling: "Decided - not final yet", "Beschlossen - noch nicht endgültig";
    dp_st_signing: "Waiting for signers - {a} online, {b} needed", "Wartet auf Unterzeichner - {a} online, {b} nötig";
    dp_st_sending: "Sending", "Wird zugestellt";
    dp_st_unconfirmed: "Unconfirmed since {}", "Unbestätigt seit {}";
    dp_st_delivered: "Delivered", "Zugestellt";
    dp_st_cancelled: "Cancelled", "Abgebrochen";
    dp_st_relink: "Cannot be sent - connect anew", "Nicht sendbar - neu verbinden";
    dp_st_held: "Held - paused", "Angehalten - pausiert";
    dp_c_new: "New - not decided", "Neu - nicht entschieden";
    dp_c_waiting: "Waiting for the partner's approval", "Wartet auf Zustimmung des Partners";
    dp_c_active: "Active", "Aktiv";
    dp_c_verify: "Partner has a new key - verify again", "Partner hat neuen Schlüssel - neu prüfen";
    dp_c_relink: "End this connection, then connect anew", "Diese Verbindung beenden, dann neu verbinden";
    dp_c_relink_why: "Partner does not know our new key", "Partner kennt unseren neuen Schlüssel nicht";
    dp_c_ended: "Ended by the partner", "Vom Partner beendet";
    dp_c_separated: "Ended by us", "Von uns beendet";
    dp_calls: "Calls itself {}", "Nennt sich {}";
    dp_calls_now: "Now calls itself {}", "Nennt sich jetzt {}";
    dp_fp: "Number of its key", "Nummer seines Schlüssels";
    dp_fp_new: "Number of its new key", "Nummer seines neuen Schlüssels";
    dp_fp_own: "Number of our key", "Nummer unseres Schlüssels";
    dp_fp_tell: "Tell the partner this number over another channel than the link", "Dem Partner diese Nummer über einen anderen Kanal als den Link nennen";
    dp_fp_old: "Number of our key before", "Nummer unseres vorigen Schlüssels";
    dp_fp_old_for: "Only for links made before the new key", "Nur für Links von vor dem neuen Schlüssel";
    dp_fp_older: "Read this number out to this partner, not the current one", "Diesem Partner diese Nummer nennen, nicht die aktuelle";
    dp_fp_newer: "Partner still has to compare our new number", "Partner muss unsere neue Nummer noch vergleichen";
    dp_fp_many: "Several new numbers - the partner must read out its own, enter only a matching one", "Mehrere neue Nummern - der Partner muss seine vorlesen, nur eine gleiche eingeben";
    dp_fp_unlisted: "Number not listed? End this connection, then connect anew.", "Nummer nicht dabei? Diese Verbindung beenden, dann neu verbinden.";
    dp_fp_others: "Other new numbers: {} - approve only the one the partner reads out", "Weitere neue Nummern: {} - nur der zustimmen, die der Partner vorliest";
    dp_fp_copy: "Copy number", "Nummer kopieren";
    dp_fp_compare: "Compare with the number the partner sees under Our DAO", "Mit der Nummer vergleichen, die der Partner unter Unsere DAO sieht";
    dp_fp_enter: "Ask the partner for the number of its key", "Den Partner nach der Nummer seines Schlüssels fragen";
    dp_key_unknown: "This seat knows no partner with this key", "Dieser Sitz kennt keinen Partner mit diesem Schlüssel";
    dp_no_relay: "No common relay", "Kein gemeinsames Relay";
    dp_relays: "Relays", "Relays";
    dp_text_missing: "Text not here yet", "Text noch nicht hier";
    dp_partner_wrote: "Partner wrote", "Partner schrieb";
    dp_original_missing: "The message it answers is not here", "Die beantwortete Nachricht ist nicht hier";
    dp_show_original: "Show original", "Original zeigen";
    dp_history: "History", "Verlauf";
    dp_history_with: "History with {}", "Verlauf mit {}";
    dp_take_back: "Propose taking back", "Rücknahme vorschlagen";
    dp_paused: "Paused - no message goes out", "Pausiert - keine Nachricht geht hinaus";
    dp_partners_told: "Partners are told", "Die Partner erfahren es";
    dp_gone: "No longer here", "Nicht mehr hier";
    dp_waits_final: "Decided - not final yet", "Beschlossen - noch nicht endgültig";
    dp_open: "Open", "Öffnen";
    dp_tab_book: "Partners", "Partner";
    dp_tab_dao: "Our DAO", "Unsere DAO";
    dp_link_new: "Create link - works once", "Link erstellen - gilt einmal";
    dp_link_import: "Import link", "Link einlesen";
    dp_link_title: "Invitation link", "Einladungslink";
    dp_link_renewed: "Our key was renewed - this number belongs to the link", "Unser Schlüssel wurde erneuert - diese Nummer gehört zum Link";
    dp_link_elsewhere: "Invitation link ready in the other DAO - open it there", "Einladungslink liegt in der anderen DAO bereit - dort öffnen";
    dp_link_imported: "Link imported", "Link importiert";
    dp_link_paste: "Link from the partner", "Link des Partners";
    dp_links_open: "Open links: {}", "Offene Links: {}";
    dp_no_partners: "No partners yet", "Noch keine Partner";
    dp_need_key: "No DAO key yet", "Noch kein DAO-Schlüssel";
    dp_loss: "This seat's share of the DAO key is lost - a new key needs every seat", "Der Anteil dieses Sitzes am DAO-Schlüssel geht verloren - ein neuer Schlüssel braucht alle Sitze";
    dp_loss_all: "Signing ends at once - every partner must be connected anew", "Signieren endet sofort - jeder Partner muss neu verbunden werden";
    dp_need_profile: "No profile yet", "Noch kein Profil";
    dp_need_card: "Contact card not signed yet", "Kontaktkarte noch nicht signiert";
    dp_propose_contact: "Propose contact", "Kontakt vorschlagen";
    dp_verify: "Verify new key", "Neuen Schlüssel prüfen";
    dp_name: "Our name for the partner", "Unser Name für den Partner";
    dp_limit: "Size limit", "Größenlimit";
    dp_limit_kb: "Limit per message, KB", "Limit pro Nachricht, KB";
    dp_limit_ours: "We proposed {}", "Wir schlagen {} vor";
    dp_limit_theirs: "{a} proposes a limit of {b}", "{a} schlägt ein Limit von {b} vor";
    dp_limit_now: "Now {}", "Jetzt {}";
    dp_end: "End connection", "Verbindung beenden";
    dp_end_body: "Final. Unsent messages are cancelled.", "Endgültig. Nicht gesendete Nachrichten werden abgebrochen.";
    dp_keep: "Keep history", "Verlauf behalten";
    dp_delete: "Delete history", "Verlauf löschen";
    dp_delete_body: "Cannot be undone", "Nicht rückgängig zu machen";
    dp_key: "DAO key", "DAO-Schlüssel";
    dp_key_none: "No key yet", "Noch kein Schlüssel";
    dp_key_no: "Key {a} - {b}", "Schlüssel {a} - {b}";
    dp_key_run: "Key being created", "Schlüssel entsteht";
    dp_key_missing: "Key being created - missing: {}", "Schlüssel entsteht - es fehlen: {}";
    dp_key_unsigned: "Key being created - not confirmed by: {}", "Schlüssel entsteht - nicht bestätigt von: {}";
    dp_key_stuck: "Key not created", "Schlüssel nicht erstellt";
    dp_key_failed: "Last attempt failed: {}", "Letzter Versuch gescheitert: {}";
    dp_key_failed_next: "Last attempt failed, another follows: {}", "Letzter Versuch gescheitert, ein neuer folgt: {}";
    dp_kf_two_first_steps: "two different first steps", "zwei verschiedene erste Schritte";
    dp_kf_bad_first_step: "invalid first step", "ungültiger erster Schritt";
    dp_kf_bad_share: "invalid share", "ungültiger Anteil";
    dp_kf_disagree: "seats have different first steps", "Sitze haben verschiedene erste Schritte";
    dp_kf_void: "the steps make no key", "die Schritte ergeben keinen Schlüssel";
    dp_kf_forgotten: "a step of this seat is missing here", "ein Schritt dieses Sitzes fehlt hier";
    dp_kf_no_random: "this device gave no random numbers", "dieses Gerät lieferte keine Zufallszahlen";
    dp_kf_too_large: "too many seats for one key", "zu viele Sitze für einen Schlüssel";
    dp_kf_too_many_runs: "this vote has no attempts left", "diese Abstimmung hat keine Versuche mehr";
    dp_kf_no_room: "old unfinished keys take all the room", "alte unfertige Schlüssel belegen allen Platz";
    dp_kf_displaced: "the key here belongs to an abandoned branch", "der Schlüssel hier gehört zu einem verworfenen Zweig";
    dp_step_joined: "joined", "dabei";
    dp_step_attested: "confirmed", "bestätigt";
    dp_step_missing: "missing", "fehlt";
    dp_share_none: "This seat holds no share", "Dieser Sitz hält keinen Anteil";
    dp_share_low: "{a} of {n} seats known to hold a share - {b} needed", "{a} von {n} Sitzen halten bekanntermaßen einen Anteil - {b} nötig";
    dp_w_heads: "This seat signs nothing yet", "Dieser Sitz signiert noch nichts";
    dp_w_store: "This seat signs nothing yet - messages are loading", "Dieser Sitz signiert noch nichts - Nachrichten laden";
    dp_w_behind: "This seat lacks blocks and signs nothing", "Diesem Sitz fehlen Blöcke, er signiert nichts";
    dp_w_fork: "Seats on different branches - this seat signs nothing", "Sitze auf verschiedenen Zweigen - dieser Sitz signiert nichts";
    dp_w_relay: "No relay connected - nothing is signed", "Kein Relay verbunden - nichts wird signiert";
    dp_w_key_final: "Key decision not final yet", "Schlüssel-Beschluss noch nicht endgültig";
    dp_w_key_start: "Asking the others about the key", "Fragt die anderen nach dem Schlüssel";
    dp_w_seats: "waiting for: {}", "wartet auf: {}";
    dp_w_most: "at most {} min", "höchstens {} min";
    dp_key_open: "Keep the app open - every seat must be online", "App offen lassen - jeder Sitz muss online sein";
    dp_key_final: "Key made - not final yet", "Schlüssel erstellt - noch nicht endgültig";
    dp_key_given_up: "Old key given up - nothing can be signed", "Alter Schlüssel aufgegeben - nichts kann signiert werden";
    dp_key_displaced: "The key here belongs to an abandoned branch", "Der Schlüssel hier gehört zu einem verworfenen Zweig";
    dp_key_no_room: "Old unfinished keys take all the room", "Alte unfertige Schlüssel belegen allen Platz";
    dp_key_create: "Create key", "Schlüssel erstellen";
    dp_key_renew: "Renew key", "Schlüssel erneuern";
    dp_key_stolen: "Key stolen", "Schlüssel gestohlen";
    dp_key_stolen_body: "The old key stops signing at once. Every partner must verify the new one.", "Der alte Schlüssel signiert ab sofort nichts mehr. Jeder Partner muss den neuen prüfen.";
    dp_key_again: "New attempt by vote", "Neuer Versuch per Abstimmung";
    dp_online: "online", "online";
    dp_offline: "offline", "offline";
    dp_book: "Address book", "Adressbuch";
    dp_inbox: "Inbox", "Eingang";
    dp_outbox: "Outbox", "Ausgang";
    dp_key_restart: "Start over", "Neu beginnen";
    dp_key_restart_body: "This seat gives up its unfinished shares. A key made of them can never be used.", "Dieser Sitz gibt seine unfertigen Anteile auf. Ein Schlüssel daraus ist nie nutzbar.";
    dp_profile: "Profile for partners", "Profil für Partner";
    dp_profile_edit: "Edit profile", "Profil ändern";
    dp_profile_name: "Name", "Name";
    dp_profile_desc: "Description", "Beschreibung";
    dp_switch: "Switch", "Schalter";
    dp_off_body: "Undelivered messages are cancelled", "Nicht zugestellte Nachrichten werden abgebrochen";
    dp_t_key_new: "Create the DAO key", "DAO-Schlüssel erstellen";
    dp_t_key_renew: "Renew the DAO key", "DAO-Schlüssel erneuern";
    dp_t_key_stolen: "DAO key stolen - make a new one", "DAO-Schlüssel gestohlen - neuen erstellen";
    dp_t_key_set: "DAO key {}", "DAO-Schlüssel {}";
    dp_t_on: "Diplomacy: switch on", "Diplomatie: einschalten";
    dp_t_paused: "Diplomacy: pause", "Diplomatie: pausieren";
    dp_t_off: "Diplomacy: switch off", "Diplomatie: abschalten";
    dp_t_contact: "Contact {}", "Kontakt {}";
    dp_t_limit: "Limit with {}", "Limit mit {}";
    dp_t_message: "Message to {}", "Nachricht an {}";
    dp_t_reply: "Reply to {}", "Antwort an {}";
    dp_t_cancel: "Take back the message to {}", "Nachricht an {} zurücknehmen";
    dp_t_separate: "End the connection with {}", "Verbindung mit {} beenden";
    dp_t_purge: "Delete the history with {}", "Verlauf mit {} löschen";
    dp_n_new_key: "New key of a known partner", "Neuer Schlüssel eines bekannten Partners";
    dp_n_unsent: "Unsent messages are cancelled", "Nicht gesendete Nachrichten werden abgebrochen";
    dp_step_key: "DAO key", "DAO-Schlüssel";
    dp_step_card: "Signed contact card", "Signierte Kontaktkarte";
    dp_step_partner: "First active partner", "Erster aktiver Partner";
    dp_step_done: "Done", "Erledigt";
    dp_step_next: "Next", "Als Nächstes";
    dp_step_later: "Later", "Später";
    dp_step_voting: "Vote is open", "Abstimmung läuft";
    dp_step_card_note: "The seats sign it by themselves - {a} online, {b} needed", "Die Sitze signieren sie von selbst - {a} online, {b} nötig";
    dp_step_draft: "Compare the number and propose: {}", "Nummer vergleichen und vorschlagen: {}";
    dp_step_link: "Create a link or import the partner's", "Link erstellen oder den des Partners einlesen";
    dp_to_vote: "To the vote", "Zur Abstimmung";
    dp_progress: "Show progress", "Fortschritt zeigen";
    dp_show_partner: "Show partner", "Partner zeigen";
    dp_profile_set: "Set profile", "Profil festlegen";
    dp_sec_identity: "Identity and connection", "Identität und Verbindung";
    dp_sec_admin: "Administration", "Verwaltung";
    dp_fp_before: "Number of its previous key", "Nummer seines bisherigen Schlüssels";
    dp_fp_new_of: "Number of its new key ({a} of {b})", "Nummer seines neuen Schlüssels ({a} von {b})";
    dp_fp_changed: "Its numbers changed - ask the partner again", "Seine Nummern haben sich geändert - den Partner neu fragen";
    dp_fp_fits: "Matches the partner's key", "Stimmt mit dem Schlüssel des Partners überein";
    dp_fp_is_before: "That is the number of its previous key", "Das ist die Nummer seines bisherigen Schlüssels";
    dp_fp_is_ours: "That is our own number", "Das ist unsere eigene Nummer";
    dp_fp_wrong: "Matches no number of this partner", "Stimmt mit keiner Nummer dieses Partners überein";
    dp_changed: "Changed meanwhile - nothing proposed", "Inzwischen geändert - nichts vorgeschlagen";
    dp_look_again: "Changed meanwhile - check it again", "Inzwischen geändert - neu prüfen";
    dp_name_propose: "Propose name", "Namen vorschlagen";
    dp_name_body: "Only our members see this name. Proposing it starts a vote.", "Diesen Namen sehen nur unsere Mitglieder. Der Vorschlag startet eine Abstimmung.";
    dp_name_rule: "1 to 64 bytes, no invisible characters", "1 bis 64 Bytes, keine unsichtbaren Zeichen";
    dp_relays_propose: "Propose relays", "Relays vorschlagen";
    dp_relays_body: "Relays for messages with this partner. Proposing them starts a vote.", "Relays für Nachrichten mit diesem Partner. Der Vorschlag startet eine Abstimmung.";
    dp_relays_pick: "Relays - choose 1 to 4", "Relays - 1 bis 4 wählen";
    dp_relay_now: "In use now", "Jetzt genutzt";
    dp_relay_ours: "Declared by at least two of our seats", "Von mindestens zwei unserer Sitze angegeben";
    dp_relay_few: "Declared by fewer than two of our seats", "Von weniger als zwei unserer Sitze angegeben";
    dp_relay_gone: "No longer on the partner's card", "Nicht mehr auf der Karte des Partners";
    dp_relay_none: "Choose at least one relay", "Mindestens ein Relay wählen";
    dp_relay_stuck: "A relay in use can no longer be voted on - propose relays first", "Ein genutztes Relay ist nicht mehr wählbar - zuerst Relays vorschlagen";
    dp_same: "Nothing changed yet", "Noch nichts geändert";
    dp_no_card: "The partner's card is not here yet", "Die Karte des Partners ist noch nicht hier";
    dp_vote_open: "A vote on this partner is open - only the first one accepted counts", "Zu diesem Partner läuft eine Abstimmung - nur die zuerst angenommene zählt";
    dp_open_votes: "Open proposals", "Vorschläge öffnen";
    dp_n_relay_new: "Relay added: {}", "Relay hinzugefügt: {}";
    dp_n_relay_gone: "Relay removed: {}", "Relay entfernt: {}";
    dp_sg_vote: "Vote", "Abstimmung";
    dp_sg_final: "Final", "Endgültig";
    dp_sg_signed: "Signed", "Unterzeichnet";
    dp_sg_sent: "Sent", "Übermittelt";
    dp_sg_now: "Now", "Jetzt";
    dp_sg_stopped: "Stopped", "Angehalten";
    dp_nx_final: "Goes out by itself once the decision is final", "Geht von selbst hinaus, sobald der Beschluss endgültig ist";
    dp_nx_sign: "Is signed by itself", "Wird von selbst unterzeichnet";
    dp_nx_seats: "Goes on once enough seats are online", "Geht weiter, sobald genug Sitze online sind";
    dp_nx_sending: "Sent again until the partner confirms it", "Wird wiederholt, bis der Partner bestätigt";
    dp_nx_held: "Goes on once Diplomacy is resumed", "Geht weiter, sobald Diplomatie fortgesetzt wird";
    dp_nx_cancelled: "Is not sent any more", "Wird nicht mehr gesendet";
    dp_more_hints: "More reasons: {}", "Weitere Gründe: {}";
    dp_fewer_hints: "Fewer", "Weniger";
    dp_c_checking: "Connection is being checked", "Verbindung wird überprüft";
    dp_c_unsure: "Connection uncertain", "Verbindung unklar";
    dp_c_unsure_why: "This seat cannot tell whether the connection still works.", "Dieser Sitz kann nicht sagen, ob die Verbindung noch funktioniert.";
    dp_c_says_paused: "Paused, by its own word", "Pausiert, nach eigener Angabe";
    dp_c_says_off: "Switched off, by its own word", "Abgeschaltet, nach eigener Angabe";
    dp_check_conn: "Check connection", "Verbindung prüfen";
    dp_check_body: "The partner does not know our new key: nothing reaches it. This proposes to end the connection. Unsent messages are cancelled. Then connect anew with a new link.", "Der Partner kennt unseren neuen Schlüssel nicht: nichts erreicht ihn. Das schlägt vor, die Verbindung zu beenden. Nicht gesendete Nachrichten werden abgebrochen. Danach mit neuem Link neu verbinden.";
    dp_end_propose: "Propose to end it", "Trennung vorschlagen";
    dp_anew: "Connect anew with a new link", "Mit neuem Link neu verbinden";
    dp_to_mails: "Messages", "Nachrichten";
    dp_to_partners: "Partners", "Partner";
    dp_link_copy: "Copy link", "Link kopieren";
    dp_none_got: "No message received yet", "Noch keine Nachricht eingegangen";
    dp_none_sent: "No message sent yet", "Noch keine Nachricht gesendet";
    dp_no_talk: "No messages here", "Keine Nachrichten hier";
    dp_no_active: "No active partner", "Kein aktiver Partner";
    dp_to_book: "Open address book", "Adressbuch öffnen";
    dp_pick: "Choose a message", "Nachricht wählen";
    dp_pick_partner: "Choose a partner", "Partner wählen";
    dp_json_apart: "This partner has a JSON draft - the new one waits under \"Choose a partner\"", "Für diesen Partner gibt es schon einen JSON-Entwurf - der neue wartet unter \"Partner wählen\"";
    dp_talks: "Conversations", "Gespräche";
    dp_pick_talk: "Choose a conversation", "Gespräch wählen";
    dp_news: "New messages", "Neue Nachrichten";
    dp_draft: "Draft", "Entwurf";
}
