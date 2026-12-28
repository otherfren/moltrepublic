// SPDX-License-Identifier: GPL-3.0-or-later
//! Localization coverage: the German tables are set-equal with the engine's
//! inventories, every rendering keeps its slots, unknown text passes through.

use super::*;

/// E5 coverage: the German log table covers EXACTLY the engine's
/// shape inventory (set-equal both ways); every rendering keeps the
/// tone glyph and the slot count, a synthesized line round-trips
/// with its slots intact, and unknown lines / non-German languages
/// pass through verbatim.
#[test]
fn every_log_shape_has_a_german_rendering() {
    use std::collections::BTreeSet;
    let engine: BTreeSet<Vec<&str>> = molt_engine::known_log_shapes()
        .iter()
        .map(|s| s.to_vec())
        .collect();
    let gui: BTreeSet<Vec<&str>> = super::LOG_SHAPES_DE
        .iter()
        .map(|(en, _)| en.to_vec())
        .collect();
    assert_eq!(engine, gui, "engine shapes and the German table diverge");
    for (en, de) in super::LOG_SHAPES_DE {
        assert_eq!(en.len(), de.len(), "slot count differs: {en:?}");
        assert_eq!(
            en[0].chars().next(),
            de[0].chars().next(),
            "tone glyph lost: {en:?}"
        );
        let mut line = String::new();
        let mut want = String::new();
        for (i, (e, d)) in en.iter().zip(de.iter()).enumerate() {
            line.push_str(e);
            want.push_str(d);
            if i + 1 < en.len() {
                let slot = format!("S{i}");
                line.push_str(&slot);
                want.push_str(&slot);
            }
        }
        assert_eq!(
            super::localize_log_line(1, &line),
            want,
            "round-trip failed for {en:?}"
        );
        assert_ne!(want, line, "German rendering equals English: {en:?}");
        assert_eq!(super::localize_log_line(0, &line), line);
    }
    assert_eq!(
        super::localize_log_line(1, "→ some brand new line"),
        "→ some brand new line"
    );
}

/// E6: the transport-pill reason, S3 verdicts, Tor details and the
/// recovery status lines render German part-wise; machine states and
/// free-text error tails ride verbatim.
#[test]
fn e6_maps_render_german_and_keep_tails() {
    use super::{
        localize_net_reason, localize_recover_failed, localize_recover_note,
        localize_s3_verdict, localize_tor_detail, tor_gap_de,
    };
    // net reason: compound parts — member, count and free tail survive
    let r = "link to walter: connecting; sends to mara: io: broken pipe; \
             relays: no relay accepted the subscription; catching up; 3 new messages unreadable";
    assert_eq!(
        localize_net_reason(1, r),
        "Verbindung zu walter: verbinde; Zustellung an mara: io: broken pipe; \
         Relays: kein Relay nahm die Subscription an; holt Verlauf nach; 3 neue Nachrichten nicht lesbar"
    );
    assert_eq!(localize_net_reason(0, r), r);
    assert_eq!(
        localize_net_reason(1, "no relay accepted the subscription: wss://a via direct: timed out"),
        "kein Relay nahm die Subscription an: wss://a via direct: timed out"
    );
    assert_eq!(
        localize_net_reason(1, "no live relay connection (0 of 3 up, reconnecting)"),
        "keine lebende Relay-Verbindung (0 von 3 erreichbar, verbinde neu)"
    );
    // the offline statics match by prefix (the engine wraps their tails)
    assert!(localize_net_reason(
        1,
        "offline: no mesh links on disk - rejoin via a recovery link"
    )
    .starts_with("offline: keine Mesh-Links"));
    // s3: machine states untouched; shells + hints localized, code rides
    assert_eq!(localize_s3_verdict(1, "testing"), "testing");
    assert_eq!(localize_s3_verdict(1, "ok"), "ok");
    assert_eq!(
        localize_s3_verdict(1, "error: endpoint: no bucket configured"),
        "Fehler: Endpunkt: kein Bucket konfiguriert"
    );
    assert_eq!(
        localize_s3_verdict(
            1,
            "error: http 403: access denied - check access key and secret (AccessDenied)"
        ),
        "Fehler: HTTP 403: Zugriff verweigert - Access-Key und Secret prüfen (AccessDenied)"
    );
    assert_eq!(
        localize_s3_verdict(1, "error: http 404: bucket `media` not found"),
        "Fehler: HTTP 404: Bucket `media` nicht gefunden"
    );
    // tor: the four gap clauses stay distinct; rung tails verbatim
    let gaps = [
        "no relay is configured",
        "no relay is confirmed yet",
        "the confirmed relays need non-onion dialing, which is switched off",
        "only local relays are configured, and those bypass Tor",
    ];
    let mut des: Vec<String> = gaps.iter().map(|g| tor_gap_de(g)).collect();
    for (g, d) in gaps.iter().zip(&des) {
        assert_ne!(d, g, "gap clause without a German arm: {g}");
    }
    des.sort();
    des.dedup();
    assert_eq!(des.len(), 4, "gap renderings collide");
    assert_eq!(
        localize_tor_detail(1, "no circuit was proven - no relay is confirmed yet"),
        "kein Circuit bewiesen - noch kein Relay bestätigt"
    );
    assert_eq!(
        localize_tor_detail(1, "no relay handshake through Tor to x.onion: timed out"),
        "no relay handshake through Tor to x.onion: timed out"
    );
    // recovery: known notes + failure prefixes, tails verbatim
    assert_eq!(
        localize_recover_note(1, "waiting for the Welcome since 12:00:03 (7m)"),
        "warte auf das Welcome seit 12:00:03 (7m)"
    );
    assert_eq!(
        localize_recover_note(1, "waiting for the chain anchor (3/9) since 12:00:03 (45s)"),
        "warte auf den Chain-Anker (3/9) seit 12:00:03 (45s)"
    );
    assert_eq!(localize_recover_note(1, "asked the coordinator again"), "Koordinator erneut gefragt");
    assert_eq!(
        localize_recover_note(1, "⚠ refused, maybe an earlier run: seat still active"),
        "⚠ abgelehnt, evtl. ein früherer Lauf: seat still active"
    );
    assert_eq!(
        localize_recover_failed(1, "recovery request: relay refused"),
        "Recovery-Anfrage: relay refused"
    );
}

/// E6: every wiki-side refusal literal renders German — pinned against
/// the SOURCE, so a new `Err("…")` in wiki.rs goes red here until it
/// gets an arm in `localize_wiki_err`.
#[test]
fn every_wiki_error_renders_german() {
    let src = include_str!("../wiki.rs");
    let mut found = 0;
    for part in src.split("Err(\"").skip(1) {
        let lit = part.split('"').next().expect("literal terminates");
        found += 1;
        let de = super::localize_wiki_err(1, lit);
        assert_ne!(de, lit, "wiki error without a German arm: {lit:?}");
        assert!(!de.is_empty());
    }
    assert!(found >= 20, "the wiki.rs error scan found only {found} sites");
    // honest fallback + non-German identity
    assert_eq!(super::localize_wiki_err(1, "some new error"), "some new error");
    assert_eq!(super::localize_wiki_err(0, "unknown folder"), "unknown folder");
}

/// E3 coverage: every headline phrase the engine can emit has a
/// German rendering — a new phrase without one goes red here instead
/// of silently showing English in the German UI. (The engine pins the
/// inventory producible; this pins it translated.)
#[test]
fn every_engine_headline_has_a_german_rendering() {
    for phrase in molt_engine::known_headlines() {
        let de = super::localize_headline(1, phrase);
        assert_ne!(
            &de, phrase,
            "phrase without a German arm: {phrase}"
        );
        assert!(!de.is_empty());
    }
    // …and the honest fallback: unknown phrases render as themselves
    assert_eq!(super::localize_headline(1, "Brand new phrase"), "Brand new phrase");
    assert_eq!(super::localize_headline(0, "No shared relay"), "No shared relay");
}

/// E2: the error toast renders in the active language, and the match
/// carries NO wildcard — a new MoltError variant fails compilation in
/// `localize_error` until it gets a German arm.
#[test]
fn engine_errors_render_in_the_active_language() {
    let e = molt_core::MoltError::UnknownProposal(molt_core::ProposalId(7));
    assert_eq!(super::localize_error(0, &e), e.to_string(), "EN = engine Display (MCP parity)");
    assert_eq!(super::localize_error(1, &e), "Unbekannter Vorschlag #7");
    let e = molt_core::MoltError::WorkspaceEncrypted("R".to_string());
    assert!(super::localize_error(1, &e).contains("versiegelt"));
}

#[test]
fn the_open_proposal_cap_renders_in_both_languages() {
    let e = molt_core::MoltError::OpenProposalsCap(64);
    assert_eq!(super::localize_error(0, &e), "64 open proposals - wait for a seal");
    assert_eq!(super::localize_error(1, &e), "64 offene Vorschläge - auf eine Besiegelung warten");
}

/// The handle charset refusal (audit #20) reads German on both doors.
#[test]
fn the_handle_charset_refusal_renders_in_german() {
    let msg = molt_engine::HANDLE_CHARSET_REFUSAL.to_string();
    let create = molt_core::MoltError::Create(msg.clone());
    assert_eq!(super::localize_error(0, &create), create.to_string());
    assert_eq!(super::localize_error(1, &create), "Gründung: Name nur aus ASCII und ä ö ü ß");
    let join = molt_core::MoltError::Join(msg);
    assert_eq!(super::localize_error(1, &join), "Beitritt: Name nur aus ASCII und ä ö ü ß");
}

/// Every vault refusal has a German arm (no English reason inside a
/// German toast); English stays the MCP text.
#[test]
fn vault_refusals_render_in_german() {
    use molt_core::vault::VaultRefusal as R;
    let all = [
        R::Bounds,
        R::NeedsNewerRepublic,
        R::NeedsNewerVersion("b".to_string()),
        R::NotVerified,
        R::PayloadNotHeld,
        R::NotTheReader,
        R::NoVault,
        R::NoVaultKey,
        R::UseVaultSeal,
        R::TooLarge,
        R::UnknownOp,
        R::Stale,
    ];
    for r in all {
        let english = r.to_string();
        let e = molt_core::MoltError::Vault(r);
        assert_eq!(super::localize_error(0, &e), e.to_string());
        let de = super::localize_error(1, &e);
        assert!(de.starts_with("Vault: "), "{de}");
        assert!(!de.contains(&english), "untranslated: {de}");
    }
    let de = super::localize_error(1, &molt_core::MoltError::Vault(R::NeedsNewerVersion("b".to_string())));
    assert!(de.contains(": b"), "{de}");
}

/// Every Consulate refusal has a German arm; English stays the MCP text.
#[test]
fn consulate_refusals_render_in_german() {
    use molt_core::consulate::{ConsulateRefusal as C, VoidReason as V};
    let voids = [
        V::Stale,
        V::KeyChange,
        V::KeyReused,
        V::TooManyKeys,
        V::UnknownKey,
        V::Revoked,
        V::ModeChange,
        V::Off,
        V::Decided,
    ];
    let others = [
        C::UseConsulate,
        C::NoChange,
        C::VoteOpen,
        C::NoSecret,
        C::KeysFile,
        C::StoreBehind,
        C::StoreComparing,
        C::ListsMissing,
        C::DraftOutdated,
        C::FilesUnready("carol".into()),
        C::FilesAwaited,
        C::FileMissing,
        C::RequestUnknown,
        C::MessageUnknown,
        C::Withdrawing,
        C::RequestClosed,
        C::MessageClosed,
        C::ContentAwaited,
        C::VersionUnknown,
        C::KeyStopped,
        C::AboutUnknown,
        C::TooManyDrafts,
        C::Undelivered,
        C::SentBefore,
        C::NothingAsks,
        C::TooLate,
        C::BotRests,
        C::KeyInUse,
        C::NotTheList,
        C::StoreFull,
        C::NotWritten,
    ];
    for r in voids.into_iter().map(C::Void).chain(others) {
        let english = r.to_string();
        let e = molt_core::MoltError::Consulate(r);
        assert_eq!(super::localize_error(0, &e), format!("consulate: {english}"));
        let de = super::localize_error(1, &e);
        assert!(de.starts_with("Konsulat: ") && !de.contains(&english), "untranslated: {de}");
    }
}

/// Every Diplomacy refusal has a German arm; English stays the MCP text.
#[test]
fn diplomacy_refusals_render_in_german() {
    use molt_core::diplomacy::{DiplomacyRefusal as D, VoidReason as V};
    let voids = [
        V::Stale,
        V::Early,
        V::Off,
        V::BeforeOff,
        V::ModeChange,
        V::Compromised,
        V::OtherRun,
        V::KeyProof,
        V::KeyReused,
        V::UnknownContact,
        V::Separated,
        V::ContactChange,
        V::KeyTaken,
        V::TooManyContacts,
        V::Decided,
        V::UnknownMessage,
        V::Cancelled,
        V::NotSeparated,
        V::Deleted,
    ];
    let mut seen = std::collections::BTreeSet::new();
    let plain = [
        D::UseDiplomacy,
        D::TooManySeats,
        D::NotOn,
        D::NoKey,
        D::NoProfile,
        D::NoCard,
        D::StoreBehind,
        D::FilesUnready("carol".into()),
        D::FilesAwaited,
        D::FileMissing,
        D::PartnerTakesNoFiles,
        D::NotWritten,
        D::Full,
        D::BadLink,
        D::OwnLink,
        D::UnknownDraft,
        D::Fingerprint,
        D::Changed,
        D::NoCommonRelay,
        D::NoChange,
        D::NotActive,
        D::EndedByPartner,
        D::EndFirst,
        D::Relink,
        D::NoContent,
        D::Undelivered,
        D::ConfirmRestart,
    ];
    for r in voids.into_iter().map(D::Void).chain(plain) {
        let english = r.to_string();
        let e = molt_core::MoltError::Diplomacy(r);
        assert_eq!(super::localize_error(0, &e), format!("diplomacy: {english}"));
        let de = super::localize_error(1, &e);
        assert!(de.starts_with("Diplomatie: ") && !de.contains(&english), "untranslated: {de}");
        assert!(seen.insert(de.clone()), "said twice: {de}");
    }
    let names = |lang| {
        let views = molt_core::Surface::Diplomacy.views().iter();
        views.map(|(k, en)| super::view_label(lang, k, en)).collect::<Vec<_>>()
    };
    assert_eq!(super::surface_name(1, molt_core::Surface::Diplomacy), "Diplomatie");
    assert_eq!(names(1), ["Eingang", "Ausgang", "Gespräche", "Vorschläge", "Adressbuch"]);
    assert_eq!(names(0), ["Inbox", "Outbox", "Conversations", "Proposals", "Contacts"]);
}

/// Every purse refusal has a German arm; English stays the MCP text but
/// for the daemon and op words (U1).
#[test]
fn wallet_refusals_render_in_german() {
    use molt_core::wallet::WalletRefusal as R;
    let held = molt_core::MoltError::Wallet(R::Held(Box::new(R::NoDaemon)));
    assert_eq!(super::localize_error(0, &held), "purse: no node - approval held");
    assert_eq!(super::localize_error(1, &held), "Kasse: kein Node - Zustimmung vorgemerkt");
    for r in [
        R::NotYet,
        R::NoKeysFile,
        R::KeysIntact,
        R::Cancelled,
        R::NoRun,
        R::RunActive,
        R::NotMine,
        R::Rng,
    ] {
        let english = r.to_string();
        let e = molt_core::MoltError::Wallet(r);
        assert_eq!(super::localize_error(0, &e), e.to_string());
        let de = super::localize_error(1, &e);
        assert!(de.starts_with("Kasse: "), "{de}");
        assert!(!de.contains(&english), "untranslated: {de}");
    }
}

/// R1 (relay_topology_plan): the create wizard states rule 1 — ONE
/// relay every member can reach (the join runs over the INTERSECTION;
/// "identical pool" was a stricter, false rule that contradicted the
/// engine's own gate) — plus the self-hosted branch.
#[test]
fn the_create_wizard_states_the_one_shared_relay_rule() {
    for l in [Lexicon::en(), Lexicon::de()] {
        let h = l.cw_relays_hint;
        assert!(
            h.contains("ONE relay") || h.contains("EIN Relay"),
            "branch 1 - one shared relay: {h}"
        );
        assert!(
            h.to_lowercase().contains("pool"),
            "branch 2 - the self-hosted relay in every pool: {h}"
        );
        assert!(
            !h.contains("identical") && !h.contains("identischen"),
            "the pool need not be identical - the join runs over the intersection: {h}"
        );
    }
}

/// L10: the retention pair renders its unit in the ACTIVE language —
/// the payload carries the machine value, and a legacy "30 days"
/// normalizes by its leading number instead of leaking English into
/// the German card.
#[test]
fn the_retention_pair_renders_its_unit_in_the_active_language() {
    assert_eq!(super::retention_value(0, "7"), "7 days");
    assert_eq!(super::retention_value(1, "7"), "7 Tage");
    assert_eq!(super::retention_value(1, "30 days"), "30 Tage");
    assert_eq!(super::retention_value(0, ""), "", "unknown stays untouched");
}

/// **The `Strings`/`lexicon!` pairing is guarded in ONE direction
/// only**: an entry whose field has no property fails to compile, but
/// a property with no entry compiles and renders as an EMPTY string in
/// both languages. This scans the two sources against each other, so a
/// forgotten pair goes red here instead of shipping a blank label.
#[test]
fn every_strings_property_has_an_english_and_a_german_arm() {
    let theme = include_str!("../../../molt-ui-window/ui/theme.slint");
    let lex = include_str!("../i18n.rs");
    // the Strings global alone - Theme, HintTip and Poke declare
    // string properties of their own
    let block = theme
        .split("export global Strings {")
        .nth(1)
        .expect("the Strings global")
        .split("\n}")
        .next()
        .expect("the global closes");
    let mut keys = 0;
    for line in block.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.split_once("property <string> ") else {
            continue;
        };
        let key = rest
            .1
            .split([';', ':'])
            .next()
            .expect("a property name")
            .trim();
        keys += 1;
        let field = key.replace('-', "_");
        assert!(
            lex.contains(&format!("\n    {field}: \"")),
            "Strings.{key} has no lexicon! entry - it renders EMPTY"
        );
    }
    assert!(keys > 500, "the Strings scan found only {keys} properties");
}

#[test]
fn nav_labels_speak_german() {
    assert_eq!(surface_name(1, Surface::Organization), "Organisation");
    assert_eq!(surface_name(0, Surface::Organization), "Organization");
    assert_eq!(view_label(1, "members", "Members"), "Mitglieder");
    assert_eq!(view_label(1, "pending", "Pending"), "Ausstehend");
    assert_eq!(surface_name(0, Surface::Quests), "Robo-Scrum");
    assert_eq!(surface_name(1, Surface::Quests), "Robo-Scrum");
    assert_eq!(view_label(1, "board", "Board"), "Board");
    assert_eq!(view_label(1, "proposals", "Proposals"), "Vorschläge");
    // unmapped keys fall back to the shared English vocabulary
    assert_eq!(view_label(1, "status", "Status"), "Status");
    assert_eq!(view_label(0, "members", "Members"), "Members");
}

#[test]
fn sync_status_label_speaks_german() {
    assert_eq!(sync_status_label(1, 0, 0, 0), "Synchronisiert · gerade eben");
    assert_eq!(sync_status_label(1, 0, 2, 0), "Synchronisiert · vor 2 Min.");
    assert_eq!(sync_status_label(1, 0, 60, 0), "Synchronisiert · vor 1 Std.");
    assert_eq!(sync_status_label(1, 1, 0, 80), "Synchronisiere… 80 ausstehend");
    assert_eq!(
        sync_status_label(1, 2, 4320, 0),
        "Offline · letzter Sync vor 3 Tagen"
    );
    assert_eq!(sync_status_label(1, 0, 1440, 0), "Synchronisiert · vor 1 Tag");
}

/// The vault enablement strings (vault spec §3): one fact each, no em
/// dash, both languages.
#[test]
fn the_vault_founding_strings_are_compact() {
    for l in [Lexicon::en(), Lexicon::de()] {
        for s in [l.feat_vault_bounds, l.feat_vault_low, l.feat_vault_high, l.vault_newer_republic] {
            assert!(!s.is_empty() && !s.contains('\u{2014}'), "{s:?}");
            // plain words, no formula
            assert!(!s.contains("<=") && !s.contains(" m ") && !s.contains("n-"), "{s:?}");
        }
    }
    assert_eq!(Lexicon::en().feat_vault_low, "needs a threshold of 2 or more");
    assert_eq!(Lexicon::en().feat_vault_high, "needs 2 more members than the threshold");
    assert_eq!(Lexicon::de().feat_vault_low, "braucht Schwelle ab 2");
    assert_eq!(Lexicon::de().feat_vault_high, "braucht 2 Mitglieder mehr als die Schwelle");
    assert_eq!(Lexicon::en().vault_newer_republic, "needs a newer republic");
    let bounds = molt_core::vault::VaultRefusal::Bounds;
    assert_eq!(crate::i18n::localize_vault_refusal(0, &bounds), Lexicon::en().feat_vault_bounds);
    assert_eq!(crate::i18n::localize_vault_refusal(1, &bounds), Lexicon::de().feat_vault_bounds);
}

/// The majority rule's strings: one fact each, no em dash, both languages;
/// the vault's seat count is the engine's.
#[test]
fn the_majority_strings_are_compact() {
    for l in [Lexicon::en(), Lexicon::de()] {
        for s in [l.cw_rule_majority, l.os_below_majority, l.feat_vault_members] {
            assert!(!s.is_empty() && !s.contains('\u{2014}') && !s.contains("<="), "{s:?}");
        }
    }
    let few = molt_core::vault::VaultRefusal::FewMembers;
    assert_eq!(crate::i18n::localize_vault_refusal(0, &few), few.to_string());
    assert_eq!(crate::i18n::localize_vault_refusal(1, &few), Lexicon::de().feat_vault_members);
    let seats = molt_core::majority::VAULT_MIN_SEATS.to_string();
    assert!(Lexicon::en().feat_vault_members.contains(&seats) && Lexicon::de().feat_vault_members.contains(&seats));
}

/// A device without the new block format: the founder's invite line, the
/// joiner's failure and the coordinator's refused restore, in German.
#[test]
fn an_older_device_is_named_in_both_languages() {
    assert_eq!(
        super::localize_log_line(1, "✗ invite 2: bob's device runs an older build"),
        "✗ Einladung 2: Das Gerät von bob läuft mit einer älteren Version"
    );
    assert_eq!(
        super::localize_log_line(
            1,
            "✗ join failed: the founder refused this activation: this founding needs a newer build - update and use the link again"
        ),
        "✗ Beitritt fehlgeschlagen: the founder refused this activation: Diese Gründung braucht eine neuere Version - aktualisieren und den Link erneut verwenden"
    );
    assert_eq!(
        crate::labels::recover_refused_copy(1, "bob:bob's device runs an older build"),
        "Das Gerät von bob läuft mit einer älteren Version"
    );
    assert_eq!(crate::labels::recover_refused_copy(0, "bob:bob's device runs an older build"), "bob's device runs an older build");
    assert_eq!(crate::labels::recover_refused_copy(1, "bob:no relay in common"), "bob:no relay in common", "others as before");
}

#[test]
fn the_behind_and_resend_health_parts_read_german() {
    let r = "behind: ana, bo; resend budget spent, owed: cy";
    assert_eq!(crate::i18n::localize_net_reason(0, r), r);
    assert_eq!(
        crate::i18n::localize_net_reason(1, r),
        "im Rückstand bei: ana, bo; Nachsende-Kontingent verbraucht, offen für: cy"
    );
}

#[test]
fn an_interrupted_restore_is_told_in_both_languages() {
    assert_eq!(crate::labels::recover_interrupted_copy(0, "bo"), "Restore of bo waits for a reachable relay");
    assert_eq!(crate::labels::recover_interrupted_copy(1, "bo"), "Wiederherstellung von bo wartet auf ein erreichbares Relay");
    assert_eq!(crate::labels::recover_resumed_copy(0, "bo"), "Restore of bo resumed");
    assert_eq!(crate::labels::recover_resumed_copy(1, "bo"), "Wiederherstellung von bo fortgesetzt");
    assert_eq!(crate::labels::restore_superseded_copy(0, "bo"), "Restore of bo restarted on a new device");
    assert_eq!(crate::labels::restore_superseded_copy(1, "bo"), "Wiederherstellung von bo auf neuem Gerät neu gestartet");
    assert_eq!(crate::labels::restore_rekey_lost_copy(0, "bo"), "Restore of bo stuck: start the same link again on the device");
    assert_eq!(
        crate::labels::restore_rekey_lost_copy(1, "bo"),
        "Wiederherstellung von bo hängt: denselben Link auf dem Gerät erneut starten"
    );
}

/// The branch reasons and notices the dark build can produce, and the
/// block-v2 gate, in German; compact, no em dash.
#[test]
fn branch_and_block_format_texts_render_german_and_compact() {
    use molt_core::MoltError;
    let de = |e: &MoltError| crate::i18n::localize_error(1, e);
    assert_eq!(de(&MoltError::Branch("not available in this build".into())), "Zweig: in diesem Build nicht verfügbar");
    assert_eq!(
        de(&MoltError::Branch("needs a majority of the members: 2 of 4 is not one".into())),
        "Zweig: braucht eine Mehrheit der Mitglieder: 2 von 4 ist keine"
    );
    assert_eq!(de(&MoltError::Branch("already chose at 12".into())), "Zweig: schon bei 12 gewählt");
    assert_eq!(de(&MoltError::Branch("something new".into())), "Zweig: something new", "an unknown tail survives");
    assert_eq!(crate::i18n::localize_error(0, &MoltError::Branch("no chain yet".into())), "branch: no chain yet");
    assert_eq!(
        de(&MoltError::BadPayload("bo runs an older build".into())),
        "Ungültige Payload: bo läuft mit einer älteren Version"
    );
    assert_eq!(
        de(&MoltError::BadPayload("bo has not announced".into())),
        "Ungültige Payload: bo hat sich noch nicht gemeldet"
    );
    for (en, german) in [
        ("bo, cy run an older build", "bo, cy laufen mit einer älteren Version"),
        ("bo, cy have not announced", "bo, cy haben sich noch nicht gemeldet"),
        ("bots unavailable", "Bots nicht verfügbar"),
        ("needs the consulate", "braucht das Konsulat"),
    ] {
        assert_eq!(de(&MoltError::BadPayload(en.into())), format!("Ungültige Payload: {german}"));
    }
    assert_eq!(de(&MoltError::BadPayload("needs block-v2".into())), "Ungültige Payload: braucht Blockformat v2");
    assert_eq!(de(&MoltError::CannotSign("a cut is open".into())), "Stimme nicht signiert: ein Checkpoint ist offen");
    assert_eq!(de(&MoltError::BadPayload("a restore is open".into())), "Ungültige Payload: eine Wiederherstellung ist offen");
    let toast = |lang, n: &str| crate::branches::notice_toast(lang, n).expect("a branch notice");
    assert_eq!(toast(0, "branch-exported:/tmp/a"), ("Evidence saved: /tmp/a".to_string(), false));
    assert_eq!(toast(1, "branch-imported:2:1"), ("Beweise gelesen: 2 Zweige, 1 Karten".to_string(), false));
    assert_eq!(
        toast(1, "branch-import-failed:another republic"),
        ("Beweise nicht gelesen: andere Republik".to_string(), true)
    );
    assert!(toast(0, "branch-export-failed:disk full").1);
    assert_eq!(toast(0, "branch-abandoned:7:ana,bo").0, "Branch at block 7 abandoned: ana, bo");
    assert_eq!(toast(1, "branch-stale:7").0, "Zweigwahl bei Block 7 ist veraltet");
    assert!(crate::branches::notice_toast(0, "saved").is_none());
    for l in [Lexicon::en(), Lexicon::de()] {
        for s in [
            l.feat_block_v2,
            l.feat_d_block_v2,
            l.os_bv2_label,
            l.os_bv2_switch,
            l.os_bv2_changes,
            l.os_bv2_notice,
            l.os_bv2_price,
            l.os_bv2_who,
            l.os_bv2_card,
            l.ob_title,
            l.ob_later,
            l.close_busy,
        ] {
            assert!(!s.is_empty() && !s.contains('\u{2014}'), "{s:?}");
        }
    }
}

#[test]
fn a_height_claim_names_the_waited_for_seat() {
    let e = molt_core::MoltError::ChainLagging { peers_ahead: 1_000_000_000_000, peer: "c".into() };
    assert_eq!(super::localize_error(1, &e), "Warte auf Blöcke von c");
    assert_eq!(super::localize_error(0, &e), "waiting for blocks from c");
    assert_eq!(super::localize_error(0, &e), e.to_string());
}
