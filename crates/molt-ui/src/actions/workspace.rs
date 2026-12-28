// SPDX-License-Identifier: GPL-3.0-or-later
//! Workspace lifecycle callbacks: navigation between screens and surfaces,
//! open / seal / unseal / close / delete / export, the backup toggle, the
//! Open-list sort and the restore wizard.

use molt_core::{Command, Reply, Surface};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::i18n::error_toast;
use crate::labels::to_screen;
use crate::mirror::sort_ws_items;
use crate::app::Ctx;
use crate::{AppWindow, WorkspaceItem};

/// The close returned: the busy state goes, a refusal shows.
pub(crate) fn close_done(ui: &AppWindow, outcome: Result<Reply, molt_core::MoltError>) {
    ui.set_closing(false);
    if let Err(e) = outcome {
        ui.invoke_show_toast_error(error_toast(ui, &e));
    }
}

/// A person who opens the chat looks at the channel in it.
fn note_visit(cx: &Ctx, surface: Surface) {
    if surface == Surface::Chat && !crate::mirror::is_acting() {
        if let Ok(mut st) = cx.chat_ui.lock() {
            st.come_to();
        }
    }
}

/// Send the wiki's and the board's draft to the store; done once both are
/// there. `None`: nothing to store.
pub(crate) fn drafts_stored(weak: &slint::Weak<AppWindow>) -> Option<impl std::future::Future<Output = ()> + Send + 'static> {
    let wiki = weak.upgrade().and_then(|ui| crate::wiki_bridge::flush(&ui));
    let board = crate::actions::board::flush();
    (wiki.is_some() || board.is_some()).then_some(async move {
        if let Some(w) = wiki {
            let _ = w.await;
        }
        if let Some(b) = board {
            let _ = b.await;
        }
    })
}

/// The panel a phrase was asked from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SeedAsked(slint::SharedString, i32, crate::AppScreen);

pub(crate) fn seed_asked(ui: &AppWindow) -> SeedAsked {
    SeedAsked(ui.get_open_id(), ui.get_open_seq(), ui.get_screen())
}

/// The phrase shows only in the panel that asked for it.
pub(crate) fn land_seed(ui: &AppWindow, asked: &SeedAsked, outcome: Result<Reply, molt_core::MoltError>) {
    if seed_asked(ui) != *asked {
        return;
    }
    match outcome {
        Ok(Reply::Seed { seed }) => {
            ui.set_open_seed(seed.into());
            ui.set_seed_shown(true);
        }
        Ok(_) => {}
        Err(e) => ui.invoke_show_toast_error(error_toast(ui, &e)),
    }
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    {
        let cx = ctx.clone();
        ui.on_navigate(move |screen| {
            cx.issue(
                Command::Navigate {
                    screen: to_screen(screen),
                },
            );
        });
    }

    {
        let cx = ctx.clone();
        ui.on_open_workspace(move |id| {
            // the drafts are stored before the switch, in one task
            let (flush, w, weak) = (drafts_stored(&cx.weak), cx.wallet.clone(), cx.weak.clone());
            let id = id.to_string();
            cx.rt.spawn(async move {
                if let Some(stored) = flush {
                    stored.await;
                }
                if let Err(e) = w.execute(Command::OpenWorkspace { id }).await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.invoke_show_toast_error(error_toast(&ui, &e));
                        }
                    });
                }
            });
        });
    }

    // real at-rest sealing (S6) — same commands as the MCP
    // encrypt_/decrypt_workspace tools; the engine verifies the phrase
    {
        let cx = ctx.clone();
        ui.on_encrypt_workspace(move |id, phrase| {
            cx.issue(
                Command::EncryptWorkspace {
                    id: id.to_string(),
                    phrase: phrase.to_string(),
                },
            );
        });
    }

    {
        let cx = ctx.clone();
        ui.on_decrypt_workspace(move |id, phrase| {
            cx.issue(
                Command::DecryptWorkspace {
                    id: id.to_string(),
                    phrase: phrase.to_string(),
                },
            );
        });
    }

    {
        let cx = ctx.clone();
        ui.on_close_workspace(move || {
            // the close may wait for the relays: say so until it returns
            if let Some(ui) = cx.weak.upgrade() {
                ui.set_closing(true);
            }
            let (w, weak, flush) = (cx.wallet.clone(), cx.weak.clone(), drafts_stored(&cx.weak));
            cx.rt.spawn(async move {
                // the drafts are stored before the close
                if let Some(stored) = flush {
                    stored.await;
                }
                let outcome = w.execute(Command::CloseWorkspace).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        close_done(&ui, outcome);
                    }
                });
            });
        });
    }

    // the phrase is a pull: the panel asks, the answer lands in open-seed
    {
        let cx = ctx.clone();
        ui.on_reveal_seed(move |id| {
            let w = cx.wallet.clone();
            let weak = cx.weak.clone();
            let Some(asked) = weak.upgrade().map(|ui| seed_asked(&ui)) else { return };
            cx.rt.spawn(async move {
                let outcome = w.execute(Command::RevealSeed { id: id.to_string() }).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        land_seed(&ui, &asked, outcome);
                    }
                });
            });
        });
    }

    {
        let cx = ctx.clone();
        ui.on_delete_workspace(move |id| {
            cx.issue(
                Command::DeleteWorkspace { id: id.to_string() },
            );
        });
    }

    {
        let cx = ctx.clone();
        ui.on_set_ws_backup(move |id, enabled| {
            cx.issue(
                Command::SetWorkspaceBackup {
                    id: id.to_string(),
                    enabled,
                },
            );
        });
    }

    // the real manual export — same command as the MCP export_workspace
    // tool; the honest outcome streams back via the session's export state
    {
        let cx = ctx.clone();
        ui.on_export_workspace(move |id, dest, passphrase| {
            cx.issue(
                Command::ExportWorkspace {
                    id: id.to_string(),
                    dest: dest.to_string(),
                    passphrase: passphrase.to_string(),
                },
            );
        });
    }

    // Sort the Open list by a header column (view-local: only the mirrored
    // model is reordered; push_session re-applies the sort on every refresh).
    {
        let weak = ui.as_weak();
        ui.on_sort_workspaces(move |key, desc| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut items: Vec<WorkspaceItem> = ui.get_ws_list().iter().collect();
            sort_ws_items(&mut items, key.as_str(), desc);
            ui.set_ws_list(ModelRc::new(VecModel::from(items)));
        });
    }

    {
        let cx = ctx.clone();
        ui.on_restore_start(move |way, target, secret| {
            cx.issue(
                Command::RestoreStart {
                    way: way.to_string(),
                    target: target.to_string(),
                    secret: secret.to_string(),
                    // the GUI's default collision policy is the safe refuse
                    // (design P2); an explicit replace goes through MCP
                    replace: false,
                },
            );
        });
    }

    {
        let cx = ctx.clone();
        ui.on_restore_cancel(move || {
            cx.issue(Command::RestoreCancel);
        });
    }

    {
        let cx = ctx.clone();
        ui.on_restore_finish(move || {
            cx.issue(Command::RestoreFinish);
        });
    }

    {
        let cx = ctx.clone();
        ui.on_select_surface(move |key| {
            let Some(surface) = Surface::parse(&key) else {
                return;
            };
            note_visit(&cx, surface);
            cx.issue(Command::SelectSurface { surface });
        });
    }

    {
        let cx = ctx.clone();
        ui.on_select_view(move |key, view| {
            let Some(surface) = Surface::parse(&key) else {
                return;
            };
            note_visit(&cx, surface);
            cx.issue(
                Command::SelectView {
                    surface,
                    view: view.to_string(),
                },
            );
        });
    }
}

/// Only one editor can be open. Its contents stay in this window until
/// the matching cards return, so confirmation still targets those cards.
pub(crate) enum Draft {
    Name { was: String, text: String },
    Charter { was: String, text: String },
    Description { member: String, was: String, text: String },
    Relays { was: String, review: bool, rows: Vec<String>, adding: String, error: String },
    Seal(crate::dialog::Sent<super::vault::SealDraft>),
}

impl Draft {
    pub(crate) fn capture(ui: &AppWindow) -> Option<Self> {
        if ui.get_vt_seal_open() {
            Some(Self::Seal(super::vault::snapshot(ui)))
        } else if ui.get_org_name_modal_open() {
            Some(Self::Name {
                was: ui.get_org_name_was().to_string(),
                text: ui.get_org_name_draft().to_string(),
            })
        } else if ui.get_org_charter_modal_open() {
            Some(Self::Charter {
                was: ui.get_org_charter_was().to_string(),
                text: ui.get_org_charter_draft().to_string(),
            })
        } else if ui.get_mp_desc_open() {
            Some(Self::Description {
                member: ui.get_mp_member().to_string(),
                was: ui.get_mp_desc_was().to_string(),
                text: ui.get_mp_desc_draft().to_string(),
            })
        } else if ui.get_org_relays_modal_open() {
            Some(Self::Relays {
                was: ui.get_org_relays_was().to_string(),
                review: ui.get_org_relays_review(),
                rows: ui.get_org_relays_draft_rows().iter().map(|s| s.to_string()).collect(),
                adding: ui.get_org_relay_add_draft().to_string(),
                error: ui.get_org_relay_add_error().to_string(),
            })
        } else {
            None
        }
    }

    pub(crate) fn restore(self, ui: &AppWindow) {
        match self {
            Self::Name { was, text } => {
                ui.set_org_name_was(was.into());
                ui.set_org_name_draft(text.into());
                ui.set_org_name_modal_open(true);
            }
            Self::Charter { was, text } => {
                ui.set_org_charter_was(was.into());
                ui.set_org_charter_draft(text.into());
                ui.set_org_charter_modal_open(true);
            }
            Self::Description { member, was, text } => {
                ui.set_mp_member(member.into());
                ui.set_mp_desc_was(was.into());
                ui.set_mp_desc_draft(text.into());
                ui.set_mp_desc_open(true);
            }
            Self::Relays { was, review, rows, adding, error } => {
                ui.set_org_relays_was(was.into());
                ui.set_org_relays_review(review);
                super::relays::set_relay_draft_rows(ui, &rows);
                ui.set_org_relay_add_draft(adding.into());
                ui.set_org_relay_add_error(error.into());
                ui.set_org_relays_modal_open(true);
            }
            Self::Seal(seal) => seal.draft.restore(ui),
        }
        refresh_editor(ui);
    }
}

/// Recheck against the cards both on return and while the dialog stays open.
pub(crate) fn refresh_editor(ui: &AppWindow) {
    if ui.get_mp_desc_open() {
        let member = ui.get_mp_member();
        let row = ui.get_org_members().iter().find(|m| m.name == member);
        ui.set_mp_desc_current(row.map(|m| m.desc).unwrap_or_default());
    }
    if ui.get_org_relays_modal_open() && ui.get_org_relays_was() != ui.get_org_relays_joined() {
        super::relays::rebase(ui);
    }
}
