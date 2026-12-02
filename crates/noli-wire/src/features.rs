//! Compatibility negotiation: supported version ranges and versioned,
//! additive features.
//!
//! ## Versions
//! Wire and UI API versions are separate domains (and separate from the
//! mesh pairing protocol, the desktop IPC, the mobile C ABI and the agent
//! protocol). Each build speaks a contiguous range of each
//! ([`MIN_WIRE_VERSION`]..=[`crate::WIRE_VERSION`],
//! [`noli_ui_api::MIN_UI_API_VERSION`]..=[`noli_ui_api::UI_API_VERSION`]).
//! The server lists the versions it speaks in its descriptor. A client
//! with none in common doesn't connect; [`select_version`] tells it which
//! side needs an update.
//!
//! ## Features
//! Command families, streams and stream item variants added after the
//! baseline are behind a [`Feature`]. The client offers every feature it
//! implements in `hello`; the server lists every feature it implements in
//! its descriptor and enables the intersection in `welcome`. A feature is
//! named `<family>@<version>`; an incompatible change to a family is a new
//! version, which a server may offer next to the old one. `terminal.stream`
//! predates the suffix and is version 1 of its family.
//!
//! A feature the server doesn't grant is unsupported: the client never
//! sends one of its commands or opens one of its streams to find out
//! (`noli_client::ConnectOptions::gate_features` enforces this), and the
//! app hides the surface or asks for a server update. A feature the client
//! doesn't know (a newer server's) is ignored. Commands and streams that
//! need no feature ([`BASELINE_COMMANDS`], [`BASELINE_STREAMS`]) are what
//! every wire-1 server accepts; a new command or stream must be classified
//! here (the contract test fails otherwise), and new families get a new
//! feature rather than joining the baseline.

use noli_ui_api::{
    GatewayRequest, HistoryPage, InputAnswer, InputPrompt, LiveEvent, ServerInfo, StreamItem, StreamRequest, ThreadItem,
    TimelineBody, TimelineItem, UiCommand, UiCommandResult,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The oldest wire version this build speaks.
pub const MIN_WIRE_VERSION: u32 = 1;

/// Enables the `terminal` stream ([`StreamRequest::Terminal`]). A server
/// without it closes the connection on that unknown request, so a client
/// opens it only when `welcome.features` includes this.
pub const FEATURE_TERMINAL_STREAM: &str = "terminal.stream";
/// Noli Tasks: tasks, attempts, hand-offs, dispatcher, watches, schedules,
/// coordination and progress, and the timeline's task snapshots.
pub const FEATURE_TASKS: &str = "tasks@1";
/// Forge reads: resources, issues, CI, boards, reviews, merge previews and
/// releases.
pub const FEATURE_FORGE_READS: &str = "forge.reads@1";
/// Forge approvals and their input prompts.
pub const FEATURE_FORGE_APPROVALS: &str = "forge.approvals@1";
/// Durable, exact-content CI read consent in the message dock.
pub const FEATURE_FORGE_READ_CONSENT: &str = "forge.read_consent@1";
/// Binds existing provider update commands to discovery offers and exposes operation results.
pub const FEATURE_PROVIDER_CLI_UPDATE_OFFERS: &str = "provider_cli_update_offers@1";
/// Forge writes: issue drafts, mutations, read grants and the agent proxy.
pub const FEATURE_FORGE_WRITES: &str = "forge.writes@1";
/// Forge accounts and native sign-in.
pub const FEATURE_FORGE_ACCOUNTS: &str = "forge.accounts@1";
/// Main-agent PR/MR watches and their retained event outcomes.
pub const FEATURE_FORGE_WATCH: &str = "forge.watch@1";
/// The server-owned message queue (`queued.*`).
pub const FEATURE_QUEUE: &str = "queue@1";
/// Durable preferences and their stream.
pub const FEATURE_PREFERENCES: &str = "preferences@1";
/// The Gateway: accounts, usage and metrics reads, administration, and its
/// stream.
pub const FEATURE_GATEWAY: &str = "gateway@1";
/// `usage.projects` inside the Gateway command: project names, repositories
/// and icons for usage rows. A server without it rejects the unknown Gateway
/// operation, so a client sends it only when `welcome.features` includes
/// this; every other Gateway operation stays on [`FEATURE_GATEWAY`].
pub const FEATURE_GATEWAY_USAGE_PROJECTS: &str = "gateway.usage_projects@1";
/// Host-local Mesh controller views: each controller's observed role, kind
/// and presence (`mesh.controllers`).
pub const FEATURE_MESH_CONTROLLERS: &str = "mesh.controllers@1";
/// Ephemeral draft edits for resettable native form inactivity deadlines.
pub const FEATURE_INPUT_ACTIVITY: &str = "inputs.activity@1";
/// Child roster deltas: `subagents_changed` live events carry only the rows a
/// progress event changed. A client without it gets the whole roster as
/// `subagents` instead.
pub const FEATURE_ROSTER_DELTAS: &str = "roster.deltas@1";

/// One negotiable feature and everything that needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Feature {
    /// What `hello`, the descriptor and `welcome` carry.
    pub name: &'static str,
    pub family: &'static str,
    pub version: u32,
    /// `command` tags ([`UiCommand::name`]) a client sends only with it.
    pub commands: &'static [&'static str],
    /// `stream` tags ([`StreamRequest::name`]) a client opens only with it.
    pub streams: &'static [&'static str],
    /// Stream item variants (`<type>.<kind>`) a server sends only to a
    /// client that negotiated it; a client must render them when it does.
    pub items: &'static [&'static str],
}

/// Every feature this crate defines, in a stable order.
pub const FEATURES: &[Feature] = &[
    Feature {
        name: FEATURE_TERMINAL_STREAM,
        family: "terminal.stream",
        version: 1,
        commands: &[],
        streams: &["terminal"],
        items: &[],
    },
    Feature {
        name: FEATURE_TASKS,
        family: "tasks",
        version: 1,
        commands: &[
            "tasks.start",
            "tasks.resume",
            "tasks.compensate",
            "tasks.list",
            "tasks.attempt_status",
            "tasks.attempt_history",
            "tasks.attempt_stop",
            "tasks.handoff",
            "tasks.handoff_record",
            "tasks.continue",
            "tasks.acceptance_observe",
            "tasks.dispatcher",
            "tasks.dispatcher_stop",
            "tasks.dispatcher_resume",
            "tasks.watches",
            "tasks.watch_install",
            "tasks.watch_control",
            "tasks.watch_allowlist",
            "tasks.schedules",
            "tasks.coordination",
            "task.progress",
        ],
        streams: &[],
        items: &["timeline_body.task_snapshot", "live_event.task_watches"],
    },
    Feature {
        name: FEATURE_FORGE_READS,
        family: "forge.reads",
        version: 1,
        commands: &[
            "forge.resources",
            "forge.issues",
            "forge.issue_write_read",
            "forge.ci",
            "forge.ci_data",
            "forge.ci_actions",
            "forge.boards",
            "forge.reviews",
            "forge.merge_preview",
            "forge.releases",
            "forge.release_assets",
        ],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_FORGE_APPROVALS,
        family: "forge.approvals",
        version: 1,
        commands: &["forge.approvals"],
        streams: &[],
        items: &["input_prompt.forge_approval", "input_answer.forge_approval"],
    },
    Feature {
        name: FEATURE_FORGE_READ_CONSENT,
        family: "forge.read_consent",
        version: 1,
        commands: &[],
        streams: &[],
        items: &["input_prompt.forge_read_consent"],
    },
    Feature {
        name: FEATURE_FORGE_WRITES,
        family: "forge.writes",
        version: 1,
        commands: &["forge.issue_drafts", "forge.mutations", "forge.proxy"],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_FORGE_WATCH,
        family: "forge.watch",
        version: 1,
        commands: &[],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_FORGE_ACCOUNTS,
        family: "forge.accounts",
        version: 1,
        commands: &["forge", "forge.login"],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_QUEUE,
        family: "queue",
        version: 1,
        commands: &[
            "queued.add",
            "queued.edit",
            "queued.move",
            "queued.remove",
            "queued.steer",
            "queued.resume",
        ],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_PREFERENCES,
        family: "preferences",
        version: 1,
        commands: &["preferences.get", "preferences.apply"],
        streams: &["preferences"],
        items: &[],
    },
    Feature {
        name: FEATURE_GATEWAY,
        family: "gateway",
        version: 1,
        commands: &["gateway", "gateway.sync"],
        streams: &["gateway"],
        items: &[],
    },
    Feature {
        name: FEATURE_GATEWAY_USAGE_PROJECTS,
        family: "gateway.usage_projects",
        version: 1,
        // Carried by the `gateway` command; see `command_feature`.
        commands: &[],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_MESH_CONTROLLERS,
        family: "mesh.controllers",
        version: 1,
        commands: &["mesh.controllers"],
        streams: &[],
        items: &[],
    },
    Feature {
        name: "provider_cli_updates@1",
        family: "provider_cli_updates",
        version: 1,
        commands: &["codex.update_check", "codex.update", "claude_code.update_check", "claude_code.update"],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_PROVIDER_CLI_UPDATE_OFFERS,
        family: "provider_cli_update_offers",
        version: 1,
        commands: &[],
        streams: &[],
        items: &[],
    },
    Feature {
        name: "omp_update_pair@1",
        family: "omp_update_pair",
        version: 1,
        commands: &["omp.update_pair"],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_INPUT_ACTIVITY,
        family: "inputs.activity",
        version: 1,
        commands: &["inputs.activity"],
        streams: &[],
        items: &[],
    },
    Feature {
        name: FEATURE_ROSTER_DELTAS,
        family: "roster.deltas",
        version: 1,
        commands: &[],
        streams: &[],
        items: &["live_event.subagents_changed"],
    },
];

/// Commands every wire-1 server accepts: no feature needed.
pub const BASELINE_COMMANDS: &[&str] = &[
    "access.revoke",
    "agents.follow_up",
    "agents.kill",
    "agents.list",
    "agents.output",
    "agents.steer",
    "agents.turn",
    "attachments.read",
    "bridge.update",
    "bridge.update_check",
    "commands.status",
    "context.reference_activate",
    "context.reference_delegate",
    "context.reference_prepare",
    "context.reference_revoke",
    "context.reference_status",
    "diagnostics.capture",
    "diagnostics.export",
    "diagnostics.get",
    "fs.list_folders",
    "inputs.answer",
    "jobs.cancel",
    "omp.control",
    "omp.install",
    "omp.sync_exchange",
    "omp.sync_identity",
    "omp.update",
    "omp.update_check",
    "projects.add",
    "projects.branches",
    "projects.cancel_clone",
    "projects.icon",
    "projects.icon_cache",
    "projects.retry_clone",
    "server.info",
    "server.rescan",
    "session.commands",
    "session.compact",
    "session.handoff",
    "session.native",
    "session.set_approval",
    "session.set_auto_compaction",
    "session.set_extended_context",
    "session.set_model",
    "session.set_prewalk",
    "session.set_thinking",
    "session.stop",
    "settings.get",
    "settings.patch",
    "sources.lookup",
    "terminal.close",
    "terminal.interrupt",
    "terminal.open",
    "terminal.read",
    "terminal.resize",
    "terminal.write",
    "threads.approve_open",
    "threads.archive",
    "threads.binding_history",
    "threads.bindings",
    "threads.branch",
    "threads.cancel_finish",
    "threads.create",
    "threads.delete",
    "threads.dismiss_open",
    "threads.dismiss_tasks",
    "threads.history",
    "threads.link_change",
    "threads.list_archived",
    "threads.mark_read",
    "threads.refresh_remote",
    "threads.rename",
    "threads.resolve_attention",
    "threads.set_auto_settle",
    "threads.settle",
    "threads.snooze",
    "threads.unarchive",
    "threads.unlink_change",
    "threads.unsettle",
    "threads.unsnooze",
    "turns.cancel",
    "turns.interrupt",
    "turns.send",
    "workspace.commit",
    "workspace.configure_forge",
    "workspace.context",
    "workspace.diff",
    "workspace.git",
    "workspace.git_action",
    "workspace.refresh_git",
    "workspace.search_files",
];

/// Streams every wire-1 server opens: no feature needed.
pub const BASELINE_STREAMS: &[&str] = &["shell", "thread", "server", "settings", "workspace", "access"];

/// The feature named `name`, if this build knows it.
pub fn feature(name: &str) -> Option<&'static Feature> {
    FEATURES.iter().find(|feature| feature.name == name)
}

/// The feature `command` needs; `None` for a baseline command.
pub fn command_feature(command: &UiCommand) -> Option<&'static Feature> {
    // Answering a forge approval is an `inputs.answer` like any other, but
    // only a server with forge approvals understands that answer.
    if let UiCommand::InputsAnswer { answer: InputAnswer::ForgeApproval { .. }, .. } = command {
        return feature(FEATURE_FORGE_APPROVALS);
    }
    // `usage.projects` rides the `gateway` command but is newer than it.
    if let UiCommand::Gateway { request: GatewayRequest::UsageProjects { .. } } = command {
        return feature(FEATURE_GATEWAY_USAGE_PROJECTS);
    }
    if matches!(command,
        UiCommand::CodexUpdate { offer: Some(_), .. } | UiCommand::CodexUpdate { operation_id: Some(_), .. }
        | UiCommand::ClaudeCodeUpdate { offer: Some(_), .. } | UiCommand::ClaudeCodeUpdate { operation_id: Some(_), .. }
    ) {
        return feature(FEATURE_PROVIDER_CLI_UPDATE_OFFERS);
    }
    let name = command.name();
    FEATURES.iter().find(|feature| feature.commands.contains(&name))
}

/// The feature `request` needs; `None` for a baseline stream.
pub fn stream_feature(request: &StreamRequest) -> Option<&'static Feature> {
    let name = request.name();
    FEATURES.iter().find(|feature| feature.streams.contains(&name))
}

/// What a client offers in `hello`, and what a server lists in its
/// descriptor: every feature this build implements.
pub fn feature_names() -> Vec<String> {
    FEATURES.iter().map(|feature| feature.name.to_owned()).collect()
}

/// The server's side: the `hello` features it also supports
/// (`supported`), in the client's order, without duplicates. Unknown
/// names are dropped.
pub fn grant(offered: Vec<String>, supported: &[String]) -> Vec<String> {
    let mut granted: Vec<String> = Vec::new();
    for name in offered {
        if supported.contains(&name) && !granted.contains(&name) {
            granted.push(name);
        }
    }
    granted
}

/// The client's side: the features `welcome` enabled that this build knows
/// and offered, in [`FEATURES`] order. Anything else a server sends (a newer
/// feature, a typo, one never offered) is ignored, never guessed at.
pub fn negotiated(offered: &[String], granted: &[String]) -> Vec<&'static Feature> {
    FEATURES
        .iter()
        .filter(|feature| {
            offered.iter().any(|name| name == feature.name)
                && granted.iter().any(|name| name == feature.name)
        })
        .collect()
}

/// What a server sends one connection, given the features it negotiated.
/// A stream item variant a feature declares (its `items`) never reaches a
/// client that didn't negotiate that feature, because that client's build
/// may not decode it:
///
/// - a timeline item becomes `unrecognized` with `native_kind`
///   `feature:<name>` (e.g. `feature:tasks@1`), a baseline variant every
///   client renders as an item it can't show, so the transcript keeps its
///   order and ids;
/// - a `task_watches` live event, which is transient state and not part of
///   the transcript, is not sent;
/// - a `subagents_changed` live event is not sent either: the thread stream
///   replaces it with the whole current roster as `subagents`
///   ([`Projection::roster_deltas`]).
///
/// Applied to thread snapshots, journal replay, live events, the history
/// commands' results, and the forge approval inputs of `server.info`,
/// `server.rescan` and the `server` stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Projection {
    tasks: bool,
    forge_approvals: bool,
    forge_read_consent: bool,
    roster_deltas: bool,
    provider_cli_update_offers: bool,
}

impl Projection {
    /// Everything passes: a client that negotiated every feature.
    pub const ALL: Projection = Projection { tasks: true, forge_approvals: true, forge_read_consent: true, roster_deltas: true, provider_cli_update_offers: true };

    /// For a connection whose `welcome.features` were `granted`.
    pub fn for_granted(granted: &[String]) -> Projection {
        let has = |name: &str| granted.iter().any(|granted| granted == name);
        Projection {
            tasks: has(FEATURE_TASKS),
            forge_approvals: has(FEATURE_FORGE_APPROVALS),
            forge_read_consent: has(FEATURE_FORGE_READ_CONSENT),
            roster_deltas: has(FEATURE_ROSTER_DELTAS),
            provider_cli_update_offers: has(FEATURE_PROVIDER_CLI_UPDATE_OFFERS),
        }
    }

    /// Whether the client applies `subagents_changed`. When it doesn't, the
    /// thread stream sends it the whole current roster as `subagents` instead.
    pub fn roster_deltas(self) -> bool {
        self.roster_deltas
    }

    /// Rewrites a timeline item the client can't decode into the
    /// `unrecognized` placeholder.
    pub fn timeline(self, item: &mut TimelineItem) {
        self.body(&mut item.body);
    }

    /// Rewrites a timeline body the client can't decode into the
    /// `unrecognized` placeholder.
    pub fn body(self, body: &mut TimelineBody) {
        let needs = match body {
            TimelineBody::TaskSnapshot { .. } if !self.tasks => FEATURE_TASKS,
            TimelineBody::Input { prompt: InputPrompt::ForgeReadConsent { .. }, .. } if !self.forge_read_consent => FEATURE_FORGE_READ_CONSENT,
            TimelineBody::Input { prompt: InputPrompt::ForgeApproval { .. }, .. } if !self.forge_approvals => {
                FEATURE_FORGE_APPROVALS
            }
            _ => return,
        };
        *body = TimelineBody::Unrecognized { native_kind: format!("feature:{needs}") };
    }

    /// Projects optional extensions carried by `server.info`, `server.rescan`
    /// and the `server` stream.
    pub fn server_info(self, info: &mut ServerInfo) {
        info.forge_approval_inputs.iter_mut().for_each(|input| self.body(&mut input.body));
        if !self.provider_cli_update_offers {
            for update in [&mut info.omp_setup.codex_update, &mut info.omp_setup.claude_code_update] {
                update.offer = None;
                update.operation = None;
            }
        }
    }

    /// Projects every timeline item in `item`. `false` when the item must
    /// not be sent at all.
    pub fn stream_item(self, item: &mut StreamItem) -> bool {
        match item {
            StreamItem::Thread(ThreadItem::Snapshot { snapshot, .. }) => {
                snapshot.items.iter_mut().for_each(|item| self.timeline(item));
            }
            StreamItem::Thread(ThreadItem::Timeline { item, .. }) => self.timeline(item),
            StreamItem::Thread(ThreadItem::Live { event }) => return self.live(event),
            StreamItem::Server(info) => self.server_info(info),
            _ => {}
        }
        true
    }

    /// Whether a live event may be sent.
    pub fn live(self, event: &LiveEvent) -> bool {
        match event {
            LiveEvent::TaskWatches { .. } => self.tasks,
            LiveEvent::SubagentsChanged { .. } => self.roster_deltas,
            _ => true,
        }
    }

    /// Projects the timeline items in a command result.
    pub fn result(self, result: &mut UiCommandResult) {
        match result {
            UiCommandResult::ThreadsHistory(HistoryPage { items, .. })
            | UiCommandResult::ThreadsBindingHistory(HistoryPage { items, .. }) => {
                items.iter_mut().for_each(|item| self.timeline(item));
            }
            UiCommandResult::ServerInfo(info) | UiCommandResult::ServerRescan(info) => self.server_info(info),
            _ => {}
        }
    }
}

/// A contiguous range of versions a build speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionRange {
    pub min: u32,
    pub max: u32,
}

impl VersionRange {
    pub const WIRE: VersionRange = VersionRange { min: MIN_WIRE_VERSION, max: crate::WIRE_VERSION };
    pub const UI_API: VersionRange = VersionRange {
        min: noli_ui_api::MIN_UI_API_VERSION,
        max: noli_ui_api::UI_API_VERSION,
    };

    /// Every version in the range, oldest first (what a server lists).
    pub fn versions(self) -> Vec<u32> {
        (self.min..=self.max).collect()
    }
}

/// Which side must update for two peers to share a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpdateRequired {
    /// Every version the server speaks is older than this build's oldest.
    Server,
    /// Every version the server speaks is newer than this build's newest.
    Client,
}

impl UpdateRequired {
    /// The `ConnectionState::Failed` code a client reports.
    pub fn code(self) -> &'static str {
        match self {
            UpdateRequired::Server => "server_update_required",
            UpdateRequired::Client => "client_update_required",
        }
    }
}

/// The newest version in both `server` and `ours`, or which side must
/// update. A server listing versions both older and newer than ours but
/// none inside (or none at all) needs the update: it skipped versions every
/// Noli release keeps.
pub fn select_version(server: &[u32], ours: VersionRange) -> Result<u32, UpdateRequired> {
    if let Some(version) = server.iter().copied().filter(|v| (ours.min..=ours.max).contains(v)).max() {
        return Ok(version);
    }
    if !server.is_empty() && server.iter().all(|v| *v > ours.max) {
        Err(UpdateRequired::Client)
    } else {
        Err(UpdateRequired::Server)
    }
}

/// One feature as the contract bundle declares it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FeatureDeclaration {
    pub name: String,
    pub family: String,
    pub version: u32,
    pub commands: Vec<String>,
    pub streams: Vec<String>,
    pub items: Vec<String>,
}

/// What this build speaks: `protocol/noli-capabilities.json`, the contract
/// bundle's `CAPABILITIES`, and the mobile facade's `capabilities()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Capabilities {
    pub wire_versions: VersionRange,
    pub ui_api_versions: VersionRange,
    pub features: Vec<FeatureDeclaration>,
    /// Commands and streams that need no feature.
    pub baseline_commands: Vec<String>,
    pub baseline_streams: Vec<String>,
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// This build's [`Capabilities`].
pub fn capabilities() -> Capabilities {
    Capabilities {
        wire_versions: VersionRange::WIRE,
        ui_api_versions: VersionRange::UI_API,
        features: FEATURES
            .iter()
            .map(|feature| FeatureDeclaration {
                name: feature.name.to_owned(),
                family: feature.family.to_owned(),
                version: feature.version,
                commands: owned(feature.commands),
                streams: owned(feature.streams),
                items: owned(feature.items),
            })
            .collect(),
        baseline_commands: owned(BASELINE_COMMANDS),
        baseline_streams: owned(BASELINE_STREAMS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: VersionRange = VersionRange { min: 2, max: 4 };

    #[test]
    fn the_newest_common_version_wins() {
        assert_eq!(select_version(&[1, 2, 3], OURS), Ok(3));
        assert_eq!(select_version(&[4, 5], OURS), Ok(4));
    }

    #[test]
    fn no_common_version_names_the_side_to_update() {
        assert_eq!(select_version(&[1], OURS), Err(UpdateRequired::Server));
        assert_eq!(select_version(&[5, 6], OURS), Err(UpdateRequired::Client));
        assert_eq!(select_version(&[], OURS), Err(UpdateRequired::Server));
        assert_eq!(select_version(&[1, 5], OURS), Err(UpdateRequired::Server));
    }

    #[test]
    fn the_server_grants_only_what_both_support_once() {
        let supported = vec![FEATURE_TASKS.to_owned(), FEATURE_QUEUE.to_owned()];
        let offered = vec![FEATURE_QUEUE.into(), "shiny@1".into(), FEATURE_QUEUE.into(), FEATURE_TASKS.into()];
        assert_eq!(grant(offered, &supported), vec![FEATURE_QUEUE.to_owned(), FEATURE_TASKS.to_owned()]);
    }

    #[test]
    fn the_client_ignores_what_it_never_offered_or_does_not_know() {
        let offered = vec![FEATURE_TASKS.to_owned(), FEATURE_GATEWAY.to_owned()];
        let granted = vec![FEATURE_TASKS.into(), "tasks@2".into(), FEATURE_QUEUE.into(), "shiny@1".into()];
        let names: Vec<&str> = negotiated(&offered, &granted).iter().map(|f| f.name).collect();
        assert_eq!(names, [FEATURE_TASKS]);
    }

    #[test]
    fn names_carry_family_and_version() {
        for feature in FEATURES {
            let expected = if feature.name == FEATURE_TERMINAL_STREAM {
                feature.family.to_owned()
            } else {
                format!("{}@{}", feature.family, feature.version)
            };
            assert_eq!(feature.name, expected);
        }
    }
}
