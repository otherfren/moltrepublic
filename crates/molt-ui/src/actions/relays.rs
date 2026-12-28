// SPDX-License-Identifier: GPL-3.0-or-later
//! Relay-pool callbacks: the Settings pool (add / remove / move / confirm /
//! revoke / session clearnet unlock), adopting a link's relays, and the
//! R6 pool-edit modal's draft rows. URLs validate through molt-core's own
//! parser so the field message and the engine gate never disagree.

use molt_core::relay::RelayUrlError;
use molt_core::Command;
use slint::{ComponentHandle, Model};

use crate::i18n::Lexicon;
use crate::models::sync_strings;
use crate::app::Ctx;
use crate::surfaces::AdoptPlan;
use crate::{AppWindow};

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    {
        // Add a relay to the pool. The URL is pre-validated with molt-core's
        // own parser so the message under the field is localized; the engine
        // re-validates and stays the gate. The draft is cleared only once the
        // engine actually accepted the entry.
        let cx = ctx.clone();
        ui.on_relay_add(move |url| {
            let Some(ui) = cx.weak.upgrade() else {
                return;
            };
            let pool: Vec<String> = ui
                .get_relay_rows()
                .iter()
                .map(|r| r.url.to_string())
                .collect();
            if let Err(msg) = relay_add_check(ui.get_lang_index(), url.as_str(), &pool) {
                ui.set_relay_error(msg.into());
                return;
            }
            ui.set_relay_error("".into());
            let w = cx.wallet.clone();
            let weak = ui.as_weak();
            cx.rt.spawn(async move {
                let res = w
                    .execute(Command::RelayAdd {
                        url: url.to_string(),
                    })
                    .await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else {
                        return;
                    };
                    match res {
                        Ok(_) => {
                            ui.set_relay_draft("".into());
                            ui.set_relay_error("".into());
                        }
                        // an engine refusal the local check did not foresee
                        // (a concurrent MCP edit, a future rule) belongs
                        // under the field verbatim, never nowhere
                        Err(e) => ui.set_relay_error(e.to_string().into()),
                    }
                });
            });
        });
    }

    {
        let cx = ctx.clone();
        ui.on_relay_remove(move |url| {
            cx.issue(
                Command::RelayRemove {
                    url: url.to_string(),
                },
            );
        });
    }

    {
        let cx = ctx.clone();
        ui.on_relay_move(move |url, up| {
            cx.issue(
                Command::RelayMove {
                    url: url.to_string(),
                    up,
                },
            );
        });
    }

    {
        // `accept_clearnet` rides in from the GUI's warning dialog — the
        // engine enforces it either way, so an MCP agent faces the same gate.
        let cx = ctx.clone();
        ui.on_relay_confirm(move |url, accept_clearnet| {
            cx.issue(
                Command::RelayConfirm {
                    url: url.to_string(),
                    accept_clearnet,
                },
            );
        });
        let cx = ctx.clone();
        ui.on_rp_missing_adopt(move |url| adopt_missing(&cx, |r| r.url == url.as_str()));
        let cx = ctx.clone();
        ui.on_rp_missing_adopt_all(move || adopt_missing(&cx, |_| true));
        // the exposure warning's confirm: every relay it named
        let cx = ctx.clone();
        ui.on_relay_confirm_clearnet(move |urls| {
            for url in urls.iter() {
                cx.issue(Command::RelayConfirm { url: url.to_string(), accept_clearnet: true });
            }
        });
    }

    {
        let cx = ctx.clone();
        ui.on_relay_revoke(move |url| {
            cx.issue(
                Command::RelayRevoke {
                    url: url.to_string(),
                },
            );
        });
    }

    {
        // Session-only clearnet activation: never persisted, so a restart
        // re-arms the gate by itself.
        let cx = ctx.clone();
        ui.on_relay_clearnet_session(move |unlock| {
            cx.issue(Command::RelayClearnetSession { unlock });
        });
    }

    // R6 pool-edit modal: the draft is a row table. Seed copies the
    // effective pool, add validates through molt-core's own parser (the
    // same gate the engine applies — and against the DRAFT, so a queued
    // duplicate is caught too), remove drops a row. The space-joined
    // `org-relays-draft` string stays the org-propose payload, so the
    // propose path below is untouched.
    {
        let weak = ui.as_weak();
        ui.on_relays_draft_seed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let rows: Vec<String> = ui.get_org_relays().iter().map(|s| s.to_string()).collect();
            ui.set_org_relays_was(rows.join(" ").into());
            ui.set_org_relays_review(false);
            set_relay_draft_rows(&ui, &rows);
            ui.set_org_relay_add_draft("".into());
            ui.set_org_relay_add_error("".into());
        });
        let weak = ui.as_weak();
        ui.on_relays_draft_add(move |url| {
            let Some(ui) = weak.upgrade() else { return };
            let mut rows: Vec<String> = ui
                .get_org_relays_draft_rows()
                .iter()
                .map(|s| s.to_string())
                .collect();
            match relay_add_check(ui.get_lang_index(), url.as_str(), &rows) {
                Err(msg) => ui.set_org_relay_add_error(msg.into()),
                Ok(canon) => {
                    rows.push(canon);
                    set_relay_draft_rows(&ui, &rows);
                    ui.set_org_relay_add_draft("".into());
                    ui.set_org_relay_add_error("".into());
                }
            }
        });
        let weak = ui.as_weak();
        ui.on_relays_draft_remove(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let mut rows: Vec<String> = ui
                .get_org_relays_draft_rows()
                .iter()
                .map(|s| s.to_string())
                .collect();
            let Ok(i) = usize::try_from(i) else { return };
            if i < rows.len() {
                rows.remove(i);
                set_relay_draft_rows(&ui, &rows);
                // a removed row may end the condition an add error named
                ui.set_org_relay_add_error("".into());
            }
        });
    }
}

/// The R6 pool-edit modal's one draft setter: rows are the editing truth,
/// the space-joined string is the org-propose payload — set together so the
/// two can never disagree. The overlap flag mirrors the engine's
/// make-before-break gate into `confirm-enabled`, so the modal never sends
/// a draft the engine would refuse after the rows are already gone.
pub(super) fn set_relay_draft_rows(ui: &AppWindow, rows: &[String]) {
    let current: Vec<String> = ui.get_org_relays().iter().map(|s| s.to_string()).collect();
    let overlap = current.is_empty() || rows.iter().any(|r| current.contains(r));
    ui.set_org_relays_draft_overlap(overlap);
    ui.set_org_relays_draft(rows.join(" ").into());
    sync_strings(&ui.get_org_relays_draft_rows(), rows, |m| {
        ui.set_org_relays_draft_rows(m)
    });
}

/// Apply only the member's additions and removals to the pool in force now.
pub(super) fn rebase(ui: &AppWindow) {
    let base = ui.get_org_relays_was();
    let was: Vec<_> = base.split_whitespace().collect();
    let edits: Vec<_> = ui.get_org_relays_draft_rows().iter().map(|s| s.to_string()).collect();
    let mut rows: Vec<_> = ui.get_org_relays().iter().map(|s| s.to_string())
        .filter(|r| !was.contains(&r.as_str()) || edits.contains(r))
        .collect();
    for added in edits {
        if !was.contains(&added.as_str()) && !rows.contains(&added) {
            rows.push(added);
        }
    }
    set_relay_draft_rows(ui, &rows);
    ui.set_org_relays_was(ui.get_org_relays_joined());
    ui.set_org_relays_review(true);
}

/// Validate a pool-add URL: `Ok` carries the CANONICAL spelling to store,
/// `Err` the localized reason the pool refuses it. Validation runs through
/// molt-core's OWN parser (the very function the engine gates on, so the
/// field message and the gate can never disagree); the engine still
/// re-validates and stays the authority.
pub(crate) fn relay_add_check(lang: i32, raw: &str, pool: &[String]) -> Result<String, &'static str> {
    let l = Lexicon::of(lang);
    match molt_core::relay::normalize_relay_url(raw) {
        Err(RelayUrlError::Scheme) => Err(l.rp_err_scheme),
        Err(RelayUrlError::Host) => Err(l.rp_err_host),
        Err(RelayUrlError::PlaintextClearnet) => Err(l.rp_err_plain),
        Err(RelayUrlError::Junk) => Err(l.rp_err_junk),
        Err(RelayUrlError::OnionAddress) => Err(l.rp_err_onion),
        Err(RelayUrlError::Userinfo) => Err(l.rp_err_userinfo),
        Err(RelayUrlError::Fragment) => Err(l.rp_err_fragment),
        Err(RelayUrlError::TooLong) => Err(l.rp_err_toolong),
        Err(RelayUrlError::NonCanonical | RelayUrlError::Query) => Err(l.rp_err_noncanon),
        Ok(url) if pool.contains(&url) => Err(l.rp_err_dup),
        Ok(url) => Ok(url),
    }
}

fn adopt_missing(cx: &Ctx, keep: impl Fn(&crate::surfaces::LinkRelayRow) -> bool) {
    let Some(ui) = cx.weak.upgrade() else { return };
    let rows: Vec<crate::surfaces::LinkRelayRow> = ui
        .get_rp_missing()
        .iter()
        .map(|r| crate::surfaces::LinkRelayRow {
            url: r.url.to_string(),
            picked: false,
            block: r.block,
            kind: r.kind,
        })
        .filter(|r| keep(r))
        .collect();
    adopt_relays(cx, AdoptPlan::of(&rows));
}

/// Add every relay of `plan` to this node's pool and confirm the onion
/// ones; the clearnet and local ones then wait for one exposure warning
/// (opened only once they are in the pool, or its confirm is refused).
pub(crate) fn adopt_relays(cx: &Ctx, plan: AdoptPlan) {
    let w = cx.wallet.clone();
    let weak = cx.weak.clone();
    cx.rt.spawn(async move {
        let mut res = Ok(());
        for url in plan.onion.iter().chain(&plan.exposed) {
            // the mirrored pool can lag: a relay already there is adopted
            res = match w.execute(Command::RelayAdd { url: url.clone() }).await {
                Err(e) if e.to_string().contains("already in the relay pool") => Ok(()),
                r => r.map(|_| ()),
            };
            if res.is_err() {
                break;
            }
        }
        if res.is_ok() && !plan.exposed.is_empty() {
            let (exposed, clearnet, local) = (plan.exposed.clone(), plan.clearnet, plan.local);
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    let urls: Vec<slint::SharedString> = exposed.iter().map(Into::into).collect();
                    ui.invoke_open_clearnet_warnings(
                        slint::ModelRc::new(slint::VecModel::from(urls)),
                        clearnet,
                        local,
                    );
                }
            });
        }
        if res.is_ok() {
            for url in plan.onion {
                res = w
                    .execute(Command::RelayConfirm { url, accept_clearnet: false })
                    .await
                    .map(|_| ());
                if res.is_err() {
                    break;
                }
            }
        }
        if let Err(e) = res {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_show_toast_error(crate::i18n::error_toast(&ui, &e));
                }
            });
        }
    });
}
