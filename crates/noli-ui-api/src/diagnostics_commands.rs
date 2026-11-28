use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Closed command identity; no provider or caller-controlled name can enter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum DiagnosticsCommandName {
    #[serde(rename = "access.revoke")]
    AccessRevoke,
    #[serde(rename = "agents.follow_up")]
    AgentsFollowUp,
    #[serde(rename = "agents.kill")]
    AgentsKill,
    #[serde(rename = "agents.list")]
    AgentsList,
    #[serde(rename = "agents.output")]
    AgentsOutput,
    #[serde(rename = "agents.steer")]
    AgentsSteer,
    #[serde(rename = "agents.turn")]
    AgentsTurn,
    #[serde(rename = "attachments.read")]
    AttachmentsRead,
    #[serde(rename = "bridge.update")]
    BridgeUpdate,
    #[serde(rename = "bridge.update_check")]
    BridgeUpdateCheck,
    #[serde(rename = "claude_code.update")]
    ClaudeCodeUpdate,
    #[serde(rename = "claude_code.update_check")]
    ClaudeCodeUpdateCheck,
    #[serde(rename = "codex.update")]
    CodexUpdate,
    #[serde(rename = "codex.update_check")]
    CodexUpdateCheck,
    #[serde(rename = "commands.status")]
    CommandsStatus,
    #[serde(rename = "context.reference_activate")]
    ContextReferenceActivate,
    #[serde(rename = "context.reference_delegate")]
    ContextReferenceDelegate,
    #[serde(rename = "context.reference_prepare")]
    ContextReferencePrepare,
    #[serde(rename = "context.reference_revoke")]
    ContextReferenceRevoke,
    #[serde(rename = "context.reference_status")]
    ContextReferenceStatus,
    #[serde(rename = "diagnostics.capture")]
    DiagnosticsCapture,
    #[serde(rename = "diagnostics.export")]
    DiagnosticsExport,
    #[serde(rename = "diagnostics.get")]
    DiagnosticsGet,
    #[serde(rename = "fs.list_folders")]
    FsListFolders,
    #[serde(rename = "gateway")]
    Gateway,
    #[serde(rename = "gateway.sync")]
    GatewaySync,
    /// Dispatch-only subtype: duration includes an intentional long-poll wait.
    #[serde(rename = "gateway.sync.watch")]
    GatewaySyncWatch,
    #[serde(rename = "inputs.answer")]
    InputsAnswer,
    #[serde(rename = "inputs.activity")]
    InputsActivity,
    #[serde(rename = "jobs.cancel")]
    JobsCancel,
    #[serde(rename = "mesh.controllers")]
    MeshControllers,
    #[serde(rename = "omp.control")]
    OmpControl,
    #[serde(rename = "omp.install")]
    OmpInstall,
    #[serde(rename = "omp.sync_exchange")]
    OmpSyncExchange,
    #[serde(rename = "omp.sync_identity")]
    OmpSyncIdentity,
    #[serde(rename = "omp.update")]
    OmpUpdate,
    #[serde(rename = "omp.update_check")]
    OmpUpdateCheck,
    #[serde(rename = "omp.update_pair")]
    OmpUpdatePair,
    #[serde(rename = "projects.add")]
    ProjectsAdd,
    #[serde(rename = "projects.branches")]
    ProjectsBranches,
    #[serde(rename = "projects.cancel_clone")]
    ProjectsCancelClone,
    #[serde(rename = "projects.icon")]
    ProjectsIcon,
    #[serde(rename = "projects.icon_cache")]
    ProjectsIconCache,
    #[serde(rename = "projects.retry_clone")]
    ProjectsRetryClone,
    #[serde(rename = "queued.add")]
    QueuedAdd,
    #[serde(rename = "queued.edit")]
    QueuedEdit,
    #[serde(rename = "queued.move")]
    QueuedMove,
    #[serde(rename = "queued.remove")]
    QueuedRemove,
    #[serde(rename = "queued.resume")]
    QueuedResume,
    #[serde(rename = "queued.steer")]
    QueuedSteer,
    #[serde(rename = "server.info")]
    ServerInfo,
    #[serde(rename = "server.rescan")]
    ServerRescan,
    #[serde(rename = "session.commands")]
    SessionCommands,
    #[serde(rename = "session.compact")]
    SessionCompact,
    #[serde(rename = "session.handoff")]
    SessionHandoff,
    #[serde(rename = "session.native")]
    SessionNative,
    #[serde(rename = "session.set_approval")]
    SessionSetApproval,
    #[serde(rename = "session.set_auto_compaction")]
    SessionSetAutoCompaction,
    #[serde(rename = "session.set_extended_context")]
    SessionSetExtendedContext,
    #[serde(rename = "session.set_model")]
    SessionSetModel,
    #[serde(rename = "session.set_prewalk")]
    SessionSetPrewalk,
    #[serde(rename = "session.set_thinking")]
    SessionSetThinking,
    #[serde(rename = "session.stop")]
    SessionStop,
    #[serde(rename = "settings.get")]
    SettingsGet,
    #[serde(rename = "settings.patch")]
    SettingsPatch,
    #[serde(rename = "sources.lookup")]
    SourcesLookup,
    #[serde(rename = "terminal.close")]
    TerminalClose,
    #[serde(rename = "terminal.interrupt")]
    TerminalInterrupt,
    #[serde(rename = "terminal.open")]
    TerminalOpen,
    #[serde(rename = "terminal.read")]
    TerminalRead,
    #[serde(rename = "terminal.resize")]
    TerminalResize,
    #[serde(rename = "terminal.write")]
    TerminalWrite,
    #[serde(rename = "threads.approve_open")]
    ThreadsApproveOpen,
    #[serde(rename = "threads.archive")]
    ThreadsArchive,
    #[serde(rename = "threads.binding_history")]
    ThreadsBindingHistory,
    #[serde(rename = "threads.bindings")]
    ThreadsBindings,
    #[serde(rename = "threads.branch")]
    ThreadsBranch,
    #[serde(rename = "threads.cancel_finish")]
    ThreadsCancelFinish,
    #[serde(rename = "threads.create")]
    ThreadsCreate,
    #[serde(rename = "threads.delete")]
    ThreadsDelete,
    #[serde(rename = "threads.dismiss_open")]
    ThreadsDismissOpen,
    #[serde(rename = "threads.dismiss_tasks")]
    ThreadsDismissTasks,
    #[serde(rename = "threads.history")]
    ThreadsHistory,
    #[serde(rename = "threads.link_change")]
    ThreadsLinkChange,
    #[serde(rename = "threads.list_archived")]
    ThreadsListArchived,
    #[serde(rename = "threads.mark_read")]
    ThreadsMarkRead,
    #[serde(rename = "threads.refresh_remote")]
    ThreadsRefreshRemote,
    #[serde(rename = "threads.rename")]
    ThreadsRename,
    #[serde(rename = "threads.resolve_attention")]
    ThreadsResolveAttention,
    #[serde(rename = "threads.set_auto_settle")]
    ThreadsSetAutoSettle,
    #[serde(rename = "threads.settle")]
    ThreadsSettle,
    #[serde(rename = "threads.snooze")]
    ThreadsSnooze,
    #[serde(rename = "threads.unarchive")]
    ThreadsUnarchive,
    #[serde(rename = "threads.unlink_change")]
    ThreadsUnlinkChange,
    #[serde(rename = "threads.unsettle")]
    ThreadsUnsettle,
    #[serde(rename = "threads.unsnooze")]
    ThreadsUnsnooze,
    #[serde(rename = "turns.cancel")]
    TurnsCancel,
    #[serde(rename = "turns.interrupt")]
    TurnsInterrupt,
    #[serde(rename = "turns.send")]
    TurnsSend,
    #[serde(rename = "workspace.commit")]
    WorkspaceCommit,
    #[serde(rename = "workspace.configure_forge")]
    WorkspaceConfigureForge,
    #[serde(rename = "workspace.context")]
    WorkspaceContext,
    #[serde(rename = "workspace.diff")]
    WorkspaceDiff,
    #[serde(rename = "workspace.git")]
    WorkspaceGit,
    #[serde(rename = "workspace.git_action")]
    WorkspaceGitAction,
    #[serde(rename = "workspace.refresh_git")]
    WorkspaceRefreshGit,
    #[serde(rename = "workspace.search_files")]
    WorkspaceSearchFiles,
}

impl DiagnosticsCommandName {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "access.revoke" => Some(Self::AccessRevoke),
            "agents.follow_up" => Some(Self::AgentsFollowUp),
            "agents.kill" => Some(Self::AgentsKill),
            "agents.list" => Some(Self::AgentsList),
            "agents.output" => Some(Self::AgentsOutput),
            "agents.steer" => Some(Self::AgentsSteer),
            "agents.turn" => Some(Self::AgentsTurn),
            "attachments.read" => Some(Self::AttachmentsRead),
            "bridge.update" => Some(Self::BridgeUpdate),
            "bridge.update_check" => Some(Self::BridgeUpdateCheck),
            "claude_code.update" => Some(Self::ClaudeCodeUpdate),
            "claude_code.update_check" => Some(Self::ClaudeCodeUpdateCheck),
            "codex.update" => Some(Self::CodexUpdate),
            "codex.update_check" => Some(Self::CodexUpdateCheck),
            "commands.status" => Some(Self::CommandsStatus),
            "context.reference_activate" => Some(Self::ContextReferenceActivate),
            "context.reference_delegate" => Some(Self::ContextReferenceDelegate),
            "context.reference_prepare" => Some(Self::ContextReferencePrepare),
            "context.reference_revoke" => Some(Self::ContextReferenceRevoke),
            "context.reference_status" => Some(Self::ContextReferenceStatus),
            "diagnostics.capture" => Some(Self::DiagnosticsCapture),
            "diagnostics.export" => Some(Self::DiagnosticsExport),
            "diagnostics.get" => Some(Self::DiagnosticsGet),
            "fs.list_folders" => Some(Self::FsListFolders),
            "gateway" => Some(Self::Gateway),
            "gateway.sync" => Some(Self::GatewaySync),
            "inputs.answer" => Some(Self::InputsAnswer),
            "inputs.activity" => Some(Self::InputsActivity),
            "jobs.cancel" => Some(Self::JobsCancel),
            "mesh.controllers" => Some(Self::MeshControllers),
            "omp.control" => Some(Self::OmpControl),
            "omp.install" => Some(Self::OmpInstall),
            "omp.sync_exchange" => Some(Self::OmpSyncExchange),
            "omp.sync_identity" => Some(Self::OmpSyncIdentity),
            "omp.update" => Some(Self::OmpUpdate),
            "omp.update_check" => Some(Self::OmpUpdateCheck),
            "omp.update_pair" => Some(Self::OmpUpdatePair),
            "projects.add" => Some(Self::ProjectsAdd),
            "projects.branches" => Some(Self::ProjectsBranches),
            "projects.cancel_clone" => Some(Self::ProjectsCancelClone),
            "projects.icon" => Some(Self::ProjectsIcon),
            "projects.icon_cache" => Some(Self::ProjectsIconCache),
            "projects.retry_clone" => Some(Self::ProjectsRetryClone),
            "queued.add" => Some(Self::QueuedAdd),
            "queued.edit" => Some(Self::QueuedEdit),
            "queued.move" => Some(Self::QueuedMove),
            "queued.remove" => Some(Self::QueuedRemove),
            "queued.resume" => Some(Self::QueuedResume),
            "queued.steer" => Some(Self::QueuedSteer),
            "server.info" => Some(Self::ServerInfo),
            "server.rescan" => Some(Self::ServerRescan),
            "session.commands" => Some(Self::SessionCommands),
            "session.compact" => Some(Self::SessionCompact),
            "session.handoff" => Some(Self::SessionHandoff),
            "session.native" => Some(Self::SessionNative),
            "session.set_approval" => Some(Self::SessionSetApproval),
            "session.set_auto_compaction" => Some(Self::SessionSetAutoCompaction),
            "session.set_extended_context" => Some(Self::SessionSetExtendedContext),
            "session.set_model" => Some(Self::SessionSetModel),
            "session.set_prewalk" => Some(Self::SessionSetPrewalk),
            "session.set_thinking" => Some(Self::SessionSetThinking),
            "session.stop" => Some(Self::SessionStop),
            "settings.get" => Some(Self::SettingsGet),
            "settings.patch" => Some(Self::SettingsPatch),
            "sources.lookup" => Some(Self::SourcesLookup),
            "terminal.close" => Some(Self::TerminalClose),
            "terminal.interrupt" => Some(Self::TerminalInterrupt),
            "terminal.open" => Some(Self::TerminalOpen),
            "terminal.read" => Some(Self::TerminalRead),
            "terminal.resize" => Some(Self::TerminalResize),
            "terminal.write" => Some(Self::TerminalWrite),
            "threads.approve_open" => Some(Self::ThreadsApproveOpen),
            "threads.archive" => Some(Self::ThreadsArchive),
            "threads.binding_history" => Some(Self::ThreadsBindingHistory),
            "threads.bindings" => Some(Self::ThreadsBindings),
            "threads.branch" => Some(Self::ThreadsBranch),
            "threads.cancel_finish" => Some(Self::ThreadsCancelFinish),
            "threads.create" => Some(Self::ThreadsCreate),
            "threads.delete" => Some(Self::ThreadsDelete),
            "threads.dismiss_open" => Some(Self::ThreadsDismissOpen),
            "threads.dismiss_tasks" => Some(Self::ThreadsDismissTasks),
            "threads.history" => Some(Self::ThreadsHistory),
            "threads.link_change" => Some(Self::ThreadsLinkChange),
            "threads.list_archived" => Some(Self::ThreadsListArchived),
            "threads.mark_read" => Some(Self::ThreadsMarkRead),
            "threads.refresh_remote" => Some(Self::ThreadsRefreshRemote),
            "threads.rename" => Some(Self::ThreadsRename),
            "threads.resolve_attention" => Some(Self::ThreadsResolveAttention),
            "threads.set_auto_settle" => Some(Self::ThreadsSetAutoSettle),
            "threads.settle" => Some(Self::ThreadsSettle),
            "threads.snooze" => Some(Self::ThreadsSnooze),
            "threads.unarchive" => Some(Self::ThreadsUnarchive),
            "threads.unlink_change" => Some(Self::ThreadsUnlinkChange),
            "threads.unsettle" => Some(Self::ThreadsUnsettle),
            "threads.unsnooze" => Some(Self::ThreadsUnsnooze),
            "turns.cancel" => Some(Self::TurnsCancel),
            "turns.interrupt" => Some(Self::TurnsInterrupt),
            "turns.send" => Some(Self::TurnsSend),
            "workspace.commit" => Some(Self::WorkspaceCommit),
            "workspace.configure_forge" => Some(Self::WorkspaceConfigureForge),
            "workspace.context" => Some(Self::WorkspaceContext),
            "workspace.diff" => Some(Self::WorkspaceDiff),
            "workspace.git" => Some(Self::WorkspaceGit),
            "workspace.git_action" => Some(Self::WorkspaceGitAction),
            "workspace.refresh_git" => Some(Self::WorkspaceRefreshGit),
            "workspace.search_files" => Some(Self::WorkspaceSearchFiles),
            _ => None,
        }
    }
}
