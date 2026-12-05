// SPDX-License-Identifier: GPL-3.0-or-later
//! The wake on the UI thread (`docs_archive/kanban/kanban_workflows.md` §6.2, §8):
//! the Agent tab (skill, wake test, wake lines), the applied `wake_on` and
//! the coalesced notifications it switches.

use std::cell::RefCell;

use molt_core::wake::WakeAction;
use molt_core::{Command, Event};
use slint::ComponentHandle;

use crate::app::Ctx;
use crate::i18n::Lexicon;
use crate::notices::{notice_reason, Notices};
use crate::{AppWindow, Strings};

/// The notification batch and what it renders with.
#[derive(Default)]
pub(crate) struct NoticeUi {
    pub(crate) workspace: String,
    pub(crate) lang: i32,
    pub(crate) notices: Notices,
}

thread_local! {
    static NOTICES: RefCell<NoticeUi> = RefCell::new(NoticeUi::default());
    // the APPLIED `wake_on`, never the settings draft
    static WAKE_ON: RefCell<Vec<String>> = RefCell::new(
        molt_core::wake::WAKE_REASONS.iter().map(|r| (*r).to_string()).collect(),
    );
    static NOTICE_TIMER: slint::Timer = slint::Timer::default();
}

/// Run `f` on the notification state.
pub(crate) fn with_notices<R>(f: impl FnOnce(&mut NoticeUi) -> R) -> R {
    NOTICES.with_borrow_mut(f)
}

/// The mirror's entry: a workspace switch drops the pending batch.
pub(crate) fn adopt(workspace: &str, lang: i32) {
    with_notices(|st| {
        if st.workspace != workspace {
            // toasted starts outlive the switch: task ids never collide
            let seen = std::mem::take(&mut st.notices.seen_starts);
            *st = NoticeUi { workspace: workspace.to_string(), ..NoticeUi::default() };
            st.notices.seen_starts = seen;
        }
        st.lang = lang;
    });
}

/// The applied `wake_on` (the mirror, on every settings push).
pub(crate) fn set_wake_on(on: Vec<String>) {
    WAKE_ON.with_borrow_mut(|w| *w = on);
}

/// The applied `wake_on` (toasts follow the wake's switches, §8).
fn wake_on() -> Vec<String> {
    WAKE_ON.with_borrow(Clone::clone)
}

/// New `task_start` actions: one notification each (§8).
pub(crate) fn note_starts(ui: &AppWindow, actions: &[WakeAction]) {
    let wake_on = wake_on();
    if with_notices(|st| st.notices.note_starts(actions, &wake_on)) {
        arm_notice_timer(ui);
    }
}

/// An engine event on the UI thread: the notification it raises here.
pub(crate) fn notice_event(ui: &AppWindow, ev: &Event) {
    if let Some((reason, by)) = notice_reason(ev, ui.get_node_member().as_str()) {
        notice(ui, reason, &by);
    }
}

/// A trigger from the event stream (UI thread): `poked` carries the poker.
fn notice(ui: &AppWindow, reason: &'static str, by: &str) {
    let wake_on = wake_on();
    let armed = with_notices(|st| {
        if reason == "poked" {
            st.notices.note_poke(by, &wake_on)
        } else {
            st.notices.note(reason, &wake_on)
        }
    });
    if armed {
        arm_notice_timer(ui);
    }
}

/// A burst coalesces into one toast after a short quiet.
fn arm_notice_timer(ui: &AppWindow) {
    let weak = ui.as_weak();
    NOTICE_TIMER.with(|t| {
        t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(1500), move || {
            if let Some(ui) = weak.upgrade() {
                flush_notices(&ui);
            }
        });
    });
}

/// Show the batched notification now.
pub(crate) fn flush_notices(ui: &AppWindow) {
    let poked = ui.global::<Strings>().get_toast_poked().to_string();
    if let Some(msg) = with_notices(|st| {
        let l = Lexicon::of(st.lang);
        st.notices.take(&l, &poked)
    }) {
        ui.invoke_show_toast(msg.into());
    }
}

/// The agent skill as the modal shows it: the UI language's text with
/// this node's MCP port and config path filled in.
pub(crate) fn skill_text(lang: i32, sv: &molt_core::SessionView) -> String {
    molt_mcp::fill_wake_skill(crate::i18n::wake_skill(lang), sv.settings.mcp_port, &sv.config_path)
}

/// The Agent tab's buttons, the skill text and the chat's wake-line switch.
pub(crate) fn wire(ui: &AppWindow, ctx: &Ctx) {
    ui.set_skill_text(molt_mcp::fill_wake_skill(crate::i18n::wake_skill(0), 0, "").into());
    {
        // the text in the field, saved or not
        let cx = ctx.clone();
        ui.on_wake_test(move |draft| cx.issue(Command::TestWake { command: Some(draft.to_string()) }));
    }
    {
        let cx = ctx.clone();
        ui.on_wake_lines_hide(move || {
            cx.issue(Command::PatchSettings {
                patch: serde_json::json!({ "wake_chat_lines": false }),
            });
        });
    }
    let weak = ui.as_weak();
    let rt = ctx.rt.clone();
    ui.on_skill_save(move || {
        let Some(text) = weak.upgrade().map(|ui| ui.get_skill_text().to_string()) else {
            return;
        };
        let weak = weak.clone();
        rt.spawn_blocking(move || {
            let Some(path) = rfd::FileDialog::new().set_file_name(molt_mcp::WAKE_SKILL_FILE).save_file() else {
                return;
            };
            let outcome = write_skill(&path, &text);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match outcome {
                    Ok(path) => {
                        let saved = ui.global::<Strings>().get_skill_saved();
                        ui.invoke_show_toast(format!("{saved} {}", path.display()).into());
                    }
                    Err(e) => ui.invoke_show_toast_error(format!("{}: {e}", molt_mcp::WAKE_SKILL_FILE).into()),
                }
            });
        });
    });
}

/// The skill at the path the save dialog returned (it asked before
/// replacing a file); a link there is refused, never followed.
pub(crate) fn write_skill(path: &std::path::Path, text: &str) -> std::io::Result<std::path::PathBuf> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a link"));
    }
    std::fs::write(path, text)?;
    Ok(path.to_path_buf())
}
