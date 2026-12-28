// SPDX-License-Identifier: GPL-3.0-or-later
//! Vault callbacks (`docs_archive/vault/vault_threshold_disclosure.md` §7, §8):
//! pure builders from the dialogs' state to the four vault commands, the
//! read reply rendered into this session's Unsealed rows, and the glue
//! that wires both to the engine.

use molt_core::vault::{SecretText, VAULT_PAYLOAD_MAX};
use molt_core::{Command, MoltError, Reply};
use slint::{ComponentHandle, Model};

use crate::app::Ctx;
use crate::dialog::{Dialogs, Sent};
use crate::i18n::error_toast;
use crate::models::sync_rows;
use crate::{AppWindow, Strings, VaultDepositRow, VaultUnsealedRow};

thread_local! {
    static SESSION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static SEALS: std::cell::RefCell<Dialogs> = std::cell::RefCell::new(Dialogs::default());
}

/// The republic and vault session a question left from. Its answer may land
/// in no other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) workspace: String,
    session: u64,
}

pub(crate) fn asked(ui: &AppWindow) -> Asked {
    Asked { workspace: crate::node::shown(ui), session: SESSION.get() }
}

/// The seal dialog's draft as a `VaultSeal`; `None` while a field is
/// empty or the text is over the cap (the dialog's confirm gate).
pub(crate) fn seal_command(ui: &AppWindow) -> Option<Command> {
    let name = ui.get_vt_seal_name().trim().to_string();
    let kind = ui.get_vt_seal_kind().trim().to_string();
    let text = ui.get_vt_seal_text();
    if !label_ok(&name) || !label_ok(&kind) || text.is_empty() || text.len() > VAULT_PAYLOAD_MAX {
        return None;
    }
    Some(Command::VaultSeal {
        name,
        kind,
        text: SecretText(text.to_string()),
    })
}

/// A name or kind the builder takes; also the dialog's `vt-label-ok`.
fn label_ok(s: &str) -> bool {
    !s.trim().is_empty()
}

/// The grant dialog's pick as a `VaultGrant`; `None` without a seat.
pub(crate) fn grant_command(ui: &AppWindow) -> Option<Command> {
    let secret_id = ui.get_vt_grant_secret().to_string();
    let reader = ui.get_vt_grant_who().to_string();
    if secret_id.is_empty() || !ui.get_vault_seats().iter().any(|s| s == reader.as_str()) {
        return None;
    }
    Some(Command::VaultGrant { secret_id, reader })
}

/// A read of one granted version.
pub(crate) fn read_command(secret_id: &str) -> Command {
    Command::VaultRead {
        secret_id: secret_id.to_string(),
    }
}

/// A re-seal of one own version (D15).
pub(crate) fn reseal_command(secret_id: &str) -> Command {
    Command::VaultReseal {
        secret_id: secret_id.to_string(),
    }
}

/// Render a `VaultRead` reply into the Unsealed rows (upsert by
/// `secret_id`): the text, or the wait for answers. Anything else is not
/// a read reply and changes nothing (`false`).
pub(crate) fn apply_vault_read_reply(ui: &AppWindow, reply: &Reply) -> bool {
    let row = match reply {
        Reply::VaultText {
            secret_id,
            name,
            kind,
            text,
        } => VaultUnsealedRow {
            secret_id: secret_id.as_str().into(),
            name: name.as_str().into(),
            kind: kind.as_str().into(),
            text: text.0.as_str().into(),
            status: Default::default(),
        },
        Reply::VaultPending {
            secret_id,
            have,
            need,
        } => {
            // the two read tasks post in any order: never downgrade a text
            let delivered = ui
                .get_vault_unsealed()
                .iter()
                .any(|r| r.secret_id.as_str() == secret_id && !r.text.is_empty());
            if delivered {
                return true;
            }
            let deposits = ui.get_vault_deposits();
            let card = deposits.iter().find(|d| d.secret_id.as_str() == secret_id);
            let waiting = ui.global::<Strings>().get_vt_waiting();
            VaultUnsealedRow {
                secret_id: secret_id.as_str().into(),
                name: card.as_ref().map(|d| d.name.clone()).unwrap_or_default(),
                kind: card.map(|d| d.kind).unwrap_or_default(),
                text: Default::default(),
                status: format!("{waiting} {have}/{need}").into(),
            }
        }
        _ => return false,
    };
    let current = ui.get_vault_unsealed();
    let mut rows: Vec<VaultUnsealedRow> = current.iter().collect();
    match rows.iter_mut().find(|r| r.secret_id == row.secret_id) {
        Some(r) => *r = row,
        None => rows.push(row),
    }
    sync_rows(&current, rows, |m| ui.set_vault_unsealed(m));
    true
}

/// A read of `secret_id` is still waiting for answers in this session.
pub(crate) fn vault_read_waiting(ui: &AppWindow, secret_id: &str) -> bool {
    ui.get_vault_unsealed()
        .iter()
        .any(|r| r.secret_id.as_str() == secret_id && !r.status.is_empty())
}

/// `VaultReadable` re-reads only a read this session is waiting on.
pub(crate) fn reread(ui: &AppWindow, secret_id: &str) -> Option<Asked> {
    vault_read_waiting(ui, secret_id).then(|| asked(ui))
}

/// A seal that left for the engine.
#[derive(Debug)]
pub(crate) struct SealOut {
    opening: crate::node::Opening,
    asked: Asked,
    sent: Sent<SealDraft>,
}

/// Every field of the seal dialog.
#[derive(Debug, PartialEq)]
pub(crate) struct SealDraft {
    name: String,
    kind: String,
    text: SecretText,
}

pub(super) fn snapshot(ui: &AppWindow) -> Sent<SealDraft> {
    SEALS.with_borrow(|d| d.snapshot(seal_draft(ui)))
}

fn seal_draft(ui: &AppWindow) -> SealDraft {
    SealDraft {
        name: ui.get_vt_seal_name().to_string(),
        kind: ui.get_vt_seal_kind().to_string(),
        text: SecretText(ui.get_vt_seal_text().to_string()),
    }
}

impl Sent<SealDraft> {
    pub(crate) fn restore(self, ui: &AppWindow) {
        seal_opened(ui);
        SEALS.with_borrow_mut(|d| d.restore(&self));
        ui.set_vt_seal_name(self.draft.name.into());
        ui.set_vt_seal_kind(self.draft.kind.into());
        ui.set_vt_seal_text(self.draft.text.0.as_str().into());
        ui.set_vt_seal_open(true);
    }
}

pub(crate) fn seal_opened(ui: &AppWindow) {
    SEALS.with_borrow_mut(Dialogs::open);
    show_busy(ui);
}

fn show_busy(ui: &AppWindow) {
    ui.set_vt_seal_busy(SEALS.with_borrow(Dialogs::busy));
}

/// `None` while the last one from this dialog is still out.
pub(crate) fn seal_issued(ui: &AppWindow) -> Option<SealOut> {
    let sent = SEALS.with_borrow_mut(|d| d.send(seal_draft(ui)))?;
    show_busy(ui);
    let asked = asked(ui);
    let opening = crate::node::Opening::of(ui);
    Some(SealOut { opening, asked, sent })
}

pub(crate) fn seal_result(ui: &AppWindow, ctx: &Ctx, out: &SealOut, res: Result<Reply, MoltError>) {
    let ws = &out.asked.workspace;
    if out.opening.finish_draft(ui, || {
        if res.is_ok() {
            let mut state = ctx.chat_ui.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(state.drafts.get(ws), Some(super::workspace::Draft::Seal(s)) if s == &out.sent) {
                state.drafts.remove(ws);
            }
        }
    }) {
        seal_settled(ui, out, res);
    } else if res.is_ok() && ui.get_vt_seal_open() && snapshot(ui) == out.sent {
        close_seal(ui);
    }
}

/// The engine answered the seal: an accept closes the dialog that sent it,
/// a refusal leaves it for a retry.
pub(crate) fn seal_settled(ui: &AppWindow, out: &SealOut, res: Result<Reply, MoltError>) {
    if asked(ui) != out.asked {
        return;
    }
    let own = SEALS.with_borrow_mut(|d| d.answered(&out.sent, &seal_draft(ui)));
    show_busy(ui);
    match res {
        Ok(_) if own => close_seal(ui),
        Err(e) => ui.invoke_show_toast_error(error_toast(ui, &e)),
        _ => {}
    }
}

fn close_seal(ui: &AppWindow) {
    SEALS.with_borrow_mut(Dialogs::close);
    ui.set_vt_seal_open(false);
    ui.set_vt_seal_busy(false);
    ui.set_vt_seal_text("".into());
}

/// Reset the vault's session state (a workspace closed or switched):
/// read texts live in UI memory only, and an open dialog must not
/// confirm into another republic.
pub(crate) fn reset_vault_session(ui: &AppWindow) {
    SESSION.set(SESSION.get() + 1);
    SEALS.with_borrow_mut(Dialogs::leave);
    ui.set_vault_focus("".into());
    ui.set_vault_rotation_warning("".into());
    ui.set_vault_rotation_details("".into());
    ui.set_vault_rotation_expanded(false);
    sync_rows(&ui.get_vault_unsealed(), Vec::new(), |m| {
        ui.set_vault_unsealed(m)
    });
    close_seal(ui);
    ui.set_vt_seal_name("".into());
    ui.set_vt_seal_kind("text".into());
    ui.set_vt_grant_open(false);
    ui.set_vt_grant_secret("".into());
}

/// The dialogs' pure helpers: UTF-8 byte count (the cap is bytes, Slint
/// counts chars) and the replace check over the own deposits.
pub(crate) fn wire_local(ui: &AppWindow) {
    ui.set_vault_text_max(i32::try_from(VAULT_PAYLOAD_MAX).unwrap_or(i32::MAX));
    ui.on_vt_text_bytes(|text| i32::try_from(text.len()).unwrap_or(i32::MAX));
    ui.on_vt_label_ok(|s| label_ok(&s));
    ui.on_vt_mine_named(|name, deposits| {
        let name = name.trim();
        !name.is_empty()
            && deposits
                .iter()
                .any(|d: VaultDepositRow| d.mine && d.name.as_str() == name)
    });
}

/// Run one read on the engine and render its reply on the UI thread.
pub(crate) async fn run_read(
    wallet: &molt_engine::WalletHandle,
    weak: &slint::Weak<AppWindow>,
    asked: Asked,
    secret_id: String,
) {
    let outcome = wallet.execute(read_command(&secret_id)).await;
    let weak = weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            land_read(&ui, &asked, outcome);
        }
    });
}

/// A read's answer; one of another republic or an ended session is dropped.
pub(crate) fn land_read(ui: &AppWindow, there: &Asked, outcome: Result<Reply, MoltError>) {
    if asked(ui) != *there {
        return;
    }
    match outcome {
        Ok(reply) => {
            apply_vault_read_reply(ui, &reply);
        }
        Err(e) => ui.invoke_show_toast_error(error_toast(ui, &e)),
    }
}

pub(crate) fn wire_opened(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_vault_seal_opened(move || {
        if let Some(ui) = weak.upgrade() {
            seal_opened(&ui);
        }
    });
}

pub(crate) fn freeze_command(sid: &str, frozen: bool) -> Command {
    Command::Propose {
        surface: molt_core::Surface::Vault,
        payload: serde_json::json!({"op":"freeze", "secret_id":sid, "frozen":frozen}),
    }
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    wire_local(ui);
    wire_opened(ui);
    {
        let cx = ctx.clone();
        ui.on_vault_seal_confirm(move || {
            let Some(ui) = cx.weak.upgrade() else { return };
            let Some(cmd) = seal_command(&ui) else { return };
            let Some(out) = seal_issued(&ui) else { return };
            let (cx, w) = (cx.clone(), cx.wallet.at(&out.asked.workspace));
            cx.rt.clone().spawn(async move {
                let outcome = w.execute(cmd).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = cx.weak.upgrade() else { return };
                    seal_result(&ui, &cx, &out, outcome);
                });
            });
        });
    }
    {
        let cx = ctx.clone();
        ui.on_vault_grant_confirm(move || {
            let Some(ui) = cx.weak.upgrade() else { return };
            if let Some(cmd) = grant_command(&ui) {
                cx.issue(cmd);
            }
        });
    }
    {
        let cx = ctx.clone();
        ui.on_vault_freeze(move |id, frozen| cx.issue(freeze_command(&id, frozen)));
    }
    {
        let cx = ctx.clone();
        ui.on_vault_reseal(move |id| cx.issue(reseal_command(&id)));
    }
    {
        let cx = ctx.clone();
        ui.on_vault_read(move |id| {
            let Some(there) = cx.weak.upgrade().map(|ui| asked(&ui)) else { return };
            let (cx, w) = (cx.clone(), cx.wallet.at(&there.workspace));
            let id = id.to_string();
            cx.rt.clone().spawn(async move {
                run_read(&w, &cx.weak, there, id).await;
            });
        });
    }
}
