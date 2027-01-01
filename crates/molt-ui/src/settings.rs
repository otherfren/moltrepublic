// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings draft: reading the config-tab form into a
//! [`SessionSettings`], pushing stored settings back into the fields, the
//! dirty check behind the leave guard, the MiB quota rendering and the
//! ordered three-door save.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use molt_core::{Command, SessionSettings};
use molt_engine::WalletHandle;
use slint::ComponentHandle as _;
use tokio::runtime::Handle;

use crate::alerts::{sound_index, sound_name};
use crate::i18n::error_toast;
use crate::net_tor::{mode_index, mode_name, net_index, net_name};
use crate::{AppScreen, AppWindow};

/// The directory the workspace-folder browse dialog should start in, given
/// the modal's hand-editable draft: the draft — its leading `~` expanded the
/// same way the engine resolves the setting (`molt_storage::expand_tilde`,
/// so the config default "~/…" starts at the real folder) — when it names an
/// existing directory, otherwise `None`: an empty draft or a typo must not
/// derail the dialog (rfd then opens at its platform default). Runs a stat —
/// call it off the UI thread (the draft may point at a slow mount).
pub(crate) fn browse_start_dir(draft: &str) -> Option<std::path::PathBuf> {
    let path = molt_storage::expand_tilde(draft);
    path.is_dir().then_some(path)
}

/// Pick a folder using the draft's existing directory, without blocking the UI.
/// Cancellation returns `None`.
pub(crate) async fn pick_folder(draft: String) -> Option<String> {
    let start_dir = tokio::task::spawn_blocking(move || browse_start_dir(&draft))
        .await
        .ok()
        .flatten();
    let mut picker = rfd::AsyncFileDialog::new();
    if let Some(dir) = start_dir {
        picker = picker.set_directory(dir);
    }
    picker.pick_folder().await.map(|folder| folder.path().display().to_string())
}

/// Does the settings form hold unsaved edits against `stored`?
///
/// The relay pool is deliberately excluded: it is NOT part of the settings
/// draft (it is edited live through the `Relay*` commands, and
/// [`read_settings_draft`] therefore always yields an empty pool). Comparing
/// it would make every node that has a relay look permanently "dirty" — the
/// leave-guard would fire on every exit and an external settings change would
/// be suppressed as "the user is editing".
pub(crate) fn settings_draft_differs(stored: &SessionSettings, ui: &AppWindow) -> bool {
    let mut stored = stored.clone();
    stored.relays = Vec::new();
    // same reason as the pool: not a config-tab field, so comparing it would
    // make every clearnet-enabled node look permanently "dirty"
    stored.clearnet_relays_enabled = false;
    // the font sizes are edited live through set_fonts, never the draft —
    // neutralize them to the draft's carried constants for the same reason
    let d = SessionSettings::default();
    stored.font_app = d.font_app;
    stored.font_nav = d.font_nav;
    stored.font_editor = d.font_editor;
    stored != read_settings_draft(ui, &stored)
}

/// The stored settings out of the mirror — the draft needs them for the
/// fields it does not own outright: the file cap it echoes verbatim (0 is a
/// VALUE now, FP4), and the byte quotas whose MiB rendering must not round a
/// hand-written config value on an unrelated save.
pub(crate) fn stored_settings(last: &Arc<Mutex<Option<SessionSettings>>>) -> SessionSettings {
    last.lock()
        .ok()
        .and_then(|l| l.clone())
        .unwrap_or_default()
}

/// One MiB in bytes — the unit the GUI edits byte quotas in. A realistic
/// bucket size is far out of reach of a +/- stepper, so the field is typed
/// text and this is the unit it means.
const MIB: u64 = 1024 * 1024;

/// A byte quota as the whole MiB the field shows. Rounds UP, so the number
/// displayed is never smaller than the limit actually in force.
pub(crate) fn mib_label(bytes: u64) -> String {
    bytes.div_ceil(MIB).to_string()
}

/// The field's text back to bytes — keeping the STORED byte value whenever
/// it still renders as the same MiB. A `s3_max_bytes = 500000000` written by
/// hand shows as 477 MiB and stays 500000000 unless the operator actually
/// changes the number; without this, saving an unrelated setting would
/// silently round every quota onto the MiB grid. An emptied field is 0 (no
/// limit); text that is not a number at all keeps the stored value rather
/// than inventing one.
pub(crate) fn mib_text_to_bytes(text: &str, stored: u64) -> u64 {
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    let Ok(mib) = text.parse::<u64>() else {
        return stored;
    };
    if mib == stored.div_ceil(MIB) {
        return stored;
    }
    mib.saturating_mul(MIB)
}

/// The same in GB; one nobody touched keeps its exact bytes.
pub(crate) fn gb_field(text: &str, stored: u64) -> u64 {
    if text.trim() == crate::labels::gb_label(stored) { stored } else { crate::labels::gb_bytes(text).filter(|_| !text.trim().is_empty()).unwrap_or(stored) }
}

/// A numeric field's value; text that is not a number keeps `stored`.
pub(crate) fn number_field(text: &str, stored: u64) -> u64 {
    text.trim().parse().unwrap_or(stored)
}

/// A command without the spaces around it; one stored with them is no edit.
fn command_field(text: &str, stored: &str) -> String {
    if text == stored { text } else { text.trim() }.to_string()
}

/// The `wake_on` checkboxes, in `WAKE_REASONS` order.
fn wake_on_draft(ui: &AppWindow) -> Vec<String> {
    let on = [
        ui.get_cfg_wake_on_poked(),
        ui.get_cfg_wake_on_vote(),
        ui.get_cfg_wake_on_board(),
        ui.get_cfg_wake_on_wait(),
        ui.get_cfg_wake_on_external(),
        ui.get_cfg_wake_active(),
        ui.get_cfg_wake_task(),
        ui.get_cfg_wake_help(),
        ui.get_cfg_wake_problem(),
        ui.get_cfg_wake_expired(),
        ui.get_cfg_wake_complete(),
    ];
    molt_core::wake::WAKE_REASONS
        .iter()
        .zip(on)
        .filter(|(_, on)| *on)
        .map(|(r, _)| (*r).to_string())
        .collect()
}

/// Gather the config-tab draft properties into a [`SessionSettings`].
pub(crate) fn read_settings_draft(ui: &AppWindow, stored: &SessionSettings) -> SessionSettings {
    let d = SessionSettings::default();
    SessionSettings {
        headless: ui.get_cfg_headless(),
        // not a config-tab field: the relay pool and the clearnet decision
        // are edited through the Relay* commands, never the settings draft.
        // Carried as false here and re-merged by the engine, exactly like
        // `relays` below (save_settings can neither inject nor wipe them).
        clearnet_relays_enabled: false,
        // edited live through set_fonts, never the draft; the engine
        // re-merges the stored sizes on save
        font_app: d.font_app,
        font_nav: d.font_nav,
        font_editor: d.font_editor,
        discussion_groups_open: stored.discussion_groups_open.clone(),
        // not a config-tab field: the draft echoes the STORED cap so a
        // wholesale save keeps it (0 is a VALUE now — sharing off, FP4)
        file_cap_bytes: stored.file_cap_bytes,
        mirror_publish_interval_secs: stored.mirror_publish_interval_secs,
        mirror_daily_bytes: stored.mirror_daily_bytes,
        external_files_bytes: gb_field(&ui.get_cfg_external_files(), stored.external_files_bytes),
        log_file: stored.log_file,
        workspace_dir: ui.get_cfg_workspace_dir().to_string(),
        download_dir: ui.get_cfg_download_dir().to_string(),
        sound_message: sound_name(ui.get_cfg_sound_message_index()),
        sound_vote: sound_name(ui.get_cfg_sound_vote_index()),
        sound_poke: sound_name(ui.get_cfg_sound_poke_index()),
        poke_enabled: ui.get_cfg_poke_enabled(),
        poke_wake_command: command_field(&ui.get_cfg_poke_wake(), &stored.poke_wake_command),
        wake_min_interval_secs: number_field(&ui.get_cfg_wake_rest(), stored.wake_min_interval_secs)
            .min(molt_core::WAKE_MIN_INTERVAL_MAX),
        wake_on: wake_on_draft(ui),
        wake_external_min_interval_secs: number_field(
            &ui.get_cfg_wake_external_rest(),
            stored.wake_external_min_interval_secs,
        )
        .min(molt_core::WAKE_MIN_INTERVAL_MAX),
        wake_external_daily_max: number_field(&ui.get_cfg_wake_external_daily(), stored.wake_external_daily_max)
            .min(molt_core::WAKE_EXTERNAL_DAILY_MAX),
        wake_timeout_secs: number_field(&ui.get_cfg_wake_timeout(), stored.wake_timeout_secs)
            .clamp(1, molt_core::WAKE_TIMEOUT_MAX),
        wake_chat_lines: ui.get_cfg_wake_chat_lines(),
        read_receipts: ui.get_cfg_read_receipts(),
        s3_backup: ui.get_cfg_s3_backup(),
        s3_endpoint: ui.get_cfg_s3_endpoint().to_string(),
        s3_access_key: ui.get_cfg_s3_access().to_string(),
        s3_secret_key: ui.get_cfg_s3_secret().to_string(),
        s3_bucket: ui.get_cfg_s3_bucket().to_string(),
        s3_interval_min: ui.get_cfg_s3_interval() as u16,
        s3_keep_copies: ui.get_cfg_s3_copies() as u16,
        s3_max_bytes: mib_text_to_bytes(&ui.get_cfg_s3_max(), stored.s3_max_bytes),
        // its door is the acknowledgement modal (patch_settings)
        s3_plaintext_confirmed: stored.s3_plaintext_confirmed.clone(),
        mcp_port: ui.get_cfg_mcp_port() as u16,
        mcp_allow: ui.get_cfg_mcp_allow().to_string(),
        mcp_token: ui.get_cfg_mcp_token().to_string(),
        mcp_read_token: ui.get_cfg_mcp_read_token().to_string(),
        mcp_check_token: ui.get_cfg_mcp_check_token().to_string(),
        anonymity: net_name(ui.get_cfg_network_index()),
        tor_mode: mode_name(ui.get_cfg_tor_mode_index()),
        tor_port: ui.get_cfg_tor_port() as u16,
        // The relay pool is not part of the settings draft: it is edited live
        // through the `Relay*` commands (URL validation + the clearnet
        // acknowledgement live there), and the engine keeps the live pool on
        // save regardless of what a draft carries.
        relays: Vec::new(),
        // the purse's daemon is not a config-tab field yet: echo the stored one
        wallet_daemon_url: stored.wallet_daemon_url.clone(),
        wallet_daemon_confirmed: stored.wallet_daemon_confirmed,
        wallet_daemon_login: stored.wallet_daemon_login.clone(),
        wallet_network: stored.wallet_network.clone(),
        // its door is patch_settings (the switch acts at once)
        wiki_agent_search: stored.wiki_agent_search,
        wiki_semantic: stored.wiki_semantic,
        wiki_model_dir: stored.wiki_model_dir.clone(),
        consulate_rest: ui.get_cfg_consulate_rest(),
        consulate_mcp: ui.get_cfg_consulate_mcp(),
        consulate_bind: if ui.get_cfg_consulate_bind_index() == 1 { "::1" } else { "127.0.0.1" }.to_string(),
        consulate_port: u16::try_from(ui.get_cfg_consulate_port()).unwrap_or(stored.consulate_port),
        consulate_check: ui.get_cfg_consulate_check(),
        consulate_check_command: ui.get_cfg_consulate_check_command().to_string(),
    }
}

/// Settings the form does not hold; each has a door of its own.
pub(crate) const NOT_OF_THE_FORM: [&str; 13] = [
    "relays", "clearnet_relays_enabled", "font_app", "font_nav", "font_editor", "discussion_groups_open",
    "wallet_daemon_url", "wallet_daemon_confirmed", "wallet_network", "s3_plaintext_confirmed",
    "wiki_agent_search", "wiki_semantic", "wiki_model_dir",
];

/// What the form was filled from, and how it showed that: what differs from
/// `shown` is a member's edit.
#[derive(Clone, Default)]
struct Base {
    from: SessionSettings,
    shown: SessionSettings,
    /// Which filling of the form this is.
    filling: u64,
    /// A save from an earlier filling landed: the form does not show it.
    old: bool,
}

/// A window's form over all its fillings; its saves move the base along.
#[derive(Default)]
struct Filled {
    base: Mutex<Base>,
    /// One save at a time; the last draft that was saved.
    saving: tokio::sync::Mutex<u64>,
    drafts: AtomicU64,
    /// Drafts whose save is not over. The form is not filled meanwhile.
    out: AtomicUsize,
}

impl Filled {
    fn base(&self) -> Base {
        self.base.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn fill(&self, from: &SessionSettings, shown: SessionSettings) {
        let mut base = self.base.lock().unwrap_or_else(PoisonError::into_inner);
        *base = Base { from: from.clone(), shown, filling: base.filling + 1, old: false };
    }

    /// `values` of filling `of` are saved.
    fn landed(&self, of: u64, values: &Fields) {
        let mut guard = self.base.lock().unwrap_or_else(PoisonError::into_inner);
        let base = &mut *guard;
        merge(&mut base.from, values);
        if of == base.filling {
            merge(&mut base.shown, values);
        } else {
            base.old = true;
        }
    }
}

fn merge(into: &mut SessionSettings, values: &Fields) {
    let mut all = fields(into);
    all.extend(values.clone());
    if let Ok(with) = serde_json::from_value(all.into()) {
        *into = with;
    }
}

/// The form as it stood when a save was asked for; the save is over when this
/// is dropped.
pub(crate) struct Draft {
    filled: Arc<Filled>,
    nr: u64,
    base: Base,
    settings: SessionSettings,
}

impl Drop for Draft {
    fn drop(&mut self) {
        self.filled.out.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn form_draft(ui: &AppWindow) -> Draft {
    // the defaults before the first time
    let filled = filled(ui).unwrap_or_default();
    filled.out.fetch_add(1, Ordering::SeqCst);
    let nr = filled.drafts.fetch_add(1, Ordering::SeqCst) + 1;
    let base = filled.base();
    let settings = read_settings_draft(ui, &base.shown);
    Draft { filled, nr, base, settings }
}

/// The endpoint the form was filled with.
pub(crate) fn endpoint_shown(ui: &AppWindow) -> String {
    filled(ui).map(|f| f.base().shown.s3_endpoint).unwrap_or_default()
}

thread_local! {
    /// Of the window beside it.
    static FILLED: RefCell<Option<(slint::Weak<AppWindow>, Arc<Filled>)>> = const { RefCell::new(None) };
}

fn filled(ui: &AppWindow) -> Option<Arc<Filled>> {
    let same = |w: &slint::Weak<AppWindow>| w.upgrade().is_some_and(|w| std::ptr::eq(w.window(), ui.window()));
    FILLED.with(|c| c.borrow().as_ref().filter(|(w, _)| same(w)).map(|(_, f)| f.clone()))
}

type Fields = serde_json::Map<String, serde_json::Value>;

/// The settings by name, the secrets included, which do not serialize.
fn fields(s: &SessionSettings) -> Fields {
    let Ok(serde_json::Value::Object(mut m)) = serde_json::to_value(s) else { return serde_json::Map::new() };
    for (name, secret) in [
        ("mcp_token", &s.mcp_token),
        ("mcp_read_token", &s.mcp_read_token),
        ("mcp_check_token", &s.mcp_check_token),
        ("s3_secret_key", &s.s3_secret_key),
        ("wallet_daemon_login", &s.wallet_daemon_login),
    ] {
        m.insert(name.to_string(), secret.as_str().into());
    }
    m
}

/// The member's edits in `draft`.
fn edits(shown: &SessionSettings, draft: &SessionSettings) -> Fields {
    let (old, mut new) = (fields(shown), fields(draft));
    new.retain(|k, v| old.get(k) != Some(v) && !NOT_OF_THE_FORM.contains(&k.as_str()));
    new
}

/// Whether the form of `ui` holds unsaved edits.
pub(crate) fn form_edited(ui: &AppWindow) -> bool {
    filled(ui).is_some_and(|f| settings_draft_differs(&f.base().shown, ui))
}

/// Whether the form is to be filled with `live`: it changed, and no edit
/// would be lost. An edit that is saved is none any more.
pub(crate) fn form_is_due(ui: &AppWindow, live: &SessionSettings) -> bool {
    let Some(f) = filled(ui) else { return true };
    if f.out.load(Ordering::SeqCst) > 0 {
        // [`save_over`] comes back to it
        return false;
    }
    if ui.get_screen() == AppScreen::Settings {
        let (base, now) = (f.base(), fields(live));
        let mut landed = edits(&base.shown, &read_settings_draft(ui, &base.shown));
        landed.retain(|k, v| now.get(k) == Some(v));
        f.landed(base.filling, &landed);
        if form_edited(ui) {
            return false;
        }
    }
    let base = f.base();
    base.old || base.from != *live
}

#[cfg(test)]
pub(crate) fn saves_out(ui: &AppWindow) -> usize {
    filled(ui).map_or(0, |f| f.out.load(Ordering::SeqCst))
}

/// Fills the form with `live` if [`form_is_due`].
pub(crate) fn form_follow(ui: &AppWindow, live: &SessionSettings) {
    if form_is_due(ui, live) {
        apply_settings_fields(ui, live);
    }
}

/// After a save, whatever came of it: the form catches up with what was
/// changed meanwhile.
pub(crate) async fn save_over(w: &WalletHandle, weak: &slint::Weak<AppWindow>, draft: Draft) {
    drop(draft);
    if let Ok(molt_core::Reply::Session(s)) = w.execute(Command::ReadSession).await {
        let _ = weak.upgrade_in_event_loop(move |ui| form_follow(&ui, &s.settings));
    }
}

/// Saves the member's edits with ONE command: the engine checks all of it
/// before any of it holds. One that was changed elsewhere since the form was
/// filled refuses the save.
pub(crate) async fn save_draft(w: &WalletHandle, draft: &Draft) -> Result<(), molt_core::MoltError> {
    let mut saved = draft.filled.saving.lock().await;
    // within a filling an earlier save moved the base; edits of another one
    // are told apart by its own
    let now = draft.filled.base();
    let same = now.filling == draft.base.filling;
    let base = if same { now } else { draft.base.clone() };
    if same && *saved > draft.nr {
        // a later one was faster and held all of this
        return Ok(());
    }
    let live = match w.execute(Command::ReadSession).await? {
        molt_core::Reply::Session(s) => fields(&s.settings),
        _ => return Err(molt_core::MoltError::Engine("no session".to_string())),
    };
    let edited = edits(&base.shown, &draft.settings);
    let mut patch = edited.clone();
    patch.retain(|k, v| live.get(k) != Some(v));
    let from = fields(&base.from);
    let both: Vec<&str> = patch.keys().filter(|k| live.get(*k) != from.get(*k)).map(String::as_str).collect();
    if !both.is_empty() {
        return Err(molt_core::MoltError::Settings(format!("{CHANGED_ELSEWHERE}{}", both.join(", "))));
    }
    if patch.is_empty() {
        // a save without a change is answered like any other
        patch.extend(live.get_key_value("mcp_port").map(|(k, v)| (k.clone(), v.clone())));
    }
    w.execute(Command::PatchSettings { patch: patch.into() }).await?;
    draft.filled.landed(base.filling, &edited);
    *saved = draft.nr.max(*saved);
    Ok(())
}

/// The refusal of [`save_draft`]; the names follow.
pub(crate) const CHANGED_ELSEWHERE: &str = "nothing saved, changed elsewhere meanwhile: ";

/// [`save_draft`] fire-and-forget, an error as a toast.
pub(crate) fn issue_draft(rt: &Handle, wallet: &WalletHandle, weak: &slint::Weak<AppWindow>, draft: Draft) {
    let w = wallet.clone();
    let weak = weak.clone();
    rt.spawn(async move {
        if let Err(e) = save_draft(&w, &draft).await {
            let _ = weak.upgrade_in_event_loop(move |ui| ui.invoke_show_toast_error(error_toast(&ui, &e)));
        }
        save_over(&w, &weak, draft).await;
    });
}

/// Push one settings value into the draft form fields (the mirror on real
/// changes, and the leave-guard's "discard" reset).
pub(crate) fn apply_settings_fields(ui: &AppWindow, s: &SessionSettings) {
    ui.set_cfg_headless(s.headless);
    ui.set_cfg_workspace_dir(s.workspace_dir.clone().into());
    ui.set_cfg_download_dir(s.download_dir.clone().into());
    ui.set_cfg_s3_backup(s.s3_backup);
    ui.set_cfg_s3_endpoint(s.s3_endpoint.clone().into());
    ui.set_cfg_s3_access(s.s3_access_key.clone().into());
    ui.set_cfg_s3_secret(s.s3_secret_key.clone().into());
    ui.set_cfg_s3_bucket(s.s3_bucket.clone().into());
    ui.set_cfg_s3_interval(i32::from(s.s3_interval_min));
    ui.set_cfg_s3_copies(i32::from(s.s3_keep_copies));
    ui.set_cfg_s3_max(mib_label(s.s3_max_bytes).into());
    ui.set_cfg_mcp_port(s.mcp_port as i32);
    ui.set_cfg_mcp_allow(s.mcp_allow.clone().into());
    ui.set_cfg_consulate_rest(s.consulate_rest);
    ui.set_cfg_consulate_mcp(s.consulate_mcp);
    ui.set_cfg_consulate_port(i32::from(s.consulate_port));
    ui.set_cfg_consulate_bind_index(i32::from(s.consulate_bind == "::1"));
    ui.set_cfg_mcp_token(s.mcp_token.clone().into());
    ui.set_cfg_mcp_read_token(s.mcp_read_token.clone().into());
    ui.set_cfg_mcp_check_token(s.mcp_check_token.clone().into());
    ui.set_cfg_consulate_check(s.consulate_check);
    ui.set_cfg_consulate_check_command(s.consulate_check_command.clone().into());
    ui.set_cfg_sound_message_index(sound_index(&s.sound_message));
    ui.set_cfg_sound_vote_index(sound_index(&s.sound_vote));
    ui.set_cfg_sound_poke_index(sound_index(&s.sound_poke));
    ui.set_cfg_poke_enabled(s.poke_enabled);
    ui.set_cfg_poke_wake(s.poke_wake_command.clone().into());
    let on = |r: &str| s.wake_on.iter().any(|w| w == r);
    ui.set_cfg_wake_on_poked(on("poked"));
    ui.set_cfg_wake_on_vote(on("vote_pending"));
    ui.set_cfg_wake_on_board(on("board"));
    ui.set_cfg_wake_on_wait(on("wait_due"));
    ui.set_cfg_wake_active(on("workflow_active"));
    ui.set_cfg_wake_task(on("workflow_task"));
    ui.set_cfg_wake_help(on("workflow_help"));
    ui.set_cfg_wake_problem(on("workflow_problem"));
    ui.set_cfg_wake_expired(on("workflow_expired"));
    ui.set_cfg_wake_complete(on("workflow_complete"));
    ui.set_cfg_wake_on_external(on(molt_core::wake::EXTERNAL_REASON));
    ui.set_cfg_wake_external_rest(s.wake_external_min_interval_secs.to_string().into());
    ui.set_cfg_external_files(crate::labels::gb_label(s.external_files_bytes).into());
    ui.set_cfg_wake_external_daily(s.wake_external_daily_max.to_string().into());
    ui.set_cfg_wake_rest(s.wake_min_interval_secs.to_string().into());
    ui.set_cfg_wake_timeout(s.wake_timeout_secs.to_string().into());
    ui.set_cfg_wake_chat_lines(s.wake_chat_lines);
    ui.set_cfg_read_receipts(s.read_receipts);
    ui.set_cfg_network_index(net_index(&s.anonymity));
    ui.set_cfg_tor_mode_index(mode_index(&s.tor_mode));
    ui.set_cfg_tor_port(s.tor_port as i32);
    let form = filled(ui).unwrap_or_else(|| {
        let new = Arc::<Filled>::default();
        FILLED.with(|c| *c.borrow_mut() = Some((ui.as_weak(), new.clone())));
        new
    });
    form.fill(s, read_settings_draft(ui, s));
}

/// Why the checker of texts from outside gets nothing now; "" = it does.
pub(crate) fn check_warning(lang: i32, status: &str) -> &'static str {
    use molt_core::check::check_status as c;
    let l = crate::i18n::Lexicon::of(lang);
    match status {
        c::NOT_SET_UP => l.check_not_set_up,
        c::NO_PORT => l.check_no_port,
        c::DAILY_CAP => l.check_daily_cap,
        c::COUNT_UNREADABLE => l.check_count_unreadable,
        c::COUNT_UNSAVED => l.check_count_unsaved,
        c::SILENT => l.check_silent,
        _ => "",
    }
}

/// The Settings index row (`wiki_search.md` §6).
pub(crate) fn wiki_index_line(lang: i32, v: &molt_core::WikiSearchView) -> String {
    let l = crate::i18n::Lexicon::of(lang);
    match v.index_state.as_str() {
        "ready" => {
            #[allow(clippy::cast_precision_loss)] // a display figure
            let mb = v.index_bytes as f64 / 1_000_000.0;
            l.set_wiki_index_ready
                .replace("{p}", &v.index_pages.to_string())
                .replace("{mb}", &format!("{mb:.1}"))
        }
        "building" => l.set_wiki_index_building.to_string(),
        _ => l.set_wiki_index_off.to_string(),
    }
}

/// The Settings meaning row: the engine's state, its EN reason in `lang`.
pub(crate) fn wiki_meaning_line(lang: i32, m: &molt_core::WikiModelState) -> String {
    let l = crate::i18n::Lexicon::of(lang);
    match m.state.as_str() {
        "checking" => l.set_meaning_checking.to_string(),
        "loading" => l.set_meaning_loading.to_string(),
        "ready" => l.set_meaning_ready.replace("{name}", &m.name),
        "failed" => {
            let r = m.reason.as_str();
            if r == "cannot read the folder" {
                l.set_meaning_unreadable.to_string()
            } else if r == "cannot load the model" {
                l.set_meaning_load_failed.to_string()
            } else if let Some(rest) = r.strip_prefix("not a supported model: ") {
                let (file, hash12) = rest.split_once(' ').unwrap_or((rest, ""));
                l.set_meaning_wrong.replace("{file}", file).replace("{hash12}", hash12)
            } else if let Some(file) = r.strip_suffix(" missing") {
                l.set_meaning_missing.replace("{file}", file)
            } else {
                r.to_string()
            }
        }
        _ => l.set_meaning_none.to_string(),
    }
}

/// §5: the bar searches by meaning only with the agent switch on, a ready
/// model and Meaning on.
pub(crate) fn meaning_on(sv: &molt_core::SessionView) -> bool {
    sv.settings.wiki_agent_search && sv.settings.wiki_semantic && sv.wiki_search.model.state == "ready"
}

/// The explainer's lines, in the engine's order; the first model listed
/// is the recommended one.
pub(crate) fn wiki_model_lines(models: &[molt_core::WikiModelInfo]) -> Vec<crate::WikiModelLine> {
    let mut out = Vec::new();
    for (i, m) in models.iter().enumerate() {
        // a file listed in several versions counts at its largest
        let mut sizes: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
        for f in &m.files {
            let e = sizes.entry(f.name.as_str()).or_default();
            *e = (*e).max(f.bytes);
        }
        out.push(crate::WikiModelLine {
            kind: 0,
            text: m.name.clone().into(),
            mb: sizes.values().sum::<u64>().div_ceil(1_000_000).to_string().into(),
            licence: m.licence.clone().into(),
            languages: m.languages.clone().into(),
            recommended: i == 0,
            ..crate::WikiModelLine::default()
        });
        out.push(crate::WikiModelLine {
            kind: 1,
            text: m.source.clone().into(),
            copy: m.source.clone().into(),
            ..crate::WikiModelLine::default()
        });
        for f in &m.files {
            let short: String = f.sha256.chars().take(16).collect();
            out.push(crate::WikiModelLine {
                kind: 2,
                text: format!("{}  {short}...", f.name).into(),
                copy: f.sha256.clone().into(),
                ..crate::WikiModelLine::default()
            });
        }
    }
    out
}

/// The cost line: the ready model's, else the first listed.
pub(crate) fn wiki_model_cost(lang: i32, lines: &[crate::WikiModelLine], current: &molt_core::WikiModelState) -> String {
    let mut heads = lines.iter().filter(|l| l.kind == 0);
    let ready = (current.state == "ready").then_some(current.name.as_str());
    let Some(head) = heads.clone().find(|l| Some(l.text.as_str()) == ready).or_else(|| heads.next()) else {
        return String::new();
    };
    crate::i18n::Lexicon::of(lang).set_model_cost.replace("{mb}", &head.mb)
}

/// The `WikiModels` reply into the explainer.
pub(crate) fn apply_wiki_models(ui: &AppWindow, models: &[molt_core::WikiModelInfo], current: &molt_core::WikiModelState) {
    let lines = wiki_model_lines(models);
    ui.set_wiki_model_cost(wiki_model_cost(ui.get_lang_index(), &lines, current).into());
    crate::models::sync_model(&ui.get_wiki_model_lines(), lines, PartialEq::eq, |m| ui.set_wiki_model_lines(m));
}

/// The live wiki search block: the switches, the index and meaning rows,
/// and whether the bar searches by meaning.
pub(crate) fn apply_wiki_search(ui: &AppWindow, lang: i32, sv: &molt_core::SessionView) {
    use slint::{ComponentHandle, Model};
    ui.set_wiki_agent_search(sv.settings.wiki_agent_search);
    ui.set_wiki_index_line(wiki_index_line(lang, &sv.wiki_search).into());
    let model = &sv.wiki_search.model;
    ui.set_wiki_semantic(sv.settings.wiki_semantic);
    ui.set_wiki_model_ready(model.state == "ready");
    ui.set_wiki_model_dir(model.dir.clone().into());
    ui.set_wiki_meaning_line(wiki_meaning_line(lang, model).into());
    let lines: Vec<crate::WikiModelLine> = ui.get_wiki_model_lines().iter().collect();
    ui.set_wiki_model_cost(wiki_model_cost(lang, &lines, model).into());
    ui.global::<crate::WikiState>().set_search_meaning(meaning_on(sv));
}

/// The endpoint to acknowledge before it is used: plaintext to a clearnet
/// host that `confirmed` does not name yet.
pub(crate) fn s3_plaintext_ask(endpoint: &str, confirmed: &str) -> Option<String> {
    let endpoint = endpoint.trim();
    (molt_core::relay::s3_plaintext_clearnet(endpoint) && confirmed.trim() != endpoint)
        .then(|| endpoint.to_string())
}
