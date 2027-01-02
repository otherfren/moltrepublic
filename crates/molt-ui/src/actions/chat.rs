// SPDX-License-Identifier: GPL-3.0-or-later
//! Chat callbacks: compose, the channel selection (UI-local, engine-side
//! filter), the vote jump, delete / react, file share / download / remove,
//! and the directed poke.

use std::collections::HashMap;
use std::sync::Mutex;

use molt_core::{ChannelRef, Command, MessageId};
use slint::ComponentHandle;

use crate::channels::{
    channel_display_label, channel_key, parse_channel_key, selected_channel_closed,
    selected_channel_org, vote_jump_command,
};
use crate::i18n::error_toast;
use crate::app::{picked_for, Ctx};
use crate::surfaces::ChatUiState;
use crate::{AppWindow, Poke, Strings, WikiState};

/// Whose field it is: the republic on screen and its channel.
pub(crate) type Place = (String, String);

/// An unsent line and what it replies to (id, label).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Typed {
    text: String,
    quote: (String, String),
}

fn place(ui: &AppWindow) -> Place {
    (ui.global::<WikiState>().get_shown_ws().to_string(), ui.get_selected_channel().to_string())
}

pub(crate) fn typed(ui: &AppWindow) -> Typed {
    Typed { text: ui.get_chat_draft().into(), quote: (ui.get_chat_quote().into(), ui.get_chat_quote_label().into()) }
}

fn put(ui: &AppWindow, t: Typed) {
    ui.set_chat_draft(t.text.into());
    ui.set_chat_quote(t.quote.0.into());
    ui.set_chat_quote_label(t.quote.1.into());
}

/// The chat shows another channel or republic: what was typed is put aside
/// for its own, in memory alone.
pub(crate) fn take_place(ui: &AppWindow, chat_ui: &Mutex<ChatUiState>) {
    let now = place(ui);
    let Ok(mut st) = chat_ui.lock() else { return };
    let Some(before) = st.typed_at.replace(now.clone()) else { return };
    if before == now {
        return;
    }
    let left = typed(ui);
    if !left.text.is_empty() || !left.quote.0.is_empty() {
        st.typed.insert(before, left);
    }
    put(ui, st.typed.remove(&now).unwrap_or_default());
}

/// A refused line goes back where it was typed, before what was typed since.
pub(crate) fn give_back(ui: &AppWindow, chat_ui: &Mutex<ChatUiState>, at: Place, mut back: Typed) {
    let Ok(mut st) = chat_ui.lock() else { return };
    let here = !st.typed_at.as_ref().is_some_and(|p| *p != at);
    let since = if here { typed(ui) } else { st.typed.remove(&at).unwrap_or_default() };
    if !since.text.is_empty() {
        back.text = format!("{}\n{}", back.text, since.text);
    }
    if !since.quote.0.is_empty() {
        back.quote = since.quote;
    }
    if here {
        put(ui, back);
    } else {
        st.typed.insert(at, back);
    }
}

pub(crate) fn refused(
    ui: &AppWindow,
    opening: &crate::node::Opening,
    chat_ui: &Mutex<ChatUiState>,
    at: Place,
    typed: Typed,
    e: &molt_core::MoltError,
) {
    if opening.finish_draft(ui, || give_back(ui, chat_ui, at, typed)) {
        ui.invoke_show_toast_error(error_toast(ui, e));
    }
}

pub(crate) fn discussion_source(ui: &AppWindow, key: &str) {
    let mut task = String::new();
    let mut request = "";
    if let Some(name) = key.strip_prefix("topic:") {
        if molt_core::board_view::task_of_topic(name).is_some() {
            task = super::board::workflow::discussion(ui, name, false).unwrap_or_default();
        } else if let Some(id) = molt_core::board_view::request_of_topic(name) {
            request = id;
        }
    }
    ui.set_discussion_task(task.into());
    ui.set_discussion_request(request.into());
}

pub(crate) fn wire_discussion_source(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_open_discussion_source(move || {
        let Some(ui) = weak.upgrade() else { return };
        let key = ui.get_selected_channel();
        if let Some(name) = key.strip_prefix("topic:") {
            if let Some(id) = molt_core::board_view::request_of_topic(name) {
                ui.invoke_select_view("consulate".into(), "requests".into());
                super::consulate::select(&ui, id);
            } else if super::board::workflow::discussion(&ui, name, true).is_some() {
                ui.invoke_select_view("quests".into(), "board".into());
            }
        } else if let Some(ChannelRef::Patch { id }) = parse_channel_key(&key) {
            let row = ui.get_selected_decision();
            if row.id as u64 == id.0 && row.patch_op {
                let files = molt_core::wiki_fold::parse_patch(&row.proposed);
                if let [file] = files.as_slice() {
                    if ui
                        .global::<WikiState>()
                        .invoke_open_existing(file.new_path.as_str().into())
                    {
                        ui.invoke_select_view("memory".into(), "brain".into());
                        return;
                    }
                }
            }
            ui.invoke_jump_to_vote();
        }
    });
}

pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    {
        let cx = ctx.clone();
        ui.on_send_chat(move |body, quote| {
            let body = body.trim().to_string();
            if body.is_empty() {
                return;
            }
            // "" = no quote; a legacy row without an id can't be quoted
            let quote = quote.parse::<MessageId>().ok();
            // compose files into the channel this window has selected
            let channel = cx.chat_ui
                .lock()
                .ok()
                .map(|s| s.selected.clone())
                .unwrap_or_default();
            let Some(ui) = cx.weak.upgrade() else { return };
            let (typed, at) = (typed(&ui), place(&ui));
            let opening = crate::node::Opening { workspace: at.0.clone(), ..crate::node::Opening::of(&ui) };
            let (w, weak, chat_ui) = (cx.here(), cx.weak.clone(), cx.chat_ui.clone());
            cx.rt.spawn(async move {
                if let Err(e) = w.execute(Command::Chat { body, quote, channel }).await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            refused(&ui, &opening, &chat_ui, at, typed, &e);
                        }
                    });
                }
            });
        });
    }

    ui.on_topic_reserved(|name| molt_core::board_view::is_reserved_topic(&name));

    {
        // flips what is SHOWN: a group expanded only for its selected
        // member stores "collapsed", which shows once the selection moves
        let cx = ctx.clone();
        ui.on_toggle_discussion_group(move |kind, open| {
            cx.issue(Command::SetDiscussionGroup { kind: kind.to_string(), open: !open });
        });
    }

    {
        // Channel selection (chat bus). UI-LOCAL state, not a session
        // command: the filter itself is engine-side (`ReadState{channel}`),
        // so co-equality holds — an MCP agent passes its own filter and
        // neither operator can hijack the other's view. The canonical key
        // is echoed back into `selected-channel` (single writer: Rust).
        let cx = ctx.clone();
        ui.on_select_channel(move |key| {
            let Some(ch) = parse_channel_key(&key) else {
                return;
            };
            // topics normalize on selection exactly as on send (trim, cap);
            // a rejected name is told, not silently swallowed
            let ch = match ch.normalized() {
                Ok(ch) => ch,
                Err(e) => {
                    if let Some(ui) = cx.weak.upgrade() {
                        // a normalization refusal is a plain String — wrap
                        // it as the payload error it is, so it localizes
                        ui.invoke_show_toast_error(error_toast(
                            &ui,
                            &molt_core::MoltError::BadPayload(e),
                        ));
                    }
                    return;
                }
            };
            if let Some(ui) = cx.weak.upgrade() {
                ui.set_selected_channel(channel_key(&ch).as_str().into());
                discussion_source(&ui, &channel_key(&ch));
                ui.set_selected_channel_votable(matches!(ch, ChannelRef::Patch { .. }));
                // instant banner feedback — for a fresh (still empty) topic
                // this is the only visible signal until its first message
                // exists; the next push refreshes it with the lazy title
                ui.set_selected_channel_label(
                    channel_display_label(&ch, &HashMap::new()).as_str().into(),
                );
                // …and the read-only flag from the proposal cache, so the
                // compose row collapses on the click, not a push later (the
                // push then re-decides from the engine's annotation)
                let (closed, org) = cx.chat_ui
                    .lock()
                    .map(|st| {
                        (
                            selected_channel_closed(&ch, &[], &st.proposals),
                            selected_channel_org(&ch, &st.proposals),
                        )
                    })
                    .unwrap_or((false, false));
                ui.set_selected_channel_closed(closed);
                // instant, like `closed`: the nav must not collapse the
                // section the click came from while the push is in flight
                ui.set_selected_channel_org(org);
            }
            if let Some(ui) = cx.weak.upgrade() {
                take_place(&ui, &cx.chat_ui);
            }
            if let Ok(mut st) = cx.chat_ui.lock() {
                // bumps the push generation: every in-flight push read
                // for the previous selection is stale from this moment
                if crate::mirror::is_acting() {
                    st.select_for_agent(ch);
                } else {
                    st.select(ch);
                }
            }
            // re-read through the engine filter (the point of the bus)
            cx.refresh_surfaces();
        });
    }

    {
        // "back to the vote" from a patch channel's banner: the selected
        // channel names the proposal, the proposal cache names its hosting
        // surface — the jump reuses the sidebar's own SelectView /
        // SelectSurface commands (no new engine verb).
        let cx = ctx.clone();
        wire_discussion_source(ui);
        ui.on_jump_to_vote(move || {
            let Some(cmd) = cx.chat_ui
                .lock()
                .ok()
                .and_then(|st| vote_jump_command(&st.selected, &st.proposals))
            else {
                return;
            };
            cx.issue(cmd);
        });
    }

    {
        // the selected topic thread's lifecycle verbs
        // (`docs_archive/chat/chat_threads_lifecycle.md`): close and reopen for every
        // seat, forget on this one - after which the pane returns to the
        // group chat, the thread having left this seat's list
        let selected_topic = |cx: &Ctx| -> Option<String> {
            cx.chat_ui.lock().ok().and_then(|st| match &st.selected {
                ChannelRef::Topic { name } => Some(name.clone()),
                _ => None,
            })
        };
        let cx = ctx.clone();
        ui.on_thread_close(move || {
            if let Some(name) = selected_topic(&cx) {
                cx.issue(Command::ThreadClose { name });
            }
        });
        let cx = ctx.clone();
        ui.on_thread_reopen(move || {
            if let Some(name) = selected_topic(&cx) {
                cx.issue(Command::ThreadReopen { name });
            }
        });
        let cx = ctx.clone();
        ui.on_thread_forget(move || {
            if let Some(name) = selected_topic(&cx) {
                cx.issue(Command::ThreadForget { name });
                if let Some(ui) = cx.weak.upgrade() {
                    ui.invoke_select_channel("group".into());
                }
            }
        });
    }

    {
        let cx = ctx.clone();
        ui.on_delete_chat(move |id| {
            let Ok(id) = id.parse::<MessageId>() else {
                return; // legacy row without an id — nothing to address
            };
            cx.issue(Command::DeleteChat { id });
        });
    }

    {
        let cx = ctx.clone();
        ui.on_share_pick(move || {
            let w = cx.here();
            let weak = cx.reply_target();
            // a share files into the channel this window has selected —
            // captured at click time (the view the sharer was looking at),
            // same source as compose (concept Q8)
            let channel = cx.chat_ui
                .lock()
                .ok()
                .map(|s| s.selected.clone())
                .unwrap_or_default();
            // the native picker runs async (XDG portal) off the UI thread;
            // the engine derives the metadata + real sha256 from this path
            // and posts the share when hashing completes
            cx.rt.spawn(async move {
                let Some(file) = rfd::AsyncFileDialog::new().pick_file().await else {
                    return; // cancelled
                };
                let cmd = Command::ShareFile {
                    path: file.path().display().to_string(),
                    channel,
                };
                if let Err(e) = w.execute(cmd).await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.invoke_show_toast_error(error_toast(&ui, &e));
                        }
                    });
                }
            });
        });
    }

    // export every locally complete shared file: the folder picker and the
    // command; the outcome toasts from the mirror (`files_export`)
    {
        let cx = ctx.clone();
        ui.on_files_export_pick(move || {
            let weak = cx.weak.clone();
            let Some(ui) = weak.upgrade() else { return };
            let (draft, seq) = (ui.get_files_export_dir().to_string(), ui.get_pick_seq());
            cx.rt.spawn(async move {
                let Some(path) = crate::settings::pick_folder(draft).await else {
                    return;
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = picked_for(&weak, seq) {
                        ui.set_files_export_dir(path.into());
                    }
                });
            });
        });
    }
    {
        let cx = ctx.clone();
        ui.on_files_export(move |dest| {
            cx.issue(Command::FilesExport { dest: dest.to_string() });
        });
    }

    {
        let cx = ctx.clone();
        ui.on_download_file(move |id, name| {
            let Ok(id) = id.parse::<MessageId>() else {
                return; // legacy row without an id — nothing to address
            };
            let w = cx.here();
            let weak = cx.reply_target();
            // save-dialog per download (product decision): the user picks
            // the destination, then the engine fetches peer-to-peer;
            // completion/failure surfaces via Event::FileTransfer
            cx.rt.spawn(async move {
                let mut picker = rfd::AsyncFileDialog::new();
                if !name.is_empty() {
                    picker = picker.set_file_name(name.as_str());
                }
                let Some(dest) = picker.save_file().await else {
                    return; // cancelled
                };
                let cmd = Command::DownloadFile {
                    id,
                    dest: Some(dest.path().display().to_string()),
                };
                if let Err(e) = w.execute(cmd).await {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.invoke_show_toast_error(error_toast(&ui, &e));
                        }
                    });
                }
            });
        });
    }

    {
        let cx = ctx.clone();
        ui.on_cancel_download_file(move |id| {
            let Ok(id) = id.parse::<MessageId>() else {
                return;
            };
            cx.issue(Command::CancelDownload { id });
        });
    }

    {
        let cx = ctx.clone();
        ui.on_remove_file(move |id| {
            let Ok(id) = id.parse::<MessageId>() else {
                return; // legacy row without an id — nothing to address
            };
            let msg = cx
                .weak
                .upgrade()
                .map(|ui| ui.global::<Strings>().get_toast_file_removed().to_string())
                .unwrap_or_default();
            cx.issue_then_toast(Command::RemoveFile { id }, msg);
        });
    }

    {
        let cx = ctx.clone();
        ui.on_toggle_reaction(move |id, emoji| {
            let Ok(id) = id.parse::<MessageId>() else {
                return; // legacy row without an id — nothing to address
            };
            cx.issue(
                Command::ReactChat {
                    id,
                    emoji: emoji.to_string(),
                },
            );
        });
    }

    {
        let cx = ctx.clone();
        // right-click on a member: the directed nudge (co-equal MCP tool: poke).
        // One door for all nine name sites — the Poke global (theme.slint).
        ui.global::<Poke>().on_go(move |member| {
            cx.issue(
                Command::Poke {
                    member: member.to_string(),
                },
            );
        });
    }
}
