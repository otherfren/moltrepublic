// SPDX-License-Identifier: GPL-3.0-or-later
//! The window's one way to the engine. A command about a republic carries
//! the one on screen when the button was pressed; the engine refuses it
//! once another is open, so a vote never lands in the wrong one.

use molt_core::{Command, MoltError, Reply};
use molt_engine::WalletHandle;
use slint::ComponentHandle;

use crate::{AppWindow, WikiState};

#[derive(Clone)]
pub(crate) struct Node(WalletHandle);

impl From<WalletHandle> for Node {
    fn from(w: WalletHandle) -> Self {
        Self(w)
    }
}

impl Node {
    /// For commands about `workspace`.
    pub(crate) fn at(&self, workspace: &str) -> WalletHandle {
        self.0.for_workspace(workspace)
    }

    /// For [`of_node`] commands. Any other is refused while a republic is open.
    pub(crate) async fn execute(&self, cmd: Command) -> Result<Reply, MoltError> {
        let ours = of_node(&cmd);
        debug_assert!(ours, "a command about a republic without naming it");
        if ours {
            self.0.execute(cmd).await
        } else {
            self.at("").execute(cmd).await
        }
    }

    /// Unbound, for what reads whichever republic is open (the mirror) and
    /// for the settings. `tests::node` lists who may.
    pub(crate) fn unbound(&self) -> &WalletHandle {
        &self.0
    }
}

/// The republic whose cards are on screen. After a switch those are the old
/// one's until its successor's are read.
pub(crate) fn shown(ui: &AppWindow) -> String {
    let g = ui.global::<WikiState>();
    let shown = g.get_shown_ws();
    if shown.is_empty() { g.get_ws_id() } else { shown }.to_string()
}

/// A command about this node or one that names its republic itself. What is
/// missing here counts as one about the republic.
pub(crate) fn of_node(cmd: &Command) -> bool {
    use Command as C;
    matches!(
        cmd,
        C::ReadSession
            | C::UiPublish { .. }
            | C::Navigate { .. }
            | C::SelectSurface { .. }
            | C::SelectView { .. }
            | C::ClearNotice
            | C::SetLanguage { .. }
            | C::SetTheme { .. }
            | C::SetFonts { .. }
            | C::SetDiscussionGroup { .. }
            | C::SetReadReceipts { .. }
            | C::PatchSettings { .. }
            | C::SaveSettings { .. }
            | C::ReloadSettings { .. }
            | C::RelayAdd { .. }
            | C::RelayRemove { .. }
            | C::RelayMove { .. }
            | C::RelayConfirm { .. }
            | C::RelayRevoke { .. }
            | C::RelayProbe { .. }
            | C::RelayClearnetSession { .. }
            | C::OpenWorkspace { .. }
            | C::CloseWorkspace
            | C::DeleteWorkspace { .. }
            | C::SetWorkspaceBackup { .. }
            | C::EncryptWorkspace { .. }
            | C::DecryptWorkspace { .. }
            | C::RevealSeed { .. }
            | C::ExportWorkspace { .. }
            | C::RestoreStart { .. }
            | C::RestoreCancel
            | C::RestoreFinish
            | C::CreateStart { .. }
            | C::CreatePropose { .. }
            | C::CreateCancel
            | C::CreateFinish
            | C::ConfirmSeedBackup { .. }
            | C::JoinStart { .. }
            | C::JoinConfirmCharter
            | C::JoinDeclineCharter
            | C::JoinFinish
            | C::JoinCancel
            | C::RecoverStart { .. }
            | C::RecoverCancel
            | C::NetTestS3 { .. }
            | C::NetTestTor { .. }
            | C::NetResetTor
            | C::NetListBackups
            | C::BackupFetch { .. }
            | C::ReadLog { .. }
            | C::ReadMcpLog { .. }
            | C::SupportDump { share: false, .. }
            | C::WikiModels
            | C::TestCheck { .. }
            | C::TestWake { .. }
            | C::SetWakeCommand { .. }
            | C::SetNodePosture { .. }
    )
}
